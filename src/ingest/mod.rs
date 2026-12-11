//! Takes what SDKs send, and answers once it is safe in the Backlog. It is grouped and stored after
//! that, by [`crate::processing`].
//!
//! Whether something is taken is decided from memory, before the writer (ADR 0014), in this order:
//!
//! 1. An unknown DSN: [`Ingest::sender`].
//! 2. A Project that takes nothing at all, as its Organisation is closed (ADR 0018), or it is archived or pending
//!    deletion: [`Projects::why_closed`], which says why in a [`Closed`].
//! 3. For each Event and batch of Logs, in [`Ingest::may_take`]: the Rate limit, the Extension's answer (ADR 0017), and
//!    the free-space floor.
//! 4. Room, which may be waited for.
//!
//! Check-ins go through the first two and room only, with their own limit.

mod answer;
mod body;
mod check_in_limit;
pub mod envelope;

use std::{sync::Arc, time::Duration};

use axum::{
    extract::{Request, State},
    http::{HeaderName, Method, header, request::Parts},
    response::{IntoResponse, Response},
};
use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::watch;
use url::{Url, form_urlencoded};

use self::{
    answer::{Limit, Outcome, Refusal},
    body::{Body, Deadline, End},
    check_in_limit::CheckInLimit,
    envelope::{Header, ItemHeader, Malformed},
};
use crate::{
    Clock,
    cron_monitors::CheckIn,
    events::{hex_id, parse_payload},
    extension::{self, Answer, Asked, Carried, Category, Extension, Scope},
    health::Taken,
    keeping::Keeping,
    listening::Period,
    logs,
    losses::{Kind, Loss, Losses, Reason},
    projects::{Closed, OverLimit, Projects},
    room::{Held, NoRoom, Patience, Room, Sender},
    storage::{Envelope, EnvelopeRoom, Queue, Storage},
};

/// The room in memory for what is received and not saved yet, in bytes. Only what Warder stores counts,
/// and what brotli bodies are decompressed in, which can be as much.
const MEMORY: usize = 32 * 1024 * 1024;
/// The largest payload of an Event, in bytes.
const LARGEST_EVENT: usize = 1024 * 1024;
/// The largest batch of Logs, in bytes. SDKs send one in an envelope. If there are more, this is for all of
/// them together.
const LARGEST_LOGS: usize = 2 * 1024 * 1024;
/// The most that is kept of the Events and Logs in one request, in bytes.
const MOST_KEPT: usize = LARGEST_EVENT + LARGEST_LOGS;
/// The room in memory for Check-ins, in bytes, which Events and Logs cannot fill.
const CHECK_IN_MEMORY: usize = 4 * 1024 * 1024;
/// The room for what brotli bodies are decompressed in when there is none left beside Events and Logs, as they may hold
/// a Check-in. One Project can have two of the largest, and then another one still can have one.
const CHECK_IN_WINDOWS: usize = 12 * 1024 * 1024;
/// The largest Check-in, in bytes. SDKs send one in an envelope. If there are more, this is for all of them together.
const LARGEST_CHECK_INS: usize = 100 * 1024;
/// How long a Check-in waits for its own room. That is full only if many senders stall, and a job whose Check-in is lost
/// can be reported missed.
const CHECK_IN_PATIENCE: Duration = Duration::from_secs(10);
/// The largest report of what an SDK dropped, in bytes. They have a few lines.
const LARGEST_REPORT: usize = 64 * 1024;
/// The longest header of an envelope or of an item, in bytes.
const LONGEST_HEADER: usize = 64 * 1024;

/// How long SDKs are told to wait while the disk is nearly full, in seconds. Room comes back only when someone makes it.
const LOW_DISK_PAUSE: u32 = 60;

const AUTH: HeaderName = HeaderName::from_static("x-sentry-auth");

/// Cloning it is cheap, and gives the same one.
#[derive(Clone)]
pub struct Ingest {
    projects: Projects,
    losses: Losses,
    storage: Storage,
    keeping: Keeping,
    clock: Clock,
    /// The room for what is being received.
    memory: Room,
    check_in_memory: Room,
    check_in_windows: Room,
    check_in_limit: CheckInLimit,
    /// What was answered `200` lately, for the Operator.
    taken: Taken,
    extension: Arc<dyn Extension>,
    /// Whether the Extension is ready. Until then, nothing is taken.
    open: watch::Receiver<bool>,
}

/// What ingest needs of the Extension.
pub struct Extended {
    pub extension: Arc<dyn Extension>,
    /// Becomes true once it is ready.
    pub open: watch::Receiver<bool>,
}

impl Extended {
    /// Without an Extension, ingest is open at once.
    #[cfg(test)]
    pub fn none() -> Self {
        Self {
            extension: Arc::new(extension::NoExtension),
            open: watch::channel(true).1,
        }
    }
}

impl ItemHeader {
    /// Where its payload ends.
    fn end(&self) -> End {
        self.length.map_or(End::OfLine, End::After)
    }
}

