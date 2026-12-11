//! Judges the runs: which were missed, late, too long or extra, and how each counts (ADR 0022).
//!
//! Every judgement goes through [`judge`]. Those of one Environment are made in the order of time, as if each had been
//! made at its moment: whatever became due before a Check-in arrived is judged before that is recorded, however long it
//! waited in the Backlog. The timer judges only up to the first Check-in that is still on its way.

use std::{collections::BTreeSet, time::Duration};

use jiff::{SignedDuration, Timestamp};
use rusqlite::{OptionalExtension, Transaction, types::Type};
use tokio::{sync::oneshot, task::JoinHandle};

use super::{
    CronMonitor, CronMonitors,
    in_a_row::{self, Judged},
    periods, read_monitor,
    schedule::{Schedule, Times},
};
use crate::{
    events,
    listening::Listening,
    storage::{self, timestamp},
};

/// How early a start may be and still count as the scheduled run.
pub const EARLY: SignedDuration = SignedDuration::from_mins(1);

/// How long to wait before trying again if what is due could not be judged.
const RETRY: Duration = Duration::from_secs(10);

/// How many Environments are judged in one transaction, so that other work gets its turn.
const JUDGED_TOGETHER: usize = 100;

/// What was found out about a run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Judgement {
    Missed,
    TooLong,
    Succeeded,
    Failed,
}

impl Judgement {
    const ALL: [Self; 4] = [Self::Missed, Self::TooLong, Self::Succeeded, Self::Failed];

    /// As it is stored.
    pub fn name(self) -> &'static str {
        match self {
            Self::Missed => "missed",
            Self::TooLong => "too_long",
            Self::Succeeded => "ok",
            Self::Failed => "error",
        }
    }

    /// Reads the one in the column with the number `column`.
    pub fn stored(column: usize, name: &str) -> rusqlite::Result<Self> {
        let found = Self::ALL.into_iter().find(|it| it.name() == name);
        found.ok_or_else(|| {
            let error = format!("{name} is no judgement").into();
            rusqlite::Error::FromSqlConversionFailure(column, Type::Text, error)
        })
    }
}

/// An Environment of a Cron Monitor, and when its next run is expected.
pub struct Expecting {
    pub id: i64,
    pub organisation_id: i64,
    pub project_id: i64,
    /// `None` until the next Check-in.
    pub next_at: Option<Timestamp>,
    /// When someone stopped expecting runs, until the next Check-in.
    pub stopped_at: Option<Timestamp>,
}

/// Records that `judgement` became true of `run` at `at`, and does what follows for the Issue of `environment`. Each is
/// recorded once, and those of an Environment in order. `monitor` has the settings of that time.
pub fn judge(
    main: &Transaction<'_>,
    environment: &Expecting,
    monitor: &CronMonitor,
    run: i64,
    (judgement, at): (Judgement, Timestamp),
) -> Result<(), storage::Error> {
    let place = match judgement {
        Judgement::Succeeded => None,
        _ => Some(events::next_place(main)?),
    };
    main.prepare_cached(
        "INSERT INTO judgements (organisation_id, cron_environment_id, run_id, judgement, judged_at, place)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
    )?
    .execute((
        environment.organisation_id,
        environment.id,
        run,
        judgement.name(),
        at.as_millisecond(),
        place,
    ))?;
    let judged = Judged {
        id: main.last_insert_rowid(),
        run,
        judgement,
        at,
        place,
    };
    in_a_row::count(main, environment, monitor, &judged)
}

impl CronMonitor {
    pub fn times(&self) -> Option<Times> {
        self.schedule.times(&self.time_zone)
    }

    /// When a run that is expected at `due` is missed.
    pub fn deadline(&self, due: Timestamp) -> Timestamp {
        after_minutes(due, self.may_start_late)
    }

    /// When a run that started at `started_at` has taken too long.
    pub fn limit(&self, started_at: Timestamp) -> Timestamp {
        after_minutes(started_at, self.may_take)
    }
}

fn after_minutes(time: Timestamp, minutes: u32) -> Timestamp {
    time + SignedDuration::from_mins(minutes.into())
}

