//! The Backlog: what was accepted and is not processed yet, in a database of its own (ADR 0015).

use std::{
    collections::{BTreeSet, HashMap, VecDeque},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use jiff::Timestamp;
use rusqlite::{Connection, ErrorCode, OptionalExtension, Transaction};

use super::{Error, timestamp};
use crate::{
    listening::Listening,
    room::{Room, Sender, Sharing},
};

/// How much the Backlog holds at most, in bytes, without Check-ins.
pub(super) const SIZE: usize = 256 * 1024 * 1024;
/// How much it holds of Check-ins. Each is a few hundred bytes, and they are processed first, so this only fills if
/// processing has failed for long.
const CHECK_INS_SIZE: usize = 32 * 1024 * 1024;

/// What an envelope takes on disk beside its items, in bytes, with some to spare.
const ROW: usize = 100;

/// How much is handed out to be processed at once. One envelope always is, whatever its size.
const ENVELOPES_AT_ONCE: usize = 32;
const BYTES_AT_ONCE: usize = 2 * 1024 * 1024;

/// How often an envelope can fail before it is set aside.
const TRIES: i64 = 3;
/// How long one that was set aside is kept, and how much of them in all, in bytes.
const KEPT_ASIDE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const MOST_ASIDE: usize = 10 * 1024 * 1024;
/// How much is kept of the reason, in characters.
const LONGEST_REASON: usize = 1000;

/// Where an envelope waits. Each queue has its own room and its own turns, and one that fails holds up only its own.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum Queue {
    /// These are processed first (ADR 0014).
    CheckIns,
    EventsAndLogs,
}

impl Queue {
    fn is_check_in(self) -> bool {
        self == Self::CheckIns
    }

    fn stored(is_check_in: bool) -> Self {
        match is_check_in {
            true => Self::CheckIns,
            false => Self::EventsAndLogs,
        }
    }
}

/// The room in each queue.
#[derive(Clone)]
pub(super) struct Rooms {
    check_ins: Room,
    events_and_logs: Room,
}

impl Rooms {
    pub fn new(sharing: Sharing) -> Self {
        Self {
            check_ins: Room::new(CHECK_INS_SIZE, sharing),
            events_and_logs: Room::new(SIZE, sharing),
        }
    }

    pub fn of(&self, queue: Queue) -> &Room {
        match queue {
            Queue::CheckIns => &self.check_ins,
            Queue::EventsAndLogs => &self.events_and_logs,
        }
    }
}

/// What Warder keeps of an envelope that an SDK sent. Its Check-ins are kept as an envelope of their own.
#[derive(Debug)]
pub(crate) struct Envelope {
    pub queue: Queue,
    pub organisation_id: i64,
    pub project_id: i64,
    pub received_at: Timestamp,
    /// The id of the Event in it, if there is one.
    pub event_id: Option<[u8; 16]>,
    /// The items to process, as `ingest::envelope` frames them.
    pub items: Vec<u8>,
    /// How many bytes of Logs the items have, as ADR 0017 counts them.
    pub log_bytes: i64,
}

impl Envelope {
    /// How much room it takes in the Backlog.
    pub fn size(&self) -> usize {
        Self::size_with(self.items.len())
    }

    /// How much room one with so many bytes of items takes.
    pub fn size_with(items: usize) -> usize {
        ROW + items
    }
}

/// An envelope in the Backlog. Cloning it is cheap.
#[derive(Clone, Debug)]
pub(crate) struct Waiting {
    pub id: i64,
    pub queue: Queue,
    pub sender: Sender,
    /// An error if this one cannot be read. The others still can.
    pub envelope: Result<Arc<Envelope>, Arc<Error>>,
}