/// Who shares the memory while the key is still to be read, in the body. No Project has this id.
const UNKNOWN: Sender = Sender {
    organisation_id: 0,
    project_id: 0,
};

/// What is kept of one request in one queue of the Backlog, with its room.
struct Kept {
    queue: Queue,
    /// The most memory that it can need, in bytes.
    most: usize,
    /// Framed for the Backlog.
    items: Vec<u8>,
    /// How many Logs or Check-ins are in the items, and how many bytes were sent of them.
    count: i64,
    bytes: usize,
    /// How many bytes the Logs have, as ADR 0017 counts them.
    log_bytes: i64,
    room: EnvelopeRoom,
    patience: Patience,
}

/// All that is kept of one envelope.
struct KeptOfAll {
    /// What the body is decompressed in, if that has room of its own. It is given back once all is read.
    window: Held,
    events_and_logs: Kept,
    check_ins: Kept,
}

impl Kept {
    /// If decompressing the body takes much memory, as `window` says, this waits for that and for all that may be
    /// kept. Without it, nothing in the body can be read.
    async fn wait_for_window(&mut self, window: usize) -> Result<(), NoRoom> {
        if window == 0 {
            return Ok(());
        }
        let memory = &mut self.room.memory;
        memory.grow(window + self.most, &mut self.patience).await
    }

    /// Returns once there is room to keep what is for this queue in the rest of the request, which has up to
    /// `rest` bytes: in memory, and for some of it in the Backlog.
    ///
    /// All the memory is taken before the first item is read, also for those that may follow, so that
    /// those who have some never wait for each other.
    async fn wait_for_room(&mut self, rest: usize) -> Result<(), NoRoom> {
        let EnvelopeRoom {
            memory, backlog, ..
        } = &mut self.room;
        let more = Envelope::size_with(0).saturating_sub(backlog.bytes());
        backlog.grow(more, &mut self.patience).await?;
        if memory.bytes() > 0 {
            return Ok(());
        }
        memory.grow(rest.min(self.most), &mut self.patience).await
    }

    /// Adds an item, if there is room in the Backlog.
    async fn add(&mut self, kind: &str, payload: Vec<u8>) -> Result<(), NoRoom> {
        let before = self.items.len();
        envelope::add(&mut self.items, kind, &payload);
        drop(payload);
        let more = self.items.len() - before;
        let room = self.room.backlog.grow(more, &mut self.patience).await;
        if room.is_err() {
            self.items.truncate(before);
        }
        room
    }

    /// Takes the last item away again, so that `length` bytes of items are left.
    fn cut(&mut self, length: usize) {
        self.items.truncate(length);
        let size = Envelope::size_with(length);
        self.room.backlog.shrink_to(size);
    }

    /// For Check-ins: one may now have to wait for room.
    fn start_to_wait(&mut self) {
        if let Some(arrival) = &mut self.room.arrival {
            arrival.start_to_wait();
        }
    }

    fn stop_waiting(&mut self) {
        if let Some(arrival) = &mut self.room.arrival {
            arrival.stop_waiting();
        }
    }

    /// For Check-ins: one is refused, and the SDK is told to wait for so many seconds.
    fn refuse_check_in(&self, seconds: u32) {
        if let Some(arrival) = &self.room.arrival {
            arrival.refuse(seconds);
        }
    }

    /// Nothing more is read. Gives back the memory that is no longer used.
    fn finish(&mut self) {
        self.room.memory.shrink_to(self.items.capacity());
        if let Some(arrival) = &mut self.room.arrival {
            arrival.is_read();
        }
    }
}

impl Ingest {
    pub fn new(
        projects: Projects,
        losses: Losses,
        storage: Storage,
        keeping: Keeping,
        clock: Clock,
        taken: Taken,
        extended: Extended,
    ) -> Self {
        // One Organisation cannot crowd out the others where there are many (ADR 0017).
        let sharing = extended.extension.organisations().sharing();
        Self {
            taken,
            extension: extended.extension,
            open: extended.open,
            check_in_memory: Room::new(CHECK_IN_MEMORY, sharing),
            check_in_windows: Room::new(CHECK_IN_WINDOWS, sharing),
            check_in_limit: CheckInLimit::new(clock.clone()),
            projects,
            losses,
            storage,
            keeping,
            clock,
            memory: Room::new(MEMORY, sharing),
        }
    }

    /// Who sends to `project`, as the address names it, with `key`. This is answered from memory.
    fn sender(&self, project: &str, key: &str) -> Result<Sender, Refusal> {
        let project_id = project.parse().map_err(|_| Refusal::Key)?;
        let organisation = self.projects.organisation_of_key(project_id, key);
        Ok(Sender {
            organisation_id: organisation.ok_or(Refusal::Key)?,
            project_id,
        })
    }