impl Expecting {
    pub fn read(main: &Transaction<'_>, id: i64) -> Result<Self, storage::Error> {
        let mut find = main.prepare_cached(
            "SELECT cron_environments.organisation_id, project_id, next_at, stopped_at
            FROM cron_environments JOIN cron_monitors ON cron_monitors.id = cron_monitor_id
            WHERE cron_environments.id = ?1",
        )?;
        Ok(find.query_row([id], |row| {
            let next_at: Option<i64> = row.get(2)?;
            let stopped_at: Option<i64> = row.get(3)?;
            Ok(Self {
                id,
                organisation_id: row.get(0)?,
                project_id: row.get(1)?,
                next_at: next_at.map(|next| timestamp(2, next)).transpose()?,
                stopped_at: stopped_at.map(|at| timestamp(3, at)).transpose()?,
            })
        })?)
    }

    /// Expects the next run at `next_at`.
    pub fn expect(
        &mut self,
        main: &Transaction<'_>,
        monitor: &CronMonitor,
        next_at: Option<Timestamp>,
    ) -> rusqlite::Result<()> {
        self.next_at = next_at;
        let deadline = next_at.map(|next| monitor.deadline(next).as_millisecond());
        let sql = "UPDATE cron_environments SET next_at = ?2, deadline_at = ?3 WHERE id = ?1";
        let next_at = next_at.map(Timestamp::as_millisecond);
        main.prepare_cached(sql)?
            .execute((self.id, next_at, deadline))?;
        Ok(())
    }

    /// The first time of a crontab after `after` that has no run yet. One can have started early, or while an earlier
    /// one could still start.
    pub fn next_without_run(
        &self,
        main: &Transaction<'_>,
        times: &Times,
        after: Timestamp,
    ) -> rusqlite::Result<Option<Timestamp>> {
        let mut next = times.next(after);
        while let Some(time) = next
            && self.run_due(main, time)?.is_some()
        {
            next = times.next(time);
        }
        Ok(next)
    }

    /// The run that was expected at `due`, if there is one.
    pub fn run_due(&self, main: &Transaction<'_>, due: Timestamp) -> rusqlite::Result<Option<Due>> {
        let last = self.last_due(main, due)?;
        Ok(last.filter(|last| last.due_at == due))
    }

    /// The last run that was expected at `until` or before.
    pub fn last_due(
        &self,
        main: &Transaction<'_>,
        until: Timestamp,
    ) -> rusqlite::Result<Option<Due>> {
        let mut find = main.prepare_cached(
            "SELECT id, due_at, timing = 'missed' FROM runs
            WHERE cron_environment_id = ?1 AND due_at <= ?2 ORDER BY due_at DESC, id DESC LIMIT 1",
        )?;
        let key = (self.id, until.as_millisecond());
        find.query_row(key, Due::read).optional()
    }

    /// The first run that was expected after `after`.
    pub fn first_due(
        &self,
        main: &Transaction<'_>,
        after: Timestamp,
    ) -> rusqlite::Result<Option<Due>> {
        let mut find = main.prepare_cached(
            "SELECT id, due_at, timing = 'missed' FROM runs
            WHERE cron_environment_id = ?1 AND due_at > ?2 ORDER BY due_at, id LIMIT 1",
        )?;
        let key = (self.id, after.as_millisecond());
        find.query_row(key, Due::read).optional()
    }

    /// Judges whatever became due up to `until`, in the order in which it did.
    pub fn catch_up(
        &mut self,
        main: &Transaction<'_>,
        monitor: &CronMonitor,
        until: Timestamp,
    ) -> Result<(), storage::Error> {
        let mut find = main.prepare_cached(
            "SELECT id, started_at, limit_at FROM runs
            WHERE cron_environment_id = ?1 AND limit_at <= ?2
            ORDER BY limit_at, id LIMIT 1",
        )?;
        loop {
            let over = find.query_row((self.id, until.as_millisecond()), |row| {
                Ok((
                    row.get(0)?,
                    timestamp(1, row.get(1)?)?,
                    timestamp(2, row.get(2)?)?,
                ))
            });
            let over: Option<(i64, _, _)> = over.optional()?;
            let due = self.next_at.map(|next| (next, monitor.deadline(next)));
            let due = due.filter(|(_, deadline)| *deadline <= until);
            match (over, due) {
                (Some((run, started_at, limit)), due)
                    if due.is_none_or(|(_, deadline)| limit <= deadline) =>
                {
                    self.pass_limit(main, monitor, run, (started_at, limit))?;
                }
                (_, Some((due, deadline))) => self.miss(main, monitor, (due, deadline), until)?,
                _ => return Ok(()),
            }
        }
    }