/// Saves the envelopes in one transaction, so with one sync to disk.
pub(super) fn save<'a>(
    backlog: &mut Connection,
    envelopes: impl Iterator<Item = &'a Envelope>,
) -> Result<(), Error> {
    let transaction = backlog.transaction()?;
    {
        let mut insert = transaction.prepare_cached(
            "INSERT INTO envelopes
                (organisation_id, project_id, received_at, event_id, items, is_check_in, log_bytes)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?;
        for envelope in envelopes {
            insert.execute((
                envelope.organisation_id,
                envelope.project_id,
                envelope.received_at.as_millisecond(),
                envelope.event_id,
                &envelope.items,
                envelope.queue.is_check_in(),
                envelope.log_bytes,
            ))?;
        }
    }
    Ok(transaction.commit()?)
}

/// Gives the envelopes of a new Backlog ids above those of any that was there before it, because the main database
/// compares them: the first is the time in milliseconds, and there were never as many envelopes as that. Nothing
/// changes if it has had ids before.
pub(super) fn start_ids(backlog: &Connection, now: Timestamp) -> Result<(), Error> {
    let sql = "INSERT INTO sqlite_sequence (name, seq) SELECT 'envelopes', ?1
        WHERE NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'envelopes')";
    backlog.execute(sql, [now.as_millisecond().max(0)])?;
    Ok(())
}

/// The id of the envelope that was saved last, also if it is gone.
pub(super) fn last(backlog: &Connection) -> Result<i64, Error> {
    let mut find =
        backlog.prepare_cached("SELECT seq FROM sqlite_sequence WHERE name = 'envelopes'")?;
    Ok(find.query_row([], |row| row.get(0))?)
}

/// Counts what waits already in `rooms`, and its Check-ins in `listening`.
pub(super) fn count(
    backlog: &Connection,
    rooms: &Rooms,
    listening: &Listening,
) -> Result<(), Error> {
    let mut query = backlog.prepare(
        "SELECT organisation_id, project_id, sum(length(items) + ?1), is_check_in FROM envelopes
        GROUP BY is_check_in, organisation_id, project_id",
    )?;
    let mut rows = query.query([Envelope::size_with(0) as i64])?;
    while let Some(row) = rows.next()? {
        let sender = Sender {
            organisation_id: row.get(0)?,
            project_id: row.get(1)?,
        };
        let room = rooms.of(Queue::stored(row.get(3)?));
        room.count(sender, bytes(row.get(2)?));
    }
    let sql = "SELECT project_id, received_at FROM envelopes WHERE is_check_in = 1";
    let mut query = backlog.prepare(sql)?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        // If the time is damaged, it will be set aside.
        if let Ok(received_at) = timestamp(1, row.get(1)?) {
            listening.count(row.get(0)?, received_at);
        }
    }
    Ok(())
}

/// What SQLite says that something takes.
fn bytes(stored: i64) -> usize {
    usize::try_from(stored).unwrap_or_default()
}

/// Whose turn it is in a queue: Organisations take turns, and so do the Projects of each. Each turn is one
/// envelope.
#[derive(Debug, Default)]
pub(super) struct Turns {
    last_organisation: Option<i64>,
    /// The Project of each Organisation that had the last turn.
    last_projects: HashMap<i64, i64>,
}

/// An Organisation with envelopes to hand out.
struct Lane {
    queue: Queue,
    organisation: i64,
    /// Its Projects with the last envelope that was handed out of each, the next one first.
    projects: Option<VecDeque<(i64, i64)>>,
}

/// The envelopes of `queue` to process next: the oldest of each Project in turn. Those of one Project keep their
/// order. Those in `paused` have no turn.
pub(super) fn next(
    backlog: &Transaction<'_>,
    queue: Queue,
    turns: &mut Turns,
    paused: &BTreeSet<Sender>,
) -> Result<Vec<Waiting>, Error> {
    let is_check_in = i64::from(queue.is_check_in());
    let mut find_organisation = backlog.prepare_cached(
        "SELECT min(organisation_id) FROM envelopes WHERE is_check_in = ?1 AND organisation_id > ?2",
    )?;
    let organisations = after(turns.last_organisation, |mut last| {
        while let Some(organisation) =
            find_organisation.query_row([is_check_in, last], |row| row.get(0))?
        {
            if next_project(backlog, queue, organisation, i64::MIN, paused)?.is_some() {
                return Ok(Some(organisation));
            }
            last = organisation;
        }
        Ok(None)
    })?;
    let mut lanes: VecDeque<_> = organisations
        .into_iter()
        .map(|organisation| Lane {
            queue,
            organisation,
            projects: None,
        })
        .collect();
    let mut next = Vec::new();
    let mut bytes = 0;
    while next.len() < ENVELOPES_AT_ONCE
        && bytes < BYTES_AT_ONCE
        && let Some(mut lane) = lanes.pop_front()
    {
        // If it has no more, it is left out from now on.
        if let Some(waiting) = lane.next(backlog, turns, paused)? {
            bytes += waiting.envelope.as_ref().map_or(0, |it| it.items.len());
            next.push(waiting);
            turns.last_organisation = Some(lane.organisation);
            lanes.push_back(lane);
        }
    }
    Ok(next)
}