    async fn envelope(
        &self,
        project: &str,
        parts: &Parts,
        body: &mut axum::body::Body,
        deadline: &Deadline,
    ) -> Result<Outcome, Refusal> {
        let received_at = self.clock.now();
        // Checked before anything is received, if it is there.
        let sender = key_of_request(parts)
            .map(|key| self.sender(project, &key))
            .transpose()?;
        // From here on, Warder knows that there may be a Check-in.
        let arrive = |sender: Sender| self.storage.listening().arrive(sender.project_id);
        let mut arrival = sender.map(arrive);
        let mut body = Body::new(&parts.headers, body, deadline).await?;
        if let Some(arrival) = &mut arrival {
            arrival.start_to_wait();
        }
        let kept = self.start_to_keep_all(sender.unwrap_or(UNKNOWN), body.window());
        let Ok(mut kept) = kept.await else {
            // There may have been a Check-in in it. If `arrival` is there, it knows that it waited in vain.
            if sender.is_none() {
                self.refuse_unread(project, received_at);
            }
            return Ok(match sender {
                // Nobody can tell what it had. It is counted as an Event.
                Some(sender) => self.without_room(sender, Kind::Events, 1),
                // Nobody's page could show it.
                None => no_room(Kind::Events),
            }
            .with(Kind::Logs));
        };
        if let Some(arrival) = &mut arrival {
            arrival.stop_waiting();
        }
        let header: Result<Header, _> = read_header(&mut body).await;
        let sender = match sender {
            Some(sender) => sender,
            None => {
                let dsn = header.as_ref().ok().and_then(|it| it.dsn.as_deref());
                let dsn = dsn.and_then(|dsn| Url::parse(dsn).ok());
                self.sender(project, dsn.ok_or(Refusal::Key)?.username())?
            }
        };
        if let Some(closed) = self
            .projects
            .why_closed(sender.organisation_id, sender.project_id)
        {
            drop(arrival);
            return Err(self.refuse_closed(sender, closed, &mut body).await);
        }
        let arrival = arrival.unwrap_or_else(|| arrive(sender));
        let arrived_at = arrival.at();
        kept.check_ins.room.arrival = Some(arrival);
        let id = header?.event_id;
        for kept in [&mut kept.events_and_logs, &mut kept.check_ins] {
            kept.room.backlog = self.storage.backlog_room(kept.queue).hold(sender);
        }
        let outcome = self
            .what_to_keep(sender, id.as_deref(), &mut body, &mut kept)
            .await?;
        drop(body);
        let KeptOfAll {
            window,
            mut events_and_logs,
            mut check_ins,
        } = kept;
        drop(window);
        events_and_logs.finish();
        check_ins.finish();
        // Both at once, so that they are saved with one sync.
        let (one, other) = tokio::join!(
            self.accept(sender, arrived_at, None, check_ins),
            self.accept(sender, received_at, outcome.event_id, events_and_logs),
        );
        one.and(other)?;
        Ok(outcome)
    }

    /// Takes an Event without an envelope, as SDKs sent it before there were any.
    async fn event(
        &self,
        project: &str,
        parts: &Parts,
        body: &mut axum::body::Body,
        deadline: &Deadline,
    ) -> Result<Outcome, Refusal> {
        let received_at = self.clock.now();
        let key = key_of_request(parts).ok_or(Refusal::Key)?;
        let sender = self.sender(project, &key)?;
        if let Some(closed) = self
            .projects
            .why_closed(sender.organisation_id, sender.project_id)
        {
            self.count_refused(sender, Kind::Events, closed.reason(), 1);
            return Err(Refusal::Closed(closed));
        }
        let mut answers = Answers::default();
        let event = Carried {
            category: Category::Events,
            quantity: 1,
        };
        if let Err(refused) = self.may_take(sender, event, &mut answers) {
            return Ok(answers.told(refused));
        }
        let mut body = Body::new(&parts.headers, body, deadline).await?;
        let mut kept = self.nothing_kept(sender, Queue::EventsAndLogs, LARGEST_EVENT);
        if let Err(NoRoom) = kept.wait_for_window(body.window()).await {
            let limit = self.without_room(sender, Kind::Events, 1);
            return Ok(answers.told(limit.into()));
        }
        let payload = self
            .read_event(sender, &mut body, End::OfBody, (&mut kept, &mut answers))
            .await?;
        drop(body);
        let payload = match payload {
            Ok(payload) => payload,
            Err(outcome) => return Ok(answers.told(outcome)),
        };
        let event_id = Some(check_event(None, &payload)?);
        if let Err(limit) = self.keep_event(sender, payload, &mut kept).await {
            return Ok(answers.told(limit.into()));
        }
        kept.finish();
        self.accept(sender, received_at, event_id, kept).await?;
        Ok(answers.told(Outcome {
            event_id,
            ..Outcome::default()
        }))
    }

    fn nothing_kept(&self, sender: Sender, queue: Queue, most: usize) -> Kept {
        let clock = self.clock.clone();
        let (memory, patience) = match queue {
            Queue::CheckIns => (
                &self.check_in_memory,
                Patience::of(CHECK_IN_PATIENCE, clock),
            ),
            Queue::EventsAndLogs => (&self.memory, Patience::new(clock)),
        };
        Kept {
            queue,
            most,
            items: Vec::new(),
            count: 0,
            bytes: 0,
            log_bytes: 0,
            room: EnvelopeRoom {
                memory: memory.hold(sender),
                backlog: self.storage.backlog_room(queue).hold(sender),
                arrival: None,
            },
            patience,
        }
    }