    /// `run` did not end before `limit`, as far as Warder knows. If it may not have heard the end, nobody can tell.
    fn pass_limit(
        &self,
        main: &Transaction<'_>,
        monitor: &CronMonitor,
        run: i64,
        (started_at, limit): (Timestamp, Timestamp),
    ) -> Result<(), storage::Error> {
        let not_heard = periods::last_not_heard(main, self.project_id, started_at, limit)?;
        let is_too_long = not_heard.is_none();
        main.prepare_cached("UPDATE runs SET limit_at = NULL, is_too_long = ?2 WHERE id = ?1")?
            .execute((run, is_too_long))?;
        if is_too_long {
            judge(main, self, monitor, run, (Judgement::TooLong, limit))?;
        }
        Ok(())
    }

    /// The run that was expected at `due` did not start before `deadline`, as far as Warder knows. If it may not have
    /// heard the start, this one is left out. `until` is as in [`Expecting::catch_up`].
    fn miss(
        &mut self,
        main: &Transaction<'_>,
        monitor: &CronMonitor,
        (due, deadline): (Timestamp, Timestamp),
        until: Timestamp,
    ) -> Result<(), storage::Error> {
        let Some(times) = monitor.times() else {
            return Ok(self.expect(main, monitor, None)?);
        };
        let not_heard = periods::last_not_heard(main, self.project_id, due - EARLY, deadline)?;
        if not_heard.is_none() {
            main.prepare_cached(
                "INSERT INTO runs (organisation_id, cron_environment_id, due_at, timing, started_at)
                VALUES (?1, ?2, ?3, 'missed', ?3)",
            )?
            .execute((self.organisation_id, self.id, due.as_millisecond()))?;
            let run = main.last_insert_rowid();
            judge(main, self, monitor, run, (Judgement::Missed, deadline))?;
        }
        let next = match &times {
            // It may have started as late as that.
            Times::Interval { .. } => times.next(not_heard.map_or(due, |last| last.max(due))),
            Times::Crontab(..) => {
                // Those up to then have the same fate. It can take many of them to get there.
                let left_out = not_heard.map(|last| {
                    let last = last + EARLY - SignedDuration::from_millis(1);
                    let open = until - SignedDuration::from_mins(monitor.may_start_late.into());
                    last.min(open)
                });
                let after = left_out.map_or(due, |last| last.max(due));
                self.next_without_run(main, &times, after)?
            }
        };
        Ok(self.expect(main, monitor, next)?)
    }
}

/// A run that was expected.
pub struct Due {
    pub id: i64,
    pub due_at: Timestamp,
    /// Whether it was missed and has not started since.
    pub is_missed: bool,
}

impl Due {
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            due_at: timestamp(1, row.get(1)?)?,
            is_missed: row.get(2)?,
        })
    }
}

/// Where a run that starts has its place.
pub enum Place {
    /// It was expected then.
    Scheduled(Timestamp),
    /// It is the run with this id, which was missed.
    Late(i64),
    Extra,
}

impl Expecting {
    /// Finds the place of a run that started at `started_at`, of which Warder heard at `now`, and expects the next one.
    /// Whatever was due by then is judged already.
    pub fn start(
        &mut self,
        main: &Transaction<'_>,
        monitor: &CronMonitor,
        started_at: Timestamp,
        now: Timestamp,
    ) -> Result<Place, storage::Error> {
        let Some(times) = monitor.times() else {
            return Ok(Place::Extra);
        };
        let place = match (&monitor.schedule, &times) {
            (Schedule::Crontab(_), Times::Crontab(crontab, zone)) => {
                let last = crontab.last(started_at, zone);
                let next = times.next(started_at);
                let place = self.place(main, monitor, started_at, (last, next))?;
                let next = match (self.next_at, &place) {
                    (Some(next), Place::Scheduled(due)) if next == *due => {
                        self.next_without_run(main, &times, next)?
                    }
                    (Some(next), _) => Some(next),
                    (None, Place::Scheduled(due)) => {
                        self.next_without_run(main, &times, now.max(*due))?
                    }
                    (None, _) => self.next_without_run(main, &times, now)?,
                };
                self.expect(main, monitor, next)?;
                place
            }
            _ => {
                let place = self.place_in_interval(main, started_at)?;
                self.expect(main, monitor, self.next_at.max(times.next(started_at)))?;
                place
            }
        };
        Ok(place)
    }

