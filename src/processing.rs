//! Takes what was accepted out of the Backlog, and stores the Check-ins, Events and Logs in it.

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    panic::resume_unwind,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use jiff::Timestamp;
use rusqlite::Transaction;
use tokio::{
    sync::oneshot,
    task::{JoinHandle, spawn_blocking},
};

use crate::{
    Clock,
    cron_monitors::{CronMonitors, NewCheckIn},
    events::{self, NewEvent, parse_payload},
    ingest::envelope::{self, Items},
    keeping::{Keeping, Stored},
    logs::{Dictionaries, Live, NewLogs},
    projects,
    room::Sender,
    storage::{self, Day, Envelope, Failed, Payloads, Queue, Storage, Waiting},
};

/// How long to wait after a failure of the disk before trying again.
const RETRY: Duration = Duration::from_secs(10);

/// How long the Project of an envelope that failed waits before it is tried again. A bad one fails each
/// time, and there can be many, so this is short.
const RETRY_ENVELOPE: Duration = Duration::from_secs(1);

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error(transparent)]
    Storage(#[from] storage::Error),
    #[error("{0}")]
    Unreadable(Arc<storage::Error>),
    #[error("the items in the envelope are damaged")]
    Malformed,
    #[error("{0}")]
    Panicked(String),
}

impl Error {
    /// Whether the envelope is to blame, and not the disk.
    fn is_of_the_envelope(&self) -> bool {
        match self {
            Self::Storage(error) => error.is_of_the_data(),
            Self::Unreadable(error) => error.is_of_the_data(),
            Self::Malformed | Self::Panicked(_) => true,
        }
    }
}

