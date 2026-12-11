//! Records Check-ins: each is about a run in one Environment of a Cron Monitor, and can also create that.

use std::collections::BTreeMap;

use jiff::{SignedDuration, Timestamp};
use rusqlite::{OptionalExtension, Transaction};

use super::{
    CronMonitor, FAILURES_TO_OPEN, MAY_START_LATE, MAY_TAKE, SUCCESSES_TO_RESOLVE, SetByCode,
    TIME_ZONE,
    check_in::{CheckIn, Outcome, Settings, Status},
    judging::{Expecting, Judgement, Place, judge},
    read_monitor,
    schedule::{Schedule, Times, Unit},
};
use crate::{
    listening::Listening,
    storage::{self, Envelope, timestamp},
};

/// A Check-in from the Backlog.
pub struct NewCheckIn {
    organisation_id: i64,
    project_id: i64,
    /// The id of its envelope there.
    envelope: i64,
    received_at: Timestamp,
    check_in: CheckIn,
}

impl NewCheckIn {
    /// Reads `item`, as ingest keeps it, in `envelope`, which has the id `waiting` in the Backlog. `None` if it is
    /// damaged.
    pub fn new(waiting: i64, envelope: &Envelope, item: &[u8]) -> Option<Self> {
        Some(Self {
            organisation_id: envelope.organisation_id,
            project_id: envelope.project_id,
            envelope: waiting,
            received_at: envelope.received_at,
            check_in: serde_json::from_slice(item).ok()?,
        })
    }
}

/// Records `check_ins`, which come in the order of the Backlog.
///
/// Each is recorded once, also if it is processed again. Its own id could not tell: without one, it would end another
/// run the second time. So this keeps how far those of each Project are recorded, as the ids in the Backlog only go up.
pub fn store(
    main: &Transaction<'_>,
    check_ins: &[NewCheckIn],
    listening: &Listening,
) -> Result<(), storage::Error> {
    let mut by_project: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for new in check_ins {
        let project = (new.organisation_id, new.project_id);
        by_project.entry(project).or_default().push(new);
    }
    for ((organisation, project), check_ins) in by_project {
        let sql = "SELECT envelope FROM recorded_check_ins WHERE project_id = ?1";
        let mut find = main.prepare_cached(sql)?;
        let recorded = find.query_row([project], |row| row.get(0)).optional()?;
        let recorded: i64 = recorded.unwrap_or(i64::MIN);
        let mut last = recorded;
        // Another one that arrived earlier may only follow.
        let recorded_until = listening.recorded_until(project);
        for new in check_ins {
            if new.envelope > recorded {
                record(main, new, recorded_until.min(new.received_at))?;
                last = new.envelope;
            }
        }
        main.prepare_cached(
            "INSERT INTO recorded_check_ins (project_id, organisation_id, envelope) VALUES (?1, ?2, ?3)
            ON CONFLICT DO UPDATE SET envelope = excluded.envelope",
        )?
        .execute([project, organisation, last])?;
    }
    Ok(())
}

/// Records one, after whatever became due up to `due_until` is judged.
fn record(
    main: &Transaction<'_>,
    new: &NewCheckIn,
    due_until: Timestamp,
) -> Result<(), storage::Error> {
    let Some(monitor) = monitor_of(main, new)? else {
        return Ok(());
    };
    let CheckIn {
        id, status, took, ..
    } = new.check_in;
    let now = new.received_at;
    let environment = environment_of(main, new, monitor.id)?;
    let mut environment = Expecting::read(main, environment)?;
    environment.catch_up(main, &monitor, due_until)?;
    let run = find_run(main, &monitor, environment.id, id, status)?;
    let sent = &new.check_in.settings;
    let changed = update_settings(main, &monitor, sent, run.is_none())?;
    expect_again(main, &monitor, &changed, (now, due_until))?;
    if monitor.runs_at_other_times_than(&changed) {
        // This Check-in may already follow the new schedule.
        environment.next_at = None;
    }
    let monitor = changed;
    let run = match run {
        Some(run) => run,
        None => {
            let took = took.filter(|_| status != Status::InProgress);
            let started_at = now - SignedDuration::from_millis(took.unwrap_or_default());
            let place = environment.start(main, &monitor, started_at, now)?;
            let run = add_run(main, &environment, place)?;
            let limit = monitor.limit(started_at);
            let sql =
                "UPDATE runs SET check_in_id = ?2, started_at = ?3, limit_at = ?4 WHERE id = ?1";
            let (started, limit_at) = (started_at.as_millisecond(), limit.as_millisecond());
            main.prepare_cached(sql)?
                .execute((run, id, started, limit_at))?;
            Found {
                id: run,
                // If this is its result, nobody can tell how long it took, unless the job does.
                started_at: None,
                limit: limit.duration_since(started_at),
                has_ended: false,
                is_too_long: false,
            }
        }
    };
    if environment.stopped_at.is_some_and(|stopped| now < stopped) {
        // It is from before that, and only the next one starts it again.
        environment.expect(main, &monitor, None)?;
    } else if is_closed(main, environment.project_id)? {
        // It arrived before the Project was archived or deleted, or its Organisation closed. Only one after unarchiving or
        // restoring it, or opening the Organisation again, starts it again (ADRs 0012, 0013 and 0018).
        environment.expect(main, &monitor, None)?;
    } else if environment.next_at.is_none() {
        let next = monitor.times().and_then(|times| times.next(now));
        environment.expect(main, &monitor, next)?;
    }
    if environment.next_at.is_some() {
        environment.start_again(main)?;
    }
    match status {
        // If it has ended, the Check-in was sent twice, or the result overtook the start.
        Status::Ended(outcome) if !run.has_ended => {
            end(main, (&environment, &monitor), &run, (outcome, took), now)
        }
        _ => Ok(()),
    }
}