    /// Nothing is kept yet. If decompressing the body takes much memory, as `window` says, this waits for that. Nobody
    /// can tell before whether there is a Check-in in it, so if there is none beside Events and Logs, this waits for
    /// some that those cannot take. Then hardly anything but Check-ins can be kept.
    async fn start_to_keep_all(&self, sender: Sender, window: usize) -> Result<KeptOfAll, NoRoom> {
        let mut kept = KeptOfAll {
            window: self.check_in_windows.hold(sender),
            events_and_logs: self.nothing_kept(sender, Queue::EventsAndLogs, MOST_KEPT),
            check_ins: self.nothing_kept(sender, Queue::CheckIns, LARGEST_CHECK_INS),
        };
        if let Err(NoRoom) = kept.events_and_logs.wait_for_window(window).await {
            let patience = &mut kept.check_ins.patience;
            kept.window.grow(window, patience).await?;
        }
        Ok(kept)
    }

    /// Reads the payload of an Event. If it is refused, it is dropped as it is read, and this returns
    /// what to answer if there is nothing else.
    async fn read_event(
        &self,
        sender: Sender,
        body: &mut Body<'_>,
        end: End,
        (kept, answers): (&mut Kept, &mut Answers),
    ) -> Result<Result<Vec<u8>, Outcome>, Refusal> {
        let mut payload = Vec::new();
        let event = Carried {
            category: Category::Events,
            quantity: 1,
        };
        // Asked before it is read, so that a refusal costs almost nothing.
        let refused = match end {
            // It will be dropped as too large, unless it is over the Rate limit, which comes first.
            End::After(length) if length > LARGEST_EVENT => {
                let over = self.projects.check_rate_limit(sender.project_id).err();
                over.map(|over| self.over_rate_limit(sender, over).into())
            }
            _ => match self.may_take(sender, event, answers) {
                Err(refused) => Some(refused),
                Ok(()) => {
                    let room = kept.wait_for_room(body.at_most(End::OfBody)).await;
                    let without_room = |NoRoom| self.without_room(sender, Kind::Events, 1).into();
                    room.err().map(without_room)
                }
            },
        };
        if let Some(refused) = refused {
            body.read(end, 0, &mut payload).await?;
            return Ok(Err(refused));
        }
        if body.read(end, LARGEST_EVENT, &mut payload).await? > LARGEST_EVENT {
            self.count_refused(sender, Kind::Events, Reason::TooLarge, 1);
            return Ok(Err(Refusal::EventTooLarge.into()));
        }
        Ok(Ok(payload))
    }

    /// Adds an Event to what is kept, if there is room in the Backlog and the Rate limit still allows
    /// it: others may have been taken while this one was read.
    async fn keep_event(
        &self,
        sender: Sender,
        payload: Vec<u8>,
        kept: &mut Kept,
    ) -> Result<(), Limit> {
        let before = kept.items.len();
        if let Err(NoRoom) = kept.add(envelope::EVENT, payload).await {
            return Err(self.without_room(sender, Kind::Events, 1));
        }
        let counted = self.projects.count_event(sender.project_id);
        counted.map_err(|over| {
            kept.cut(before);
            self.over_rate_limit(sender, over)
        })
    }

    /// Reads a batch of Logs and adds it to what is kept. If it is refused, it is dropped as it is read,
    /// and this returns what to answer if there is nothing else.
    async fn keep_logs(
        &self,
        sender: Sender,
        body: &mut Body<'_>,
        item: &ItemHeader,
        (kept, answers): (&mut Kept, &mut Answers),
    ) -> Result<Result<(), Outcome>, Refusal> {
        let mut payload = Vec::new();
        let end = item.end();
        let largest = LARGEST_LOGS - kept.bytes;
        // Otherwise it will be dropped.
        let can_fit = !matches!(end, End::After(length) if length > largest);
        let logs = Carried {
            category: Category::Logs,
            quantity: item.logs(),
        };
        if can_fit && let Err(refused) = self.may_take(sender, logs, answers) {
            body.read(end, 0, &mut payload).await?;
            return Ok(Err(refused));
        }
        if can_fit && let Err(NoRoom) = kept.wait_for_room(body.at_most(End::OfBody)).await {
            body.read(end, 0, &mut payload).await?;
            let limit = self.without_room(sender, Kind::Logs, item.logs());
            return Ok(Err(limit.into()));
        }
        let size = body.read(end, largest, &mut payload).await?;
        if size > largest {
            self.count_refused(sender, Kind::Logs, Reason::TooLarge, item.logs());
            return Ok(Err(Refusal::LogsTooLarge.into()));
        }
        // Read in full, so that nothing is accepted that cannot be processed.
        let Ok((logs, log_bytes, _)) = logs::check(&payload) else {
            self.count_refused(sender, Kind::Logs, Reason::Malformed, item.logs());
            return Ok(Err(Refusal::LogsMalformed.into()));
        };
        if logs == 0 {
            return Ok(Ok(()));
        }
        if let Err(NoRoom) = kept.add(envelope::LOGS, payload).await {
            return Ok(Err(self.without_room(sender, Kind::Logs, logs).into()));
        }
        kept.count += logs;
        kept.bytes += size;
        kept.log_bytes = kept.log_bytes.saturating_add(log_bytes);
        Ok(Ok(()))
    }