/// The one task that processes. It sleeps until something arrives or is due.
pub struct Processing {
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Processing {
    /// Starts with what is in the Backlog already. Those who watch in `live` learn of the Logs.
    pub fn start(
        storage: Storage,
        cron_monitors: CronMonitors,
        live: Live,
        keeping: Keeping,
        clock: Clock,
    ) -> Self {
        let (stop, stopping) = oneshot::channel();
        let task = tokio::spawn(run(storage, cron_monitors, live, keeping, clock, stopping));
        Self { stop, task }
    }

    /// Finishes what is being processed now. The rest stays in the Backlog for the next start.
    pub async fn stop(self) {
        let _ = self.stop.send(());
        let _ = self.task.await;
    }
}

async fn run(
    storage: Storage,
    cron_monitors: CronMonitors,
    live: Live,
    keeping: Keeping,
    clock: Clock,
    mut stopping: oneshot::Receiver<()>,
) {
    let mut rounds = Rounds {
        dictionaries: Arc::new(Mutex::new(Dictionaries::new(&storage))),
        paused: BTreeMap::new(),
        // Some may have been due while Warder did not run.
        expires_at: Some(clock.now()),
        storage,
        cron_monitors,
        live,
        keeping,
        clock,
    };
    loop {
        let next = rounds.run().await;
        tokio::select! {
            biased;
            _ = &mut stopping => return,
            () = rounds.wait(next) => {}
        }
    }
}

/// When the next round starts.
enum Next {
    Now,
    At(Timestamp),
    /// Once something arrives, or is due.
    WhenThereIsWork,
}

struct Rounds {
    storage: Storage,
    cron_monitors: CronMonitors,
    live: Live,
    keeping: Keeping,
    clock: Clock,
    dictionaries: Arc<Mutex<Dictionaries>>,
    /// The Projects whose next envelope in a queue failed, and when it is tried again. The others go on, and so does
    /// their other queue.
    paused: BTreeMap<(Queue, Sender), Timestamp>,
    /// When the next envelope that was set aside has been kept long enough.
    expires_at: Option<Timestamp>,
}

impl Rounds {
    async fn wait(&self, next: Next) {
        let due = match next {
            Next::Now => return,
            Next::At(time) => return self.clock.sleep_until(time).await,
            Next::WhenThereIsWork => self.paused.values().copied().chain(self.expires_at).min(),
        };
        let is_due = async {
            match due {
                Some(due) => self.clock.sleep_until(due).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = self.storage.arrived() => {}
            () = is_due => {}
        }
    }

    /// Processes the next envelopes together: Check-ins, or others if there are none. If that fails, it does so in
    /// smaller groups, until the one that is to blame is alone.
    async fn run(&mut self) -> Next {
        let now = self.clock.now();
        self.expire(now).await;
        self.paused.retain(|_, until| *until > now);
        // A Purge waits for it, so that nothing that it reads is stored once that has begun.
        let _round = self.storage.processing_round().await;
        let mut waiting = self.waiting(Queue::CheckIns).await;
        if waiting.as_ref().is_ok_and(Vec::is_empty) {
            waiting = self.waiting(Queue::EventsAndLogs).await;
        }
        let waiting = match waiting {
            Ok(waiting) if waiting.is_empty() => return Next::WhenThereIsWork,
            Ok(waiting) => self.without_purged(waiting).await,
            Err(error) => Err(error),
        };
        let waiting = match waiting {
            Ok(waiting) if waiting.is_empty() => return Next::Now,
            Ok(waiting) => waiting,
            Err(error) => {
                self.storage.disk_failed(true);
                tracing::error!(%error, "the Backlog could not be read, and will be tried again");
                return Next::At(self.clock.now() + RETRY);
            }
        };
        // The next group is the last.
        let mut groups = vec![waiting];
        while let Some(mut group) = groups.pop() {
            // Those of a Project keep their order, so after one that failed the rest of them wait too.
            group.retain(|one| !self.paused.contains_key(&(one.queue, one.sender)));
            let Err(error) = self.process(group.clone()).await else {
                if !group.is_empty() {
                    self.storage.disk_failed(false);
                }
                continue;
            };
            if let [one] = &group[..] {
                self.failed(one, &error).await;
            } else if error.is_of_the_envelope() {
                let rest = group.split_off(group.len() / 2);
                groups.extend([rest, group]);
            } else {
                // Each will fail, but for those of Projects that the fault does not reach.
                groups.extend(group.into_iter().rev().map(|one| vec![one]));
            }
        }
        Next::Now
    }

    /// The next envelopes of `queue`, without those that wait to be tried again.
    async fn waiting(&self, queue: Queue) -> Result<Vec<Waiting>, Error> {
        let paused = self.paused.keys().filter(|(paused, _)| *paused == queue);
        let paused = paused.map(|(_, sender)| *sender).collect();
        let storage = self.storage.clone();
        caught(async move { Ok(storage.waiting(queue, paused).await?) }).await
    }

    /// Drops from the Backlog what was sent to Projects that are purged or being purged, and returns the rest.
    async fn without_purged(&self, waiting: Vec<Waiting>) -> Result<Vec<Waiting>, Error> {
        let projects: HashSet<i64> = waiting.iter().map(|one| one.sender.project_id).collect();
        let now = self.clock.now();
        let find = move |main: &Transaction<'_>| {
            Ok::<_, storage::Error>(projects::still_stored(main, &projects, now)?)
        };
        let stored: HashSet<i64> = self.storage.read(find).await?;
        let (kept, dropped): (Vec<_>, Vec<_>) = waiting
            .into_iter()
            .partition(|one| stored.contains(&one.sender.project_id));
        if !dropped.is_empty() {
            let ids = dropped.iter().map(|one| one.id).collect();
            let nothing = |_: &Transaction<'_>| Ok::<_, storage::Error>(());
            self.storage.write_processed(ids, nothing, |()| {}).await?;
        }
        Ok(kept)
    }