/// The first Project of `organisation` after `last` that has envelopes and is not in `paused`.
fn next_project(
    backlog: &Transaction<'_>,
    queue: Queue,
    organisation_id: i64,
    mut last: i64,
    paused: &BTreeSet<Sender>,
) -> rusqlite::Result<Option<i64>> {
    let mut find = backlog.prepare_cached(
        "SELECT min(project_id) FROM envelopes
        WHERE is_check_in = ?1 AND organisation_id = ?2 AND project_id > ?3",
    )?;
    let mut after = |last| {
        let is_check_in = i64::from(queue.is_check_in());
        find.query_row([is_check_in, organisation_id, last], |row| row.get(0))
    };
    while let Some(project_id) = after(last)? {
        let sender = Sender {
            organisation_id,
            project_id,
        };
        if !paused.contains(&sender) {
            return Ok(Some(project_id));
        }
        last = project_id;
    }
    Ok(None)
}

impl Lane {
    fn next(
        &mut self,
        backlog: &Transaction<'_>,
        turns: &mut Turns,
        paused: &BTreeSet<Sender>,
    ) -> Result<Option<Waiting>, Error> {
        let organisation = self.organisation;
        let projects = match &mut self.projects {
            Some(projects) => projects,
            none => {
                let last = turns.last_projects.get(&organisation).copied();
                let projects = after(last, |last| {
                    next_project(backlog, self.queue, organisation, last, paused)
                })?;
                none.insert(projects.into_iter().map(|it| (it, i64::MIN)).collect())
            }
        };
        let mut find_envelope = backlog.prepare_cached(
            "SELECT min(id) FROM envelopes
            WHERE is_check_in = ?1 AND organisation_id = ?2 AND project_id = ?3 AND id > ?4",
        )?;
        while let Some((project, last)) = projects.pop_front() {
            let is_check_in = i64::from(self.queue.is_check_in());
            let after = [is_check_in, organisation, project, last];
            let found = find_envelope.query_row(after, |row| row.get(0));
            if let Some(id) = found? {
                projects.push_back((project, id));
                turns.last_projects.insert(organisation, project);
                let sender = Sender {
                    organisation_id: organisation,
                    project_id: project,
                };
                let envelope = read(backlog, self.queue, id, sender)
                    .map(Arc::new)
                    .map_err(Arc::new);
                return Ok(Some(Waiting {
                    id,
                    queue: self.queue,
                    sender,
                    envelope,
                }));
            }
        }
        Ok(None)
    }
}

fn read(
    backlog: &Transaction<'_>,
    queue: Queue,
    id: i64,
    sender: Sender,
) -> Result<Envelope, Error> {
    let read = || {
        let mut find = backlog.prepare_cached(
            "SELECT received_at, event_id, items, log_bytes FROM envelopes WHERE id = ?1",
        )?;
        find.query_row([id], |row| {
            Ok(Envelope {
                queue,
                organisation_id: sender.organisation_id,
                project_id: sender.project_id,
                received_at: timestamp(0, row.get(0)?)?,
                event_id: row.get(1)?,
                items: row.get(2)?,
                log_bytes: row.get(3)?,
            })
        })
    };
    read().map_err(|error| match error.sqlite_error_code() {
        // SQLite could not read the disk, which says nothing about the envelope.
        Some(code) if code != ErrorCode::DatabaseCorrupt => Error::Sqlite(error),
        _ => Error::DamagedEnvelope(error),
    })
}