    /// Reads a Check-in and adds what Warder uses of it to what is kept. If it is refused, it is dropped as it is read,
    /// and this returns what to answer if there is nothing else.
    ///
    /// Neither a Rate limit nor what Events and Logs take counts here (ADR 0014).
    async fn keep_check_in(
        &self,
        sender: Sender,
        body: &mut Body<'_>,
        end: End,
        kept: &mut Kept,
    ) -> Result<Result<(), Outcome>, Refusal> {
        let mut payload = Vec::new();
        let largest = LARGEST_CHECK_INS - kept.bytes;
        let limit = match self.count_check_in(sender, kept) {
            Err(limit) => Some(limit),
            // It will be dropped.
            Ok(()) if matches!(end, End::After(length) if length > largest) => None,
            Ok(()) => {
                let rest = body.at_most(End::OfBody);
                self.wait_to_check_in(sender, rest, kept).await.err()
            }
        };
        if let Some(limit) = limit {
            body.read(end, 0, &mut payload).await?;
            return Ok(Err(limit.into()));
        }
        let size = body.read(end, largest, &mut payload).await?;
        if size > largest {
            self.count_refused(sender, Kind::CheckIns, Reason::TooLarge, 1);
            return Ok(Err(Refusal::CheckInTooLarge.into()));
        }
        kept.bytes += size;
        let Ok(check_in) = CheckIn::read(&payload) else {
            self.count_refused(sender, Kind::CheckIns, Reason::Malformed, 1);
            return Ok(Err(Refusal::CheckInMalformed.into()));
        };
        let Some(check_in) = check_in else {
            return Ok(Ok(()));
        };
        let added = self.add_check_in(sender, check_in.to_bytes(), kept).await;
        Ok(added.map_err(Outcome::from))
    }

    /// Counts a Check-in for the limit, before anything else is done with it.
    fn count_check_in(&self, sender: Sender, kept: &Kept) -> Result<(), Limit> {
        let counted = self.check_in_limit.count(sender.project_id);
        counted.map_err(|seconds| {
            let (kind, reason) = (Kind::CheckIns, Reason::CheckInLimit);
            self.count_refused(sender, kind, reason, 1);
            kept.refuse_check_in(seconds);
            Limit {
                kind,
                reason,
                seconds,
                scope: Scope::Project,
            }
        })
    }

    /// Returns once there is room for the Check-ins in the rest of the request, which has up to `rest` bytes.
    async fn wait_to_check_in(
        &self,
        sender: Sender,
        rest: usize,
        kept: &mut Kept,
    ) -> Result<(), Limit> {
        kept.start_to_wait();
        let room = kept.wait_for_room(rest).await;
        let room = room.map_err(|NoRoom| self.check_in_without_room(sender, kept));
        kept.stop_waiting();
        room
    }

    /// Adds a Check-in to what is kept, once there is room in the Backlog.
    async fn add_check_in(
        &self,
        sender: Sender,
        check_in: Vec<u8>,
        kept: &mut Kept,
    ) -> Result<(), Limit> {
        kept.start_to_wait();
        let added = kept.add(envelope::CHECK_IN, check_in).await;
        let added = added.map_err(|NoRoom| self.check_in_without_room(sender, kept));
        kept.stop_waiting();
        added?;
        kept.count += 1;
        Ok(())
    }

    /// Takes a Check-in that is all in the address, from a job without an SDK. Whatever the body has is dropped.
    async fn check_in(
        &self,
        project: &str,
        slug: &str,
        key: &str,
        query: &str,
    ) -> Result<Outcome, Refusal> {
        let sender = self.sender(project, key)?;
        if let Some(closed) = self
            .projects
            .why_closed(sender.organisation_id, sender.project_id)
        {
            self.count_refused(sender, Kind::CheckIns, closed.reason(), 1);
            return Err(Refusal::Closed(closed));
        }
        let arrival = self.storage.listening().arrive(sender.project_id);
        let arrived_at = arrival.at();
        let mut kept = self.nothing_kept(sender, Queue::CheckIns, LARGEST_CHECK_INS);
        kept.room.arrival = Some(arrival);
        if let Err(limit) = self.count_check_in(sender, &kept) {
            return Ok(limit.into());
        }
        let check_in = CheckIn::in_address(slug, query).map_err(|mistake| {
            self.count_refused(sender, Kind::CheckIns, Reason::Malformed, 1);
            Refusal::CheckInAddress(mistake)
        })?;
        let check_in = check_in.to_bytes();
        let waited = self.wait_to_check_in(sender, check_in.len(), &mut kept);
        if let Err(limit) = waited.await {
            return Ok(limit.into());
        }
        if let Err(limit) = self.add_check_in(sender, check_in, &mut kept).await {
            return Ok(limit.into());
        }
        kept.finish();
        self.accept(sender, arrived_at, None, kept).await?;
        Ok(Outcome::default())
    }