/// Adds a run in its place, and returns its id.
fn add_run(
    main: &Transaction<'_>,
    environment: &Expecting,
    place: Place,
) -> Result<i64, storage::Error> {
    let (due, timing) = match place {
        Place::Scheduled(due) => (Some(due.as_millisecond()), "scheduled"),
        Place::Extra => (None, "extra"),
        Place::Late(run) => {
            main.prepare_cached("UPDATE runs SET timing = 'late' WHERE id = ?1")?
                .execute([run])?;
            return Ok(run);
        }
    };
    main.prepare_cached(
        "INSERT INTO runs (organisation_id, cron_environment_id, due_at, timing, started_at)
        VALUES (?1, ?2, ?3, ?4, 0)",
    )?
    .execute((environment.organisation_id, environment.id, due, timing))?;
    Ok(main.last_insert_rowid())
}

/// Ends `run` at `now`. The job may say how long it took. If that was too long, the run is a failure however it ended.
fn end(
    main: &Transaction<'_>,
    (environment, monitor): (&Expecting, &CronMonitor),
    run: &Found,
    (outcome, took): (Outcome, Option<i64>),
    now: Timestamp,
) -> Result<(), storage::Error> {
    let took = took.map(SignedDuration::from_millis);
    // The system's clock may have been set back.
    let since_start = |started_at| now.duration_since(started_at).max(SignedDuration::ZERO);
    let took = took.or(run.started_at.map(since_start));
    let is_too_long = run.is_too_long || took.is_some_and(|took| took > run.limit);
    main.prepare_cached(
        "UPDATE runs SET ended_at = ?2, result = ?3, took = ?4, is_too_long = ?5, limit_at = NULL
        WHERE id = ?1",
    )?
    .execute((
        run.id,
        now.as_millisecond(),
        outcome.name(),
        took.map(|took| i64::try_from(took.as_millis()).unwrap_or(i64::MAX)),
        is_too_long,
    ))?;
    let judgement = match outcome {
        // That is known already.
        _ if run.is_too_long => return Ok(()),
        _ if is_too_long => Judgement::TooLong,
        Outcome::Succeeded => Judgement::Succeeded,
        Outcome::Failed => Judgement::Failed,
    };
    judge(main, environment, monitor, run.id, (judgement, now))
}