/// The ids after `last`, and then from the first one on up to `last`, as many as can have a turn at
/// once. `find` finds the lowest one above another.
fn after(
    last: Option<i64>,
    mut find: impl FnMut(i64) -> rusqlite::Result<Option<i64>>,
) -> Result<Vec<i64>, Error> {
    let last = last.unwrap_or(i64::MIN);
    let mut ids = Vec::new();
    for (mut from, to) in [(last, i64::MAX), (i64::MIN, last)] {
        while ids.len() < ENVELOPES_AT_ONCE
            && let Some(id) = find(from)?.filter(|id| *id <= to)
        {
            ids.push(id);
            from = id;
        }
    }
    Ok(ids)
}

/// Removes the envelopes, and then gives back their room.
pub(super) fn remove(
    backlog: &mut Connection,
    envelopes: &[i64],
    (rooms, listening): (&Rooms, &Listening),
    updating: &mut Updating,
) -> Result<(), Error> {
    let transaction = backlog.transaction()?;
    let keep = updating.keeps(&transaction)?;
    let mut removed = Vec::new();
    for id in envelopes {
        removed.extend(delete(&transaction, *id, keep)?);
    }
    transaction.commit()?;
    for deleted in removed {
        deleted.give_back(rooms);
        if let Some(at) = deleted.check_ins_at {
            listening.recorded(deleted.sender.project_id, at);
        }
    }
    Ok(())
}

/// The room to give back once an envelope is gone.
struct Deleted {
    queue: Queue,
    sender: Sender,
    bytes: usize,
    /// When it arrived, if it has Check-ins.
    check_ins_at: Option<Timestamp>,
}

impl Deleted {
    fn give_back(&self, rooms: &Rooms) {
        rooms.of(self.queue).give_back(self.sender, self.bytes);
    }
}

/// Deletes an envelope and the count of its tries, and keeps it as it was if `keep`. Returns the room to give back once
/// that is committed.
fn delete(backlog: &Transaction<'_>, id: i64, keep: bool) -> rusqlite::Result<Option<Deleted>> {
    if keep {
        let mut copy = backlog.prepare_cached(
            "INSERT OR IGNORE INTO kept_while_updating
                (id, organisation_id, project_id, received_at, event_id, items, is_check_in, log_bytes)
            SELECT id, organisation_id, project_id, received_at, event_id, items, is_check_in, log_bytes
            FROM envelopes WHERE id = ?1",
        )?;
        copy.execute([id])?;
    }
    backlog
        .prepare_cached("DELETE FROM tries WHERE envelope = ?1")?
        .execute([id])?;
    let mut delete = backlog.prepare_cached(
        "DELETE FROM envelopes WHERE id = ?1
        RETURNING organisation_id, project_id, length(items), is_check_in, received_at",
    )?;
    let deleted = delete.query_row([id], |row| {
        let sender = Sender {
            organisation_id: row.get(0)?,
            project_id: row.get(1)?,
        };
        let queue = Queue::stored(row.get(3)?);
        let received_at = timestamp(4, row.get(4)?).ok();
        Ok(Deleted {
            queue,
            sender,
            bytes: Envelope::size_with(bytes(row.get(2)?)),
            check_ins_at: received_at.filter(|_| queue.is_check_in()),
        })
    });
    deleted.optional()
}

/// The tables with what a Project sent, which [`purge`] empties.
#[cfg(test)]
pub(super) const OF_A_PROJECT: [&str; 4] =
    ["envelopes", "tries", "set_aside", "kept_while_updating"];