    /// Reads the items of an envelope, and returns what became of them. Those that Warder stores are
    /// added to `kept`, framed for the Backlog. The others are dropped as they are read.
    async fn what_to_keep(
        &self,
        sender: Sender,
        id_in_header: Option<&str>,
        body: &mut Body<'_>,
        kept: &mut KeptOfAll,
    ) -> Result<Outcome, Refusal> {
        let KeptOfAll {
            events_and_logs: kept,
            check_ins,
            ..
        } = kept;
        let mut outcome = Outcome::default();
        let mut answers = Answers::default();
        loop {
            // Some SDKs end with more than one line break.
            body.skip_line_breaks().await?;
            if body.peek().await?.is_none() {
                return Ok(answers.told(outcome));
            }
            let item: ItemHeader = read_header(body).await?;
            let end = item.end();
            let mut payload = Vec::new();
            match item.r#type.as_str() {
                envelope::EVENT => match self
                    .read_event(sender, body, end, (kept, &mut answers))
                    .await?
                {
                    Err(refused) => outcome.add_refused(refused),
                    // The format allows one Event in an envelope.
                    Ok(_) if outcome.event_id.is_some() => return Err(Refusal::Malformed),
                    Ok(payload) => {
                        let id = check_event(id_in_header, &payload)?;
                        match self.keep_event(sender, payload, kept).await {
                            Ok(()) => outcome.event_id = Some(id),
                            Err(limit) => outcome.add_limit(limit),
                        }
                    }
                },
                envelope::LOGS => {
                    let kept = (&mut *kept, &mut answers);
                    let is_kept = self.keep_logs(sender, body, &item, kept).await?;
                    if let Err(refused) = is_kept {
                        outcome.add_refused(refused);
                    }
                }
                envelope::CHECK_IN => {
                    let is_kept = self.keep_check_in(sender, body, end, check_ins).await?;
                    if let Err(refused) = is_kept {
                        outcome.add_refused(refused);
                    }
                }
                envelope::CLIENT_REPORT => {
                    body.read(end, LARGEST_REPORT, &mut payload).await?;
                    for loss in envelope::dropped(&payload) {
                        let (organisation, project) = (sender.organisation_id, sender.project_id);
                        self.losses.dropped(organisation, project, loss);
                    }
                }
                kind => {
                    outcome.has_stopped |= envelope::is_stopped(kind);
                    body.read(end, 0, &mut payload).await?;
                }
            }
            if item.length.is_some() && !matches!(body.peek().await?, None | Some(b'\n')) {
                return Err(Refusal::Malformed);
            }
        }
    }

    /// Refuses all of an envelope to a Project that takes nothing, as [`Projects::why_closed`] says. Its items are read only to count what
    /// they hold, and dropped as they are read.
    async fn refuse_closed(&self, sender: Sender, closed: Closed, body: &mut Body<'_>) -> Refusal {
        let mut payload = Vec::new();
        // Whatever is wrong with the rest, it is refused anyway.
        while body.skip_line_breaks().await.is_ok()
            && let Ok(Some(_)) = body.peek().await
            && let Ok(item) = read_header::<ItemHeader>(body).await
        {
            let kind = match item.r#type.as_str() {
                envelope::EVENT => Some((Kind::Events, 1)),
                envelope::LOGS => Some((Kind::Logs, item.logs())),
                envelope::CHECK_IN => Some((Kind::CheckIns, 1)),
                _ => None,
            };
            if let Some((kind, quantity)) = kind {
                self.count_refused(sender, kind, closed.reason(), quantity);
            }
            if body.read(item.end(), 0, &mut payload).await.is_err() {
                break;
            }
        }
        Refusal::Closed(closed)
    }

    /// Returns once what is kept is safely on disk.
    async fn accept(
        &self,
        sender: Sender,
        received_at: Timestamp,
        event_id: Option<[u8; 16]>,
        kept: Kept,
    ) -> Result<(), Refusal> {
        let Kept {
            queue,
            items,
            count,
            log_bytes,
            room,
            ..
        } = kept;
        if items.is_empty() {
            return Ok(());
        }
        let envelope = Envelope {
            queue,
            organisation_id: sender.organisation_id,
            project_id: sender.project_id,
            received_at,
            event_id,
            items,
            log_bytes,
        };
        let saved = self.storage.accept(envelope, room).await;
        if saved.is_ok() {
            let events = i64::from(event_id.is_some());
            let (logs, check_ins) = match queue {
                Queue::CheckIns => (0, count),
                Queue::EventsAndLogs => (count, 0),
            };
            self.taken.add(self.clock.now(), events, logs, check_ins);
        }
        saved.map_err(|_| {
            if event_id.is_some() {
                self.count_refused(sender, Kind::Events, Reason::NotSaved, 1);
            }
            let kind = match queue {
                Queue::CheckIns => Kind::CheckIns,
                Queue::EventsAndLogs => Kind::Logs,
            };
            if count > 0 {
                self.count_refused(sender, kind, Reason::NotSaved, count);
            }
            Refusal::NotSaved
        })
    }

    /// Returns once the Extension is ready (ADR 0017). With none, it is at once.
    async fn until_open(&self) {
        let mut open = self.open.clone();
        if open.wait_for(|open| *open).await.is_err() {
            // The server stops before it was ready, and ends this request.
            std::future::pending::<()>().await;
        }
    }

    /// Whether an Event or a batch of Logs may be taken, before it waits for room: the Rate limit, the Extension's
    /// answer, and the free-space floor, in that order (ADRs 0014, 0017). What is refused is counted.
    fn may_take(
        &self,
        sender: Sender,
        carried: Carried,
        answers: &mut Answers,
    ) -> Result<(), Outcome> {
        let kind = match carried.category {
            Category::Events => Kind::Events,
            Category::Logs => Kind::Logs,
        };
        if kind == Kind::Events
            && let Err(over) = self.projects.check_rate_limit(sender.project_id)
        {
            return Err(self.over_rate_limit(sender, over).into());
        }
        let answer = match answers.of(carried.category) {
            Some(answer) => answer,
            None => {
                let answer = self.ask(sender, carried);
                answers.given.push((carried.category, answer));
                if let Answer::Refuse(refusal) = answer {
                    // The SDK is told of all of them, also of what this was not.
                    for category in refusal.categories {
                        answers.told.push(limit_of(*category, refusal));
                    }
                }
                answer
            }
        };
        if let Answer::Refuse(refusal) = answer
            && refusal.categories.contains(&carried.category)
        {
            let limit = limit_of(carried.category, refusal);
            self.count_refused(sender, kind, limit.reason, carried.quantity);
            return Err(limit.into());
        }
        if self.keeping.is_disk_low() {
            return Err(self.on_low_disk(sender, kind, carried.quantity).into());
        }
        Ok(())
    }

    /// Asks the Extension, with what was counted (ADR 0017). This is an ordinary call, answered from memory.
    fn ask(&self, sender: Sender, carried: Carried) -> Answer {
        let counts = self.storage.counts();
        let asked = Asked {
            organisation_id: sender.organisation_id,
            project_id: sender.project_id,
            carries: carried,
            organisation: counts.totals(sender.organisation_id),
            this_hour: counts.this_hour(sender.project_id, self.clock.now()),
        };
        self.extension.take(&asked)
    }

    /// Refuses one Event.
    fn over_rate_limit(&self, sender: Sender, over: OverLimit) -> Limit {
        let (kind, reason) = (Kind::Events, Reason::RateLimit);
        self.count_refused(sender, kind, reason, 1);
        Limit {
            kind,
            reason,
            seconds: over.seconds,
            scope: Scope::Project,
        }
    }

    fn check_in_without_room(&self, sender: Sender, kept: &Kept) -> Limit {
        let limit = self.without_room(sender, Kind::CheckIns, 1);
        kept.refuse_check_in(limit.seconds);
        limit
    }

    /// A request to `project`, as the address names it, was refused before anyone could tell who sent it and what.
    fn refuse_unread(&self, project: &str, received_at: Timestamp) {
        let project = project.parse().ok();
        if let Some(project) = project.filter(|project| self.projects.has_key(*project)) {
            let period = Period {
                from: received_at,
                until: self.clock.now(),
            };
            self.storage.listening().refuse(project, period);
        }
    }

    /// Refuses so much of `kind`, as there is less free space on the disk than the floor (ADR 0008). Nothing is
    /// deleted early to make room: the Operator decides what goes.
    fn on_low_disk(&self, sender: Sender, kind: Kind, quantity: i64) -> Limit {
        let reason = Reason::LowDisk;
        self.count_refused(sender, kind, reason, quantity);
        Limit {
            kind,
            reason,
            seconds: LOW_DISK_PAUSE,
            scope: Scope::Project,
        }
    }

    /// Refuses so much of `kind`.
    fn without_room(&self, sender: Sender, kind: Kind, quantity: i64) -> Limit {
        let limit = no_room(kind);
        self.count_refused(sender, kind, limit.reason, quantity);
        limit
    }

    /// Counts what is refused, for the Project's pages.
    fn count_refused(&self, sender: Sender, kind: Kind, reason: Reason, quantity: i64) {
        let (organisation, project) = (sender.organisation_id, sender.project_id);
        let loss = Loss {
            quantity,
            kind,
            reason,
        };
        self.losses.refused(organisation, project, loss);
    }
}

