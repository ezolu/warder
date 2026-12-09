//! What Warder answered `200` for: Events and bytes of Logs, for each Organisation in totals that only go up, and for
//! each Project by the hour for 35 days (ADR 0017). An Extension compares them with its limits.
//!
//! What counts is what ingest answered for, which is the moment that an envelope is saved in the Backlog: from then on it
//! counts, whatever becomes of it. In memory, it is counted then, right after the commit ([`Counts::answered`]). On disk,
//! it is counted as it leaves the Backlog, in whatever way: stored, set aside, or dropped for a Project that is purged.
//! The main database and the Backlog do not commit together, so `counted_envelopes` has the last envelope of each Project
//! that is counted: those of a Project leave in the order of their ids, which only go up, so one that is processed again
//! is not counted again. After a restart, the totals are what is stored, plus what still waits in the Backlog after
//! those envelopes. A crash loses nothing of them.

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, Transaction};

use crate::{
    extension::{Hour, Totals},
    room::Sender,
    storage::{self, Envelope, Queue, Storage},
};

/// How long the hours of each Project are kept, in days.
pub const DAYS_OF_HOURS: u32 = 35;

const HOUR: i64 = 60 * 60 * 1000;

/// The start of the hour that `time` is in, in milliseconds since 1970.
fn hour_of(time: Timestamp) -> i64 {
    hour_at(time.as_millisecond())
}

/// The same for a time in milliseconds since 1970, which may be damaged: it is the first or last hour then, so that it
/// can still be read as a time.
fn hour_at(time: i64) -> i64 {
    let (first, last) = (
        Timestamp::MIN.as_millisecond(),
        Timestamp::MAX.as_millisecond(),
    );
    let time = time.clamp(first, last);
    let hour = time - time.rem_euclid(HOUR);
    if hour < first { hour + HOUR } else { hour }
}

/// Reads what was taken, for an Extension. Cloning it is cheap, and gives the same one.
#[derive(Clone)]
pub struct Usage {
    storage: Storage,
}

impl Usage {
    pub(crate) fn new(storage: Storage) -> Self {
        Self { storage }
    }

    /// What the Organisation has sent that Warder answered `200` for, ever. This is read from memory.
    pub fn totals(&self, organisation_id: i64) -> Totals {
        self.storage.counts().totals(organisation_id)
    }

    /// What the Project has sent that Warder answered `200` for, in each hour that starts from `from` and before `until`,
    /// the first first. Hours without any are left out, and so are those older than 35 days, which expire.
    pub async fn hours(
        &self,
        project_id: i64,
        from: Timestamp,
        until: Timestamp,
    ) -> Result<Vec<Hour>, storage::Error> {
        let (from, until) = (hour_of(from), until.as_millisecond());
        let counts = self.storage.counts().clone();
        // On the writer, which alone changes both, so that what leaves the Backlog meanwhile is counted once. It is a
        // short read of one Project's rows.
        let read = move |main: &Transaction<'_>| {
            let mut query = main.prepare_cached(
                "SELECT hour_at, events, log_bytes FROM taken_hours
                WHERE project_id = ?1 AND hour_at >= ?2 AND hour_at < ?3",
            )?;
            let rows = query.query_map([project_id, from, until], |row| {
                let taken = Totals {
                    events: row.get(1)?,
                    log_bytes: row.get(2)?,
                };
                Ok((row.get(0)?, taken))
            })?;
            let mut hours = counts.lock().waiting_in(project_id, from..until);
            for row in rows {
                let (at, stored) = row?;
                add(hours.entry(at).or_default(), stored);
            }
            Ok::<_, storage::Error>(hours)
        };
        let hours = self.storage.write(read).await?;
        let hours = hours
            .into_iter()
            .filter(|(_, taken)| *taken != Totals::default());
        let hours = hours.map(|(at, taken)| Hour {
            at: Timestamp::from_millisecond(at).unwrap_or(Timestamp::MIN),
            taken,
        });
        Ok(hours.collect())
    }
}

fn add(sum: &mut Totals, more: Totals) {
    sum.events = sum.events.saturating_add(more.events);
    sum.log_bytes = sum.log_bytes.saturating_add(more.log_bytes);
}