    /// The same for a crontab, whose `last` time up to the start and `next` after it are given.
    fn place(
        &self,
        main: &Transaction<'_>,
        monitor: &CronMonitor,
        started_at: Timestamp,
        (last, next): (Option<Timestamp>, Option<Timestamp>),
    ) -> Result<Place, storage::Error> {
        let early = next.filter(|next| {
            let until_next = next.duration_since(started_at);
            let since_last = last.map(|last| started_at.duration_since(last));
            // If the times are only a minute apart, it is for the nearest.
            let is_nearest =
                since_last.is_none_or(|since| until_next + since > EARLY || until_next < since);
            until_next <= EARLY && is_nearest
        });
        for due in [early, last].into_iter().flatten() {
            match self.run_due(main, due)? {
                Some(run) if run.is_missed => return Ok(Place::Late(run.id)),
                Some(_) => {}
                None if self.is_open(main, monitor, started_at, due)? => {
                    return Ok(Place::Scheduled(due));
                }
                None => {}
            }
        }
        // An earlier one may still start, if it may be later than the next.
        if let Some(open) = self.next_at.filter(|open| *open <= started_at) {
            return Ok(Place::Scheduled(open));
        }
        // The schedule may have changed since that one was missed.
        let missed = self.last_due(main, started_at)?;
        let missed = missed.filter(|run| run.is_missed && last.is_none_or(|it| it <= run.due_at));
        Ok(missed.map_or(Place::Extra, |run| Place::Late(run.id)))
    }

    /// Whether a run that started at `started_at` can be the one that was expected at `due`, which has none.
    fn is_open(
        &self,
        main: &Transaction<'_>,
        monitor: &CronMonitor,
        started_at: Timestamp,
        due: Timestamp,
    ) -> Result<bool, storage::Error> {
        let deadline = monitor.deadline(due);
        let Some(next_at) = self.next_at else {
            // Nothing was expected, but this may be when it runs.
            return Ok(started_at < deadline);
        };
        if next_at <= due {
            return Ok(true);
        }
        // It was left out because Warder may not have heard its start. Nothing was expected before the first Check-in.
        let sql = "SELECT first_check_in_at FROM cron_environments WHERE id = ?1";
        let first = main
            .prepare_cached(sql)?
            .query_row([self.id], |row| row.get(0));
        let first: i64 = first?;
        let not_heard = periods::last_not_heard(main, self.project_id, due - EARLY, deadline)?;
        Ok(first < due.as_millisecond() && not_heard.is_some())
    }

    /// With an interval, each start is for the run that was expected, unless that was missed: then it is that one.
    fn place_in_interval(
        &self,
        main: &Transaction<'_>,
        started_at: Timestamp,
    ) -> rusqlite::Result<Place> {
        let Some(next_at) = self.next_at else {
            return Ok(Place::Scheduled(started_at));
        };
        if next_at <= started_at {
            return Ok(Place::Scheduled(next_at));
        }
        // If the job reports only its result, the run that was missed can have started before it was expected.
        let last = self.last_due(main, started_at)?;
        let missed = match last.filter(|run| run.is_missed) {
            None => self
                .first_due(main, started_at)?
                .filter(|run| run.is_missed),
            missed => missed,
        };
        Ok(missed.map_or(Place::Scheduled(started_at), |run| Place::Late(run.id)))
    }
}

const OVERDUE: &str = "SELECT cron_environments.id, project_id, deadline_at AS at
    FROM cron_environments JOIN cron_monitors ON cron_monitors.id = cron_monitor_id
    WHERE deadline_at <= ?1
    UNION ALL
    SELECT cron_environments.id, project_id, limit_at
    FROM runs JOIN cron_environments ON cron_environments.id = cron_environment_id
    JOIN cron_monitors ON cron_monitors.id = cron_monitor_id
    WHERE limit_at <= ?1";