/// Answers everything below `/api/`. `200` means that what Warder stores of it is safely on disk.
pub async fn take(State(ingest): State<Ingest>, request: Request) -> Response {
    ingest.until_open().await;
    let (parts, mut body) = request.into_parts();
    let deadline = Deadline::new(ingest.clock.clone());
    let address: Vec<_> = parts.uri.path().split('/').collect();
    let taken = match address[..] {
        ["", "api", project, endpoint @ ("envelope" | "store"), ""] if !project.is_empty() => {
            match (&parts.method, endpoint) {
                (&Method::OPTIONS, _) => return answer::preflight(),
                (&Method::POST, "store") => {
                    ingest.event(project, &parts, &mut body, &deadline).await
                }
                (&Method::POST, _) => ingest.envelope(project, &parts, &mut body, &deadline).await,
                _ => Err(Refusal::Method),
            }
        }
        // Nobody should lose a run for the slash at the end.
        ["", "api", project, "cron", slug, key] | ["", "api", project, "cron", slug, key, ""]
            if !project.is_empty() =>
        {
            let query = parts.uri.query().unwrap_or_default();
            match parts.method {
                Method::OPTIONS => return answer::preflight(),
                Method::GET | Method::POST => ingest.check_in(project, slug, key, query).await,
                _ => Err(Refusal::CheckInMethod),
            }
        }
        _ => Err(Refusal::Address),
    };
    // If it was refused, there may be more to come.
    body::discard(&mut body, &deadline).await;
    taken.unwrap_or_else(Outcome::from).into_response()
}