fn subtract(sum: &mut Totals, less: Totals) {
    sum.events = sum.events.saturating_sub(less.events);
    sum.log_bytes = sum.log_bytes.saturating_sub(less.log_bytes);
}

/// What Warder answered for, in memory. Cloning it gives the same one. Only the writer changes it, right after a commit.
#[derive(Clone, Default)]
pub(crate) struct Counts(Arc<Mutex<State>>);

#[derive(Default)]
pub(crate) struct State {
    /// Of each Organisation, ever.
    totals: HashMap<i64, Totals>,
    /// Of each Project, in the hour when it last sent, which starts then.
    current: HashMap<i64, (i64, Totals)>,
    /// What still waits in the Backlog, by Project and hour. It is not counted on disk yet.
    waiting: HashMap<i64, BTreeMap<i64, Totals>>,
}

/// An envelope of Events and Logs that leaves the Backlog.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Leaving {
    id: i64,
    sender: Sender,
    hour_at: i64,
    taken: Totals,
}

impl Counts {
    /// What is stored in `main`, and what waits in `backlog` that is not counted there yet.
    pub fn load(main: &Connection, backlog: &Connection, now: Timestamp) -> rusqlite::Result<Self> {
        let mut state = State::default();
        let mut query =
            main.prepare("SELECT organisation_id, events, log_bytes FROM taken_totals")?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let taken = Totals {
                events: row.get(1)?,
                log_bytes: row.get(2)?,
            };
            state.totals.insert(row.get(0)?, taken);
        }
        let this_hour = hour_of(now);
        let sql = "SELECT project_id, events, log_bytes FROM taken_hours WHERE hour_at = ?1";
        let mut query = main.prepare(sql)?;
        let mut rows = query.query([this_hour])?;
        while let Some(row) = rows.next()? {
            let taken = Totals {
                events: row.get(1)?,
                log_bytes: row.get(2)?,
            };
            state.current.insert(row.get(0)?, (this_hour, taken));
        }
        let mut query = main.prepare("SELECT project_id, envelope FROM counted_envelopes")?;
        let counted: HashMap<i64, i64> = query
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?;
        let mut query = backlog.prepare(
            "SELECT id, organisation_id, project_id, received_at, event_id IS NOT NULL, log_bytes FROM envelopes
            WHERE is_check_in = 0",
        )?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let leaving = leaving(row)?;
            let last = counted.get(&leaving.sender.project_id).copied();
            if last.is_none_or(|last| leaving.id > last) {
                state.answered(leaving.sender, leaving.hour_at, leaving.taken);
            }
        }
        Ok(Self(Arc::new(Mutex::new(state))))
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `envelope` was saved in the Backlog, and so answered.
    pub fn answered(&self, envelope: &Envelope) {
        if envelope.queue == Queue::CheckIns {
            return;
        }
        let sender = Sender {
            organisation_id: envelope.organisation_id,
            project_id: envelope.project_id,
        };
        let taken = Totals {
            events: i64::from(envelope.event_id.is_some()),
            log_bytes: envelope.log_bytes,
        };
        self.lock()
            .answered(sender, hour_of(envelope.received_at), taken);
    }

    /// Those were counted on disk, and have left the Backlog or are about to.
    pub fn counted(&self, counted: &[Leaving]) {
        let mut state = self.lock();
        for leaving in counted {
            let project = leaving.sender.project_id;
            let Some(hours) = state.waiting.get_mut(&project) else {
                continue;
            };
            if let Some(hour) = hours.get_mut(&leaving.hour_at) {
                subtract(hour, leaving.taken);
                if *hour == Totals::default() {
                    hours.remove(&leaving.hour_at);
                }
            }
            if hours.is_empty() {
                state.waiting.remove(&project);
            }
        }
    }

    /// Everything of `project` was counted, and it is being purged.
    pub fn forget(&self, project: i64) {
        let mut state = self.lock();
        state.waiting.remove(&project);
        state.current.remove(&project);
    }

    pub fn totals(&self, organisation: i64) -> Totals {
        self.lock()
            .totals
            .get(&organisation)
            .copied()
            .unwrap_or_default()
    }

    /// What `project` sent in the hour that `now` is in.
    pub fn this_hour(&self, project: i64, now: Timestamp) -> Totals {
        let state = self.lock();
        let current = state.current.get(&project);
        let current = current.filter(|(hour_at, _)| *hour_at == hour_of(now));
        current.map(|(_, taken)| *taken).unwrap_or_default()
    }
}