/// The settings of a Cron Monitor changed from `before` to `after` at `now`, for all its Environments. Whatever became
/// due up to `due_until` is judged as it was before.
pub fn expect_again(
    main: &Transaction<'_>,
    before: &CronMonitor,
    after: &CronMonitor,
    (now, due_until): (Timestamp, Timestamp),
) -> Result<(), storage::Error> {
    let has_other_times = before.runs_at_other_times_than(after);
    if !has_other_times && before.may_start_late == after.may_start_late {
        return Ok(());
    }
    let mut find = main.prepare_cached(
        "SELECT id FROM cron_environments WHERE cron_monitor_id = ?1 AND deadline_at <= ?2",
    )?;
    let due = find.query_map([before.id, due_until.as_millisecond()], |row| row.get(0))?;
    for environment in due.collect::<Result<Vec<_>, _>>()? {
        Expecting::read(main, environment)?.catch_up(main, before, due_until)?;
    }
    if has_other_times {
        let sql =
            "SELECT id FROM cron_environments WHERE cron_monitor_id = ?1 AND next_at IS NOT NULL";
        let mut find = main.prepare_cached(sql)?;
        let expecting = find.query_map([before.id], |row| row.get(0))?;
        let times = after.times();
        for environment in expecting.collect::<Result<Vec<_>, _>>()? {
            let mut environment = Expecting::read(main, environment)?;
            let next = match &times {
                // The one that comes next may have started early.
                Some(times @ Times::Crontab(..)) => {
                    environment.next_without_run(main, times, now)?
                }
                Some(times) => times.next(now),
                None => None,
            };
            environment.expect(main, after, next)?;
        }
        return Ok(());
    }
    main.prepare_cached(
        "UPDATE cron_environments SET deadline_at = next_at + ?2 * 60000 WHERE cron_monitor_id = ?1",
    )?
    .execute((before.id, after.may_start_late))?;
    Ok(())
}

impl CronMonitor {
    fn runs_at_other_times_than(&self, other: &Self) -> bool {
        // An interval has no use for a time zone.
        let uses_zone = matches!(self.schedule, Schedule::Crontab(_));
        self.schedule != other.schedule || uses_zone && self.time_zone != other.time_zone
    }
}

/// The Cron Monitor with the slug in the Check-in. If there is none, it is created, or `None` without a schedule.
fn monitor_of(
    main: &Transaction<'_>,
    new: &NewCheckIn,
) -> Result<Option<CronMonitor>, storage::Error> {
    let slug = &new.check_in.slug;
    let sql = "SELECT * FROM cron_monitors WHERE project_id = ?1 AND slug = ?2";
    let mut find = main.prepare_cached(sql)?;
    let known = find.query_row((new.project_id, slug), read_monitor);
    if let Some(known) = known.optional()? {
        return Ok(Some(known));
    }
    let Some(schedule) = &new.check_in.settings.schedule else {
        return Ok(None);
    };
    let project = (new.organisation_id, new.project_id);
    Ok(Some(create(
        main,
        project,
        slug,
        schedule,
        new.received_at,
    )?))
}

/// Creates a Cron Monitor in a Project, which is given with its Organisation. There must be none with that slug. The other
/// settings have their defaults.
pub fn create(
    main: &Transaction<'_>,
    (organisation, project): (i64, i64),
    slug: &str,
    schedule: &Schedule,
    now: Timestamp,
) -> Result<CronMonitor, storage::Error> {
    let (crontab, interval, unit) = columns(schedule);
    let mut create = main.prepare_cached(
        "INSERT INTO cron_monitors (organisation_id, project_id, slug, created_at, crontab, interval,
            interval_unit, time_zone, may_start_late, may_take, failures_to_open, successes_to_resolve, set_by_code)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 0) RETURNING *",
    )?;
    let values = (
        organisation,
        project,
        slug,
        now.as_millisecond(),
        crontab,
        interval,
        unit,
        TIME_ZONE,
        MAY_START_LATE,
        MAY_TAKE,
        FAILURES_TO_OPEN,
        SUCCESSES_TO_RESOLVE,
    );
    Ok(create.query_row(values, read_monitor)?)
}

fn columns(schedule: &Schedule) -> (Option<&str>, Option<i64>, Option<&'static str>) {
    match schedule {
        Schedule::Crontab(crontab) => (Some(crontab), None, None),
        Schedule::Interval { every, unit } => (None, Some(*every), Some(Unit::name(*unit))),
    }
}

/// Saves the settings that were sent, if anything changes, and returns all. Those that were not sent keep their values. If
/// the Check-in starts a run, they are no longer set by code.
fn update_settings(
    main: &Transaction<'_>,
    monitor: &CronMonitor,
    sent: &Settings,
    starts_run: bool,
) -> Result<CronMonitor, storage::Error> {
    let mut changed = monitor.with(sent);
    let before = if starts_run {
        SetByCode::default()
    } else {
        monitor.set_by_code
    };
    changed.set_by_code = before.and(SetByCode::of(sent));
    if changed != *monitor {
        changed.save(main)?;
    }
    Ok(changed)
}