/// Deletes up to `most` of what `sender` sent: envelopes that wait, with the counts of their tries, and those that were set
/// aside. Then gives back their room. Returns how many there were: fewer than `most` once none are left.
pub(super) fn purge(
    backlog: &mut Connection,
    sender: Sender,
    most: usize,
    (rooms, listening): (&Rooms, &Listening),
    updating: &mut Updating,
) -> Result<usize, Error> {
    let transaction = backlog.transaction()?;
    let keep = updating.keeps(&transaction)?;
    let ids: Vec<i64> = {
        let mut find = transaction.prepare_cached(
            "SELECT id FROM envelopes
            WHERE is_check_in IN (0, 1) AND organisation_id = ?1 AND project_id = ?2 LIMIT ?3",
        )?;
        let found = find.query_map(
            (sender.organisation_id, sender.project_id, most as i64),
            |row| row.get(0),
        )?;
        found.collect::<Result<_, _>>()?
    };
    let mut removed = Vec::new();
    for id in &ids {
        removed.extend(delete(&transaction, *id, keep)?);
    }
    let left = most - ids.len();
    let set_aside = transaction.execute(
        "DELETE FROM set_aside WHERE id IN (SELECT id FROM set_aside WHERE project_id = ?1 LIMIT ?2)",
        (sender.project_id, left as i64),
    )?;
    let purged = ids.len() + set_aside;
    if purged < most {
        // Those of envelopes that are gone.
        transaction.execute(
            "DELETE FROM tries WHERE project_id = ?1",
            [sender.project_id],
        )?;
        // Nothing of it may come back, also if an update goes back to the version before it.
        transaction.execute(
            "DELETE FROM kept_while_updating WHERE project_id = ?1",
            [sender.project_id],
        )?;
    }
    transaction.commit()?;
    for deleted in removed {
        deleted.give_back(rooms);
        if let Some(at) = deleted.check_ins_at {
            listening.recorded(deleted.sender.project_id, at);
        }
    }
    Ok(purged)
}

/// What becomes of an envelope that could not be processed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Failed {
    /// It stays in the Backlog.
    TryAgain,
    /// It was set aside, and is kept until then at the latest.
    SetAside(Timestamp),
}

/// Counts a try of the envelope `id` that failed at `now`. After the last one it is set aside, which gives
/// back its room, and `count` is called first. For that, those that were set aside first may have to go.
pub(super) fn count_failure(
    backlog: &mut Connection,
    ((id, sender), count): (
        (i64, Sender),
        impl FnOnce(&Transaction<'_>) -> Result<(), Error>,
    ),
    (reason, now): (&str, Timestamp),
    (rooms, listening): (&Rooms, &Listening),
    updating: &mut Updating,
) -> Result<Failed, Error> {
    let transaction = backlog.transaction()?;
    let failed: i64 = transaction.query_row(
        "INSERT INTO tries (envelope, organisation_id, project_id, failed) VALUES (?1, ?2, ?3, 1)
        ON CONFLICT DO UPDATE SET failed = failed + 1 RETURNING failed",
        [id, sender.organisation_id, sender.project_id],
        |row| row.get(0),
    )?;
    if failed < TRIES {
        transaction.commit()?;
        return Ok(Failed::TryAgain);
    }
    count(&transaction)?;
    let reason: String = reason.chars().take(LONGEST_REASON).collect();
    transaction.execute(
        "INSERT INTO set_aside
            (organisation_id, project_id, received_at, event_id, items, set_aside_at, reason)
        SELECT organisation_id, project_id, received_at, event_id, items, ?2, ?3
        FROM envelopes WHERE id = ?1",
        (id, now.as_millisecond(), reason),
    )?;
    transaction.execute(
        "DELETE FROM set_aside WHERE id <= (
            SELECT max(id) FROM (
                SELECT id, sum(length(items) + octet_length(reason) + ?1) OVER (ORDER BY id DESC) AS bytes
                FROM set_aside
            ) WHERE bytes > ?2
        )",
        [Envelope::size_with(0) as i64, MOST_ASIDE as i64],
    )?;
    // The version before may be able to process it.
    let keep = updating.keeps(&transaction)?;
    let deleted = delete(&transaction, id, keep)?;
    transaction.commit()?;
    if let Some(deleted) = deleted {
        deleted.give_back(rooms);
        if let Some(at) = deleted.check_ins_at {
            listening.lost(deleted.sender.project_id, at);
        }
    }
    Ok(Failed::SetAside(now + KEPT_ASIDE))
}