impl State {
    fn answered(&mut self, sender: Sender, hour_at: i64, taken: Totals) {
        add(
            self.totals.entry(sender.organisation_id).or_default(),
            taken,
        );
        let current = self.current.entry(sender.project_id).or_default();
        if current.0 < hour_at {
            *current = (hour_at, Totals::default());
        }
        if current.0 == hour_at {
            add(&mut current.1, taken);
        }
        let hours = self.waiting.entry(sender.project_id).or_default();
        add(hours.entry(hour_at).or_default(), taken);
    }

    fn waiting_in(&self, project: i64, hours: std::ops::Range<i64>) -> BTreeMap<i64, Totals> {
        let waiting = self.waiting.get(&project);
        let waiting = waiting.into_iter().flat_map(|it| it.range(hours.clone()));
        waiting.map(|(at, taken)| (*at, *taken)).collect()
    }
}

fn leaving(row: &rusqlite::Row<'_>) -> rusqlite::Result<Leaving> {
    Ok(Leaving {
        id: row.get(0)?,
        sender: Sender {
            organisation_id: row.get(1)?,
            project_id: row.get(2)?,
        },
        hour_at: hour_at(row.get(3)?),
        taken: Totals {
            events: i64::from(row.get::<_, bool>(4)?),
            log_bytes: row.get(5)?,
        },
    })
}

/// The envelopes with the ids `ids` in `backlog` that have Events and Logs, as they are about to leave it.
pub(crate) fn leaving_of(backlog: &Connection, ids: &[i64]) -> rusqlite::Result<Vec<Leaving>> {
    let mut find = backlog.prepare_cached(
        "SELECT id, organisation_id, project_id, received_at, event_id IS NOT NULL, log_bytes FROM envelopes
        WHERE id = ?1 AND is_check_in = 0",
    )?;
    let mut found = Vec::new();
    for id in ids {
        if let Some(leaving) = find.query_row([id], leaving).optional()? {
            found.push(leaving);
        }
    }
    Ok(found)
}

/// Counts what `leaving` has, unless it was counted before. Returns what it counted.
pub(crate) fn count(main: &Transaction<'_>, leaving: &[Leaving]) -> rusqlite::Result<Vec<Leaving>> {
    let mut by_project: BTreeMap<i64, Vec<Leaving>> = BTreeMap::new();
    for one in leaving {
        by_project
            .entry(one.sender.project_id)
            .or_default()
            .push(*one);
    }
    let mut counted = Vec::new();
    for (project, mut envelopes) in by_project {
        envelopes.sort_by_key(|one| one.id);
        let last = last_counted(main, project)?;
        envelopes.retain(|one| last.is_none_or(|last| one.id > last));
        let Some(newest) = envelopes.last().copied() else {
            continue;
        };
        let mut hours: BTreeMap<i64, Totals> = BTreeMap::new();
        let mut sum = Totals::default();
        for one in &envelopes {
            add(hours.entry(one.hour_at).or_default(), one.taken);
            add(&mut sum, one.taken);
        }
        add_to_total(main, newest.sender.organisation_id, sum)?;
        for (hour_at, taken) in hours {
            add_to_hour(main, newest.sender, hour_at, taken)?;
        }
        counted_up_to(main, newest.sender, newest.id)?;
        counted.extend(envelopes);
    }
    Ok(counted)
}