impl CronMonitor {
    /// The same with those of `settings` that are there.
    pub fn with(&self, settings: &Settings) -> Self {
        let schedule = settings.schedule.as_ref();
        let time_zone = settings.time_zone.as_ref();
        Self {
            schedule: schedule.unwrap_or(&self.schedule).clone(),
            time_zone: time_zone.unwrap_or(&self.time_zone).clone(),
            may_start_late: settings.may_start_late.unwrap_or(self.may_start_late),
            may_take: settings.may_take.unwrap_or(self.may_take),
            failures_to_open: settings.failures_to_open.unwrap_or(self.failures_to_open),
            successes_to_resolve: settings
                .successes_to_resolve
                .unwrap_or(self.successes_to_resolve),
            ..self.clone()
        }
    }

    /// Stores its settings, apart from the name.
    pub fn save(&self, main: &Transaction<'_>) -> rusqlite::Result<()> {
        let (crontab, interval, unit) = columns(&self.schedule);
        main.prepare_cached(
            "UPDATE cron_monitors SET crontab = ?2, interval = ?3, interval_unit = ?4, time_zone = ?5,
                may_start_late = ?6, may_take = ?7, failures_to_open = ?8, successes_to_resolve = ?9, set_by_code = ?10
            WHERE id = ?1",
        )?
        .execute((
            self.id,
            crontab,
            interval,
            unit,
            &self.time_zone,
            self.may_start_late,
            self.may_take,
            self.failures_to_open,
            self.successes_to_resolve,
            self.set_by_code.0,
        ))?;
        Ok(())
    }
}

/// The id of the Environment in the Check-in, which is added if this is its first.
fn environment_of(
    main: &Transaction<'_>,
    new: &NewCheckIn,
    monitor: i64,
) -> Result<i64, storage::Error> {
    let name = &new.check_in.environment;
    let sql = "SELECT id FROM cron_environments WHERE cron_monitor_id = ?1 AND name = ?2";
    let mut find = main.prepare_cached(sql)?;
    let known = find.query_row((monitor, name), |row| row.get(0));
    if let Some(known) = known.optional()? {
        return Ok(known);
    }
    main.prepare_cached(
        "INSERT INTO cron_environments (organisation_id, cron_monitor_id, name, first_check_in_at)
        VALUES (?1, ?2, ?3, ?4)",
    )?
    .execute((
        new.organisation_id,
        monitor,
        name,
        new.received_at.as_millisecond(),
    ))?;
    Ok(main.last_insert_rowid())
}

struct Found {
    id: i64,
    /// `None` if this Check-in is the first.
    started_at: Option<Timestamp>,
    /// How long it may take.
    limit: SignedDuration,
    has_ended: bool,
    is_too_long: bool,
}

/// The run that a Check-in is about, if it was recorded before.
fn find_run(
    main: &Transaction<'_>,
    monitor: &CronMonitor,
    environment: i64,
    id: Option<[u8; 16]>,
    status: Status,
) -> Result<Option<Found>, storage::Error> {
    let read = |row: &rusqlite::Row<'_>| {
        let started_at = timestamp(1, row.get(1)?)?;
        let limit: Option<i64> = row.get(2)?;
        let limit = limit.map(|limit| timestamp(2, limit)).transpose()?;
        let limit = limit.unwrap_or(monitor.limit(started_at));
        Ok(Found {
            id: row.get(0)?,
            started_at: Some(started_at),
            limit: limit.duration_since(started_at),
            has_ended: row.get(3)?,
            is_too_long: row.get(4)?,
        })
    };
    let found = match (id, status) {
        (Some(id), _) => main
            .prepare_cached(
                "SELECT id, started_at, limit_at, result IS NOT NULL, is_too_long FROM runs
                WHERE cron_environment_id = ?1 AND check_in_id = ?2",
            )?
            .query_row((environment, id), read),
        (None, Status::Ended(_)) => main
            .prepare_cached(
                "SELECT id, started_at, limit_at, FALSE, is_too_long FROM runs
                WHERE cron_environment_id = ?1 AND result IS NULL AND timing <> 'missed'
                ORDER BY started_at DESC, id DESC LIMIT 1",
            )?
            .query_row([environment], read),
        (None, Status::InProgress) => return Ok(None),
    };
    Ok(found.optional()?)
}

/// Whether the Project with the id `project` is archived or pending deletion, or its Organisation is closed.
fn is_closed(main: &Transaction<'_>, project: i64) -> rusqlite::Result<bool> {
    let sql =
        "SELECT 1 FROM projects JOIN organisations ON organisations.id = projects.organisation_id
        WHERE projects.id = ?1
            AND (archived_at IS NOT NULL OR deleted_at IS NOT NULL OR closed_at IS NOT NULL)";
    main.prepare_cached(sql)?.exists([project])
}