/// Deletes what was set aside too long ago. Returns when the next one is due, if there is any.
pub(super) fn expire(backlog: &mut Connection, now: Timestamp) -> Result<Option<Timestamp>, Error> {
    let until = (now - KEPT_ASIDE).as_millisecond();
    let transaction = backlog.transaction()?;
    transaction.execute("DELETE FROM set_aside WHERE set_aside_at <= ?1", [until])?;
    let sql = "SELECT min(set_aside_at) FROM set_aside";
    let first: Option<i64> = transaction.query_row(sql, [], |row| row.get(0))?;
    transaction.commit()?;
    // If the time is damaged, it goes once there is no more room for it.
    let first = first.and_then(|stored| Timestamp::from_millisecond(stored).ok());
    Ok(first.and_then(|first| first.checked_add(KEPT_ASIDE).ok()))
}

/// What was set aside and is still kept, for the Operator.
#[derive(Debug, Default)]
pub(crate) struct SetAside {
    pub envelopes: i64,
    /// What they take, in bytes.
    pub bytes: i64,
    /// The last ones, the newest first.
    pub last: Vec<OneSetAside>,
}

/// An envelope that was set aside.
#[derive(Debug)]
pub(crate) struct OneSetAside {
    pub project_id: i64,
    pub set_aside_at: Timestamp,
    /// Why its last try failed.
    pub reason: String,
}

/// How many of the last ones [`set_aside`] reads.
const LAST_SET_ASIDE: i64 = 10;

/// What was set aside. There is at most 10 MB of it.
pub(super) fn set_aside(backlog: &Connection) -> Result<SetAside, Error> {
    let sql = "SELECT count(*), coalesce(sum(length(items)), 0) FROM set_aside";
    let (envelopes, bytes) = backlog.query_row(sql, [], |row| Ok((row.get(0)?, row.get(1)?)))?;
    let mut last = backlog.prepare(
        "SELECT project_id, set_aside_at, reason FROM set_aside ORDER BY id DESC LIMIT ?1",
    )?;
    let last = last.query_map([LAST_SET_ASIDE], |row| {
        Ok(OneSetAside {
            project_id: row.get(0)?,
            set_aside_at: timestamp(1, row.get(1)?)?,
            reason: row.get(2)?,
        })
    })?;
    Ok(SetAside {
        envelopes,
        bytes,
        last: last.collect::<Result<_, _>>()?,
    })
}

/// Whether anything was set aside.
pub(super) fn has_set_aside(backlog: &Connection) -> Result<bool, Error> {
    let sql = "SELECT EXISTS (SELECT 1 FROM set_aside)";
    Ok(backlog.query_row(sql, [], |row| row.get(0))?)
}

/// The file in the data directory that says that an update is under way.
pub(super) const UPDATING: &str = "updating";

/// Whether an update is under way, which [`UPDATING`] says. Its installer writes it before it takes the backup that the
/// update can go back to, and removes it once the new version is kept. Meanwhile, every envelope that leaves the
/// Backlog is kept as it was, so that the version before can take over all that was answered after that backup.
pub(super) struct Updating {
    path: PathBuf,
    /// Whether anything may have been kept.
    has_kept: bool,
}

impl Updating {
    /// Empties what was kept if no update is under way.
    pub fn open(data_dir: &Path, backlog: &Connection) -> Result<Self, Error> {
        let mut updating = Self {
            path: data_dir.join(UPDATING),
            has_kept: true,
        };
        if !updating.is_under_way() {
            let sql = "SELECT EXISTS (SELECT 1 FROM kept_while_updating)";
            let has_kept: bool = backlog.query_row(sql, [], |row| row.get(0))?;
            if has_kept {
                backlog.execute("DELETE FROM kept_while_updating", [])?;
            }
            updating.has_kept = false;
        }
        Ok(updating)
    }

    fn is_under_way(&self) -> bool {
        // If that cannot be told, keeping costs only room.
        fs::exists(&self.path).unwrap_or(true)
    }

    /// Whether what leaves the Backlog in `transaction` is to be kept. Once no update is under way, it empties what was
    /// kept in it.
    fn keeps(&mut self, transaction: &Transaction<'_>) -> rusqlite::Result<bool> {
        if self.is_under_way() {
            self.has_kept = true;
            return Ok(true);
        }
        if self.has_kept {
            transaction.execute("DELETE FROM kept_while_updating", [])?;
            self.has_kept = false;
        }
        Ok(false)
    }
}