/// What the Extension answered about one request. It is asked once for each category, and a refusal also stands for
/// the other categories that it names.
#[derive(Default)]
struct Answers {
    given: Vec<(Category, Answer)>,
    /// What the SDK is told to wait with, whatever was taken.
    told: Vec<Limit>,
}

impl Answers {
    fn of(&self, category: Category) -> Option<Answer> {
        let found = self.given.iter().find(|(asked, answer)| {
            *asked == category
                || matches!(answer, Answer::Refuse(refusal) if refusal.categories.contains(&category))
        });
        found.map(|(_, answer)| *answer)
    }

    /// `outcome`, and what the SDK is to wait with.
    fn told(self, mut outcome: Outcome) -> Outcome {
        outcome.told.extend(self.told);
        outcome
    }
}

/// What the SDK is told of a refusal by the Extension.
fn limit_of(category: Category, refusal: extension::Refusal) -> Limit {
    Limit {
        kind: match category {
            Category::Events => Kind::Events,
            Category::Logs => Kind::Logs,
        },
        reason: Reason::Extension(refusal.reason),
        // SDKs take whole seconds, and none would be no wait.
        seconds: refusal.seconds.max(1),
        scope: refusal.scope,
    }
}

/// Asks for a pause that is not the same for all, so that they do not all come back at once.
fn no_room(kind: Kind) -> Limit {
    let random = getrandom::u32().expect("the system has random bytes");
    Limit {
        kind,
        reason: Reason::NoRoom,
        seconds: 5 + random % 11,
        scope: Scope::Project,
    }
}

/// The key in the headers or the query. Browsers use the query, as it needs no permission.
fn key_of_request(request: &Parts) -> Option<String> {
    let headers = [AUTH, header::AUTHORIZATION].into_iter();
    let mut headers = headers.filter_map(|name| request.headers.get(name)?.to_str().ok());
    let in_headers = headers.find_map(|value| {
        // A proxy may have put something else there.
        let (scheme, fields) = value.trim().split_once(' ')?;
        let mut fields = fields.split(',').filter_map(|field| field.split_once('='));
        let key = fields.find(|(name, _)| name.trim() == "sentry_key");
        let key = key.filter(|_| scheme.eq_ignore_ascii_case("sentry"));
        key.map(|(_, key)| key.trim().to_owned())
    });
    in_headers.or_else(|| {
        let query = request.uri.query()?;
        let mut fields = form_urlencoded::parse(query.as_bytes());
        let key = fields.find(|(name, _)| name == "sentry_key");
        key.map(|(_, key)| key.into_owned())
    })
}

/// Reads the header of an envelope or of an item, which is one line.
async fn read_header<T: DeserializeOwned>(body: &mut Body<'_>) -> Result<T, Refusal> {
    let mut line = Vec::new();
    // Nothing is kept of one that is too long, and that is not JSON either.
    body.read(End::OfLine, LONGEST_HEADER, &mut line).await?;
    serde_json::from_slice(&line).map_err(|_| Refusal::Malformed)
}

/// Reads an Event in full, so that nothing is accepted that cannot be processed, and returns its id.
fn check_event(id_in_header: Option<&str>, payload: &[u8]) -> Result<[u8; 16], Malformed> {
    let Some(Value::Object(event)) = parse_payload(payload) else {
        return Err(Malformed);
    };
    let id = id_in_header.or_else(|| event.get("event_id")?.as_str());
    match id {
        Some(id) => hex_id(id).ok_or(Malformed),
        None => {
            let mut id = [0; 16];
            getrandom::fill(&mut id).expect("the system has random bytes");
            Ok(id)
        }
    }
}