/// Counts everything of `sender` that waits in `backlog`, unless it was counted before, as the Purge is about to remove
/// it. Its hours are left out, as they go with it.
pub(crate) fn count_all_of(
    main: &Transaction<'_>,
    backlog: &Connection,
    sender: Sender,
) -> rusqlite::Result<()> {
    let last = last_counted(main, sender.project_id)?;
    let sql = "SELECT max(id), count(event_id), total(log_bytes) FROM envelopes
        WHERE is_check_in = 0 AND organisation_id = ?1 AND project_id = ?2 AND id > ?3";
    let (newest, events, log_bytes): (Option<i64>, i64, f64) = backlog.query_row(
        sql,
        [
            sender.organisation_id,
            sender.project_id,
            last.unwrap_or(i64::MIN),
        ],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let Some(newest) = newest else {
        return Ok(());
    };
    let sum = Totals {
        events,
        log_bytes: log_bytes as i64,
    };
    add_to_total(main, sender.organisation_id, sum)?;
    counted_up_to(main, sender, newest)
}

fn last_counted(main: &Transaction<'_>, project: i64) -> rusqlite::Result<Option<i64>> {
    let sql = "SELECT envelope FROM counted_envelopes WHERE project_id = ?1";
    let mut find = main.prepare_cached(sql)?;
    find.query_row([project], |row| row.get(0)).optional()
}

fn add_to_total(main: &Transaction<'_>, organisation: i64, sum: Totals) -> rusqlite::Result<()> {
    let sql = "INSERT INTO taken_totals (organisation_id, events, log_bytes) VALUES (?1, ?2, ?3)
        ON CONFLICT DO UPDATE SET events = events + excluded.events, log_bytes = log_bytes + excluded.log_bytes";
    let mut add = main.prepare_cached(sql)?;
    add.execute([organisation, sum.events, sum.log_bytes])?;
    Ok(())
}

/// Not for a Project that was purged since.
fn add_to_hour(
    main: &Transaction<'_>,
    sender: Sender,
    hour_at: i64,
    taken: Totals,
) -> rusqlite::Result<()> {
    let sql = "INSERT INTO taken_hours (organisation_id, project_id, hour_at, events, log_bytes)
        SELECT ?1, ?2, ?3, ?4, ?5 WHERE EXISTS (SELECT 1 FROM projects WHERE id = ?2)
        ON CONFLICT DO UPDATE SET events = events + excluded.events, log_bytes = log_bytes + excluded.log_bytes";
    let mut add = main.prepare_cached(sql)?;
    let (organisation, project) = (sender.organisation_id, sender.project_id);
    add.execute([
        organisation,
        project,
        hour_at,
        taken.events,
        taken.log_bytes,
    ])?;
    Ok(())
}

/// Not for a Project that was purged since.
fn counted_up_to(main: &Transaction<'_>, sender: Sender, envelope: i64) -> rusqlite::Result<()> {
    let sql = "INSERT INTO counted_envelopes (project_id, organisation_id, envelope)
        SELECT ?1, ?2, ?3 WHERE EXISTS (SELECT 1 FROM projects WHERE id = ?1)
        ON CONFLICT DO UPDATE SET envelope = max(envelope, excluded.envelope)";
    let mut set = main.prepare_cached(sql)?;
    set.execute([sender.project_id, sender.organisation_id, envelope])?;
    Ok(())
}

/// Deletes up to `most` of the hours of `project` from before `before`, in milliseconds since 1970. Returns how many it
/// deleted: fewer than `most` once none are left.
pub(crate) fn expire(
    main: &Transaction<'_>,
    project: i64,
    before: i64,
    most: usize,
) -> rusqlite::Result<usize> {
    let mut delete = main.prepare_cached(EXPIRED)?;
    delete.execute((project, before, most as i64))
}

/// Deletes the hours of the Project `?1` from before `?2`, at most `?3` of them.
pub(crate) const EXPIRED: &str = "DELETE FROM taken_hours WHERE (project_id, hour_at) IN (
    SELECT project_id, hour_at FROM taken_hours WHERE project_id = ?1 AND hour_at < ?2 LIMIT ?3)";

/// When the oldest hour that is kept starts, in milliseconds since 1970. Each Project's is found by its key.
pub(crate) fn oldest(main: &Transaction<'_>) -> rusqlite::Result<Option<i64>> {
    let sql = "SELECT min((SELECT min(hour_at) FROM taken_hours WHERE project_id = projects.id)) FROM projects";
    main.prepare_cached(sql)?.query_row([], |row| row.get(0))
}