/// The Environments in which something is due at `now`, up to `most`. Those of a Project that Warder has not caught up
/// with are left out: [`Listening::caught_up`] says when to ask again.
fn overdue(
    main: &Transaction<'_>,
    listening: &Listening,
    now: Timestamp,
    most: usize,
) -> Result<BTreeSet<i64>, storage::Error> {
    let mut query = main.prepare_cached(OVERDUE)?;
    let mut rows = query.query([now.as_millisecond()])?;
    let mut found = BTreeSet::new();
    while found.len() < most
        && let Some(row) = rows.next()?
    {
        let at = timestamp(2, row.get(2)?)?;
        if listening.is_recorded_until(row.get(1)?, at) {
            found.insert(row.get(0)?);
        }
    }
    Ok(found)
}

/// When something can be judged next, if anything is expected.
pub fn next_due(
    main: &Transaction<'_>,
    listening: &Listening,
    now: Timestamp,
) -> Result<Option<Timestamp>, storage::Error> {
    if has_due(main, listening, now)? {
        return Ok(Some(now));
    }
    let mut find = main.prepare_cached(
        "SELECT min(at) FROM (
            SELECT min(deadline_at) AS at FROM cron_environments WHERE deadline_at > ?1
            UNION ALL SELECT min(limit_at) FROM runs WHERE limit_at > ?1
        )",
    )?;
    let next: Option<i64> = find.query_row([now.as_millisecond()], |row| row.get(0))?;
    Ok(next.map(|next| timestamp(0, next)).transpose()?)
}

/// Whether anything can be judged at `now`.
pub fn has_due(
    main: &Transaction<'_>,
    listening: &Listening,
    now: Timestamp,
) -> Result<bool, storage::Error> {
    Ok(!overdue(main, listening, now, 1)?.is_empty())
}

/// Judges what is due, in up to [`JUDGED_TOGETHER`] Environments.
pub fn judge_due(
    main: &Transaction<'_>,
    listening: &Listening,
    now: Timestamp,
) -> Result<(), storage::Error> {
    for environment in overdue(main, listening, now, JUDGED_TOGETHER)? {
        let mut environment = Expecting::read(main, environment)?;
        let monitor = main
            .prepare_cached(
                "SELECT * FROM cron_monitors
                WHERE id = (SELECT cron_monitor_id FROM cron_environments WHERE id = ?1)",
            )?
            .query_row([environment.id], read_monitor)?;
        let until = listening.recorded_until(environment.project_id).min(now);
        environment.catch_up(main, &monitor, until)?;
    }
    Ok(())
}

/// The one task that judges what becomes due while nothing arrives. It sleeps until then, and has no timer if nothing is
/// expected.
pub struct Judging {
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Judging {
    /// Starts with what became due while Warder did not run.
    pub fn start(cron_monitors: CronMonitors) -> Self {
        let (stop, stopping) = oneshot::channel();
        let task = tokio::spawn(run(cron_monitors, stopping));
        Self { stop, task }
    }

    pub async fn stop(self) {
        let _ = self.stop.send(());
        let _ = self.task.await;
    }
}

async fn run(cron_monitors: CronMonitors, mut stopping: oneshot::Receiver<()>) {
    let CronMonitors {
        storage,
        clock,
        next_due,
    } = &cron_monitors;
    let mut next_due = next_due.subscribe();
    let mut due = Some(clock.now());
    loop {
        let is_due = async {
            match due {
                Some(due) => clock.sleep_until(due).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            _ = &mut stopping => return,
            // Cannot fail: `cron_monitors` holds the sender.
            _ = next_due.changed() => {
                due = *next_due.borrow_and_update();
                continue;
            }
            () = storage.listening().caught_up() => {}
            () = is_due => {}
        }
        due = match cron_monitors.judge_due().await {
            Ok(()) => *next_due.borrow_and_update(),
            Err(error) => {
                tracing::error!(%error, "runs that are due could not be judged, and will be tried again");
                Some(clock.now() + RETRY)
            }
        };
    }
}