    /// All of `waiting` are from one queue.
    async fn process(&self, waiting: Vec<Waiting>) -> Result<(), Error> {
        let Some(Waiting { queue, .. }) = waiting.first() else {
            return Ok(());
        };
        let queue = *queue;
        let readable = waiting.into_iter().map(|one| Ok((one.id, one.envelope?)));
        let readable = readable
            .collect::<Result<Vec<_>, _>>()
            .map_err(Error::Unreadable)?;
        let now = self.clock.now();
        if queue == Queue::CheckIns {
            let organisations = organisations_of(&readable);
            caught(record(self.cron_monitors.clone(), readable)).await?;
            // Their runs follow the Events' Retention period.
            for organisation in organisations {
                self.keeping
                    .stored(organisation, Stored::Events, Day::of(now));
            }
            return Ok(());
        }
        let processing = process(
            self.storage.clone(),
            self.live.clone(),
            self.keeping.clone(),
            self.dictionaries.clone(),
            readable,
            now,
        );
        caught(processing).await
    }

    /// Decides what becomes of an envelope that failed on its own.
    async fn failed(&mut self, envelope: &Waiting, error: &Error) {
        let &Waiting {
            id, queue, sender, ..
        } = envelope;
        let now = self.clock.now();
        let project = sender.project_id;
        if !error.is_of_the_envelope() {
            self.storage.disk_failed(true);
            tracing::error!(project, %error, "an envelope could not be stored, and will be tried again");
            self.paused.insert((queue, sender), now + RETRY);
            return;
        }
        let (storage, reason) = (self.storage.clone(), error.to_string());
        let counting = async move { Ok(storage.count_failure(id, sender, reason, now).await?) };
        match caught(counting).await {
            Ok(Failed::TryAgain) => {
                tracing::warn!(project, %error, "an envelope failed, and will be tried again");
                self.paused.insert((queue, sender), now + RETRY_ENVELOPE);
            }
            Ok(Failed::SetAside(until)) => {
                tracing::error!(project, %error, "an envelope failed too often, and was set aside");
                // It was counted as taken in its hour.
                if let Ok(envelope) = &envelope.envelope {
                    let (organisation, day) =
                        (sender.organisation_id, Day::of(envelope.received_at));
                    self.keeping.stored(organisation, Stored::Taken, day);
                }
                self.expires_at = Some(self.expires_at.map_or(until, |first| first.min(until)));
            }
            Err(not_counted) => {
                tracing::error!(project, %error, %not_counted, "an envelope failed, and will be tried again");
                self.paused.insert((queue, sender), now + RETRY);
            }
        }
    }

    /// Deletes what was set aside and has been kept long enough.
    async fn expire(&mut self, now: Timestamp) {
        if self.expires_at.is_none_or(|due| due > now) {
            return;
        }
        let storage = self.storage.clone();
        let expiring = async move { Ok(storage.expire_set_aside(now).await?) };
        self.expires_at = match caught(expiring).await {
            Ok(next) => next,
            Err(error) => {
                tracing::error!(%error, "what was set aside could not be deleted, and will be tried again");
                Some(now + RETRY)
            }
        };
    }
}

/// Runs `work` in a task of its own, so that a panic ends only that.
async fn caught<T: Send + 'static>(
    work: impl Future<Output = Result<T, Error>> + Send + 'static,
) -> Result<T, Error> {
    match tokio::spawn(work).await {
        Ok(result) => result,
        Err(error) if error.is_panic() => Err(Error::Panicked(error.to_string())),
        // The runtime is shutting down.
        Err(_) => Err(storage::Error::Closed.into()),
    }
}

/// Records the Check-ins in envelopes, which come with their ids: either all of them leave the Backlog, or none. What
/// was recorded before Warder stopped is left out.
async fn record(
    cron_monitors: CronMonitors,
    waiting: Vec<(i64, Arc<Envelope>)>,
) -> Result<(), Error> {
    let ids = waiting.iter().map(|(id, _)| *id).collect();
    let mut check_ins = Vec::new();
    for (id, envelope) in &waiting {
        for item in Items::new(&envelope.items) {
            let item = item.map_err(|_| Error::Malformed)?;
            let check_in = NewCheckIn::new(*id, envelope, item.payload);
            check_ins.push(check_in.ok_or(Error::Malformed)?);
        }
    }
    Ok(cron_monitors.record(ids, check_ins).await?)
}

/// Processes envelopes with Events and Logs, which come with their ids, together: either all of them leave the Backlog,
/// or none.
///
/// Warder can stop at any point in here, and then starts again with the same envelopes. So does a try after
/// one that failed. Logs are stored first, and those that are there already are left out. So is an Event
/// whose row is there already, or that an SDK sent twice. A file without a row is written again.
async fn process(
    storage: Storage,
    live: Live,
    keeping: Keeping,
    dictionaries: Arc<Mutex<Dictionaries>>,
    waiting: Vec<(i64, Arc<Envelope>)>,
    now: Timestamp,
) -> Result<(), Error> {
    let ids = waiting.iter().map(|(id, _)| *id).collect();
    let organisations = organisations_of(&waiting);
    // What was taken is counted by the hour as the envelopes leave the Backlog.
    let first_received = waiting.iter().map(|(_, it)| it.received_at).min();
    let find_known = move |main: &Transaction<'_>| {
        let known = events::known(main, &waiting)?;
        Ok::<_, storage::Error>((waiting, known))
    };
    let (waiting, known) = storage.read(find_known).await?;
    let payloads = storage.payloads().clone();
    // Slow work, which would hold up the writer.
    let preparing = spawn_blocking(move || {
        let mut dictionaries = dictionaries.lock().unwrap_or_else(PoisonError::into_inner);
        prepare(&payloads, &mut dictionaries, &waiting, &known)
    });
    let (events, logs) = match preparing.await {
        Ok(prepared) => prepared?,
        Err(error) if error.is_panic() => resume_unwind(error.into_panic()),
        // The runtime is shutting down.
        Err(_) => return Err(storage::Error::Closed.into()),
    };
    let first_log_day = logs.first_day();
    logs.store(&storage, &live).await?;
    let stored = |what, day| {
        for &organisation in &organisations {
            keeping.stored(organisation, what, day);
        }
    };
    if let Some(day) = first_log_day {
        stored(Stored::Logs, day);
    }
    let first_arrival = events.iter().map(NewEvent::received_at).min();
    let store = move |main: &Transaction<'_>| events::store(main, &events, now);
    storage.write_processed(ids, store, |_| {}).await?;
    if let Some(arrival) = first_arrival {
        stored(Stored::Events, Day::of(arrival));
    }
    if let Some(received_at) = first_received {
        stored(Stored::Taken, Day::of(received_at));
    }
    Ok(())
}

/// The Organisations that sent `waiting`, each once.
fn organisations_of(waiting: &[(i64, Arc<Envelope>)]) -> BTreeSet<i64> {
    waiting.iter().map(|(_, it)| it.organisation_id).collect()
}

/// Reads what is in the envelopes, and saves the payloads of the Events. Those of the envelopes in `known`
/// are left out.
fn prepare(
    payloads: &Payloads,
    dictionaries: &mut Dictionaries,
    waiting: &[(i64, Arc<Envelope>)],
    known: &HashSet<i64>,
) -> Result<(Vec<NewEvent>, NewLogs), Error> {
    let mut saving = payloads.save();
    let mut events = Vec::new();
    let mut logs = NewLogs::default();
    for (id, envelope) in waiting {
        let event_id = envelope.event_id.filter(|_| !known.contains(id));
        for item in Items::new(&envelope.items) {
            let item = item.map_err(|_| Error::Malformed)?;
            match (item.kind.as_str(), event_id) {
                (envelope::EVENT, Some(event_id)) => {
                    let event = parse_payload(item.payload).ok_or(Error::Malformed)?;
                    let event = NewEvent::new(*id, envelope, event_id, &event);
                    saving.add(&event.payload, item.payload)?;
                    events.push(event);
                }
                (envelope::LOGS, _) => {
                    let added = logs.add(dictionaries, *id, envelope, item.payload)?;
                    added.map_err(|_| Error::Malformed)?;
                }
                _ => {}
            }
        }
    }
    saving.finish()?;
    Ok((events, logs))
}
