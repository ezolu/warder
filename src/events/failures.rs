//! The Issues of Cron Monitors: each is about the runs of one job in one Environment, and has failures where other Issues
//! have Events. `cron_monitors` says when there are enough of them.
//!
//! What has become of such an Issue is in [`lifecycle`], as for any other. No run comes from a Release, so it cannot be
//! resolved in one. While it is muted, a success leaves it so.

use jiff::Timestamp;
use rusqlite::{OptionalExtension, Row, Transaction};

use super::{
    State,
    hours::{self, Hours},
    index::{self, NewRows, Owner},
    lifecycle::{self, Unwatched},
    storing::add_environment,
    summary,
};
use crate::{
    cron_monitors::{CronMonitor, Judgement},
    people::Member,
    storage::{self, timestamp},
};

/// The job that an Issue is about.
#[derive(Clone, Debug)]
pub struct Job {
    /// `None` if its Cron Monitor is deleted.
    pub watched: Option<Watched>,
    pub last_failure: Judgement,
}

/// An Environment of a Cron Monitor, with how many runs in a row have failed or succeeded there, and how many it takes.
#[derive(Clone, Debug)]
pub struct Watched {
    pub monitor: i64,
    pub name: String,
    pub environment: String,
    pub failures: u32,
    pub failures_to_open: u32,
    pub successes: u32,
    pub successes_to_resolve: u32,
    /// Whether someone stopped expecting runs there, until the next Check-in.
    pub is_stopped: bool,
}

/// A run that failed, was missed or took too long.
pub struct Failure<'a> {
    pub organisation: i64,
    pub project: i64,
    /// The id of the Environment, and its name.
    pub environment: (i64, &'a str),
    pub monitor: &'a CronMonitor,
    pub judgement: Judgement,
    /// When it became true.
    pub at: Timestamp,
    /// From [`next_place`].
    pub place: i64,
    /// Whether the run is not yet among those that failed in a row.
    pub is_another_run: bool,
    /// Whether so many have failed in a row that the Issue is to be open.
    pub are_enough: bool,
}

/// A place in the order of the Events, after all that are stored. None of them will have it as its id.
pub fn next_place(main: &Transaction<'_>) -> rusqlite::Result<i64> {
    let next = main
        .prepare_cached(
            "UPDATE sqlite_sequence SET seq = seq + 1 WHERE name = 'events' RETURNING seq",
        )?
        .query_row([], |row| row.get(0))
        .optional()?;
    if let Some(next) = next {
        return Ok(next);
    }
    // SQLite adds the row with the first Event.
    main.execute(
        "INSERT INTO sqlite_sequence (name, seq) VALUES ('events', 1)",
        [],
    )?;
    Ok(1)
}

/// Adds `failure` to the Issue of its Environment, and opens that if there are enough. If there is no Issue yet, it starts
/// with all those `in_a_row`, the first one first.
pub fn store_failure(
    main: &Transaction<'_>,
    failure: &Failure<'_>,
    in_a_row: impl FnOnce() -> rusqlite::Result<Vec<Timestamp>>,
) -> Result<(), storage::Error> {
    let known = main
        .prepare_cached(
            "SELECT issues.id, last_seen_at, hours FROM cron_issues JOIN issues ON issues.id = issue_id
            WHERE cron_environment_id = ?1",
        )?
        .query_row([failure.environment.0], |row| {
            let hours = Hours::from(row.get::<_, hours::Stored>(2)?);
            Ok((row.get(0)?, timestamp(1, row.get(1)?)?, hours))
        })
        .optional()?;
    let Some((issue, last_seen_at, mut hours)) = known else {
        return match failure.are_enough {
            true => create(main, failure, &in_a_row()?),
            false => Ok(()),
        };
    };
    if failure.is_another_run {
        hours.add(last_seen_at, failure.at);
    } else {
        hours.move_on(last_seen_at, failure.at);
    }
    main.prepare_cached(
        "UPDATE issues SET event_count = event_count + ?2, hours = ?3, last_event = ?4,
            left_at = last_seen_at, last_seen_at = max(last_seen_at, ?5)
        WHERE id = ?1",
    )?
    .execute((
        issue,
        failure.is_another_run,
        hours.stored(),
        failure.place,
        failure.at.as_millisecond(),
    ))?;
    main.prepare_cached("UPDATE cron_issues SET last_failure = ?2 WHERE issue_id = ?1")?
        .execute((issue, failure.judgement.name()))?;
    lifecycle::follow_failure(main, issue, failure)
}

/// Creates the Issue. The last of `failures` is this one.
fn create(
    main: &Transaction<'_>,
    failure: &Failure<'_>,
    failures: &[Timestamp],
) -> Result<(), storage::Error> {
    let &Failure {
        organisation,
        project,
        environment: (environment, environment_name),
        monitor,
        ..
    } = failure;
    let first = failures.first().copied().unwrap_or(failure.at);
    let mut hours = Hours::default();
    let mut last = first;
    for at in failures {
        hours.add(last, *at);
        last = last.max(*at);
    }
    hours.move_on(last, failure.at);
    let title = title(monitor, environment_name);
    main.prepare_cached(
        "INSERT INTO issues (organisation_id, project_id, title, event_count, hours, first_seen_at,
            last_seen_at, first_event, last_event)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
    )?
    .execute((
        organisation,
        project,
        &title,
        failures.len() as i64,
        hours.stored(),
        first.as_millisecond(),
        failure.at.max(last).as_millisecond(),
        failure.place,
    ))?;
    let issue = main.last_insert_rowid();
    main.prepare_cached(
        "INSERT INTO cron_issues (issue_id, organisation_id, cron_environment_id, last_failure)
        VALUES (?1, ?2, ?3, ?4)",
    )?
    .execute((issue, organisation, environment, failure.judgement.name()))?;
    let owner = Owner {
        organisation,
        project,
        issue,
    };
    index_job(main, owner, monitor, environment_name)?;
    add_environment(main, (organisation, project), environment_name, failure.at)?;
    summary::count_new_issue(main, (organisation, project), first)?;
    Ok(lifecycle::start_with_failure(main, issue, failure)?)
}

fn title(monitor: &CronMonitor, environment: &str) -> String {
    format!("{} is failing in {environment}", monitor.name)
}

/// Lets the search find the Issue of `monitor` in `environment`.
fn index_job(
    main: &Transaction<'_>,
    owner: Owner,
    monitor: &CronMonitor,
    environment: &str,
) -> Result<(), storage::Error> {
    let words = format!("{}\n{}", title(monitor, environment), monitor.slug);
    let mut rows = NewRows::default();
    rows.add_job(owner, &words, environment);
    rows.store(main)
}

/// Gives the Issues of `monitor` the name that it has now.
pub fn rename_job(main: &Transaction<'_>, monitor: &CronMonitor) -> Result<(), storage::Error> {
    let mut find = main.prepare_cached(
        "SELECT issues.organisation_id, project_id, issues.id, cron_environments.name
        FROM cron_environments JOIN cron_issues ON cron_environment_id = cron_environments.id
        JOIN issues ON issues.id = issue_id
        WHERE cron_monitor_id = ?1",
    )?;
    let found = find.query_map([monitor.id], |row| {
        let owner = Owner {
            organisation: row.get(0)?,
            project: row.get(1)?,
            issue: row.get(2)?,
        };
        Ok((owner, row.get::<_, String>(3)?))
    })?;
    for (owner, environment) in found.collect::<Result<Vec<_>, _>>()? {
        main.prepare_cached("UPDATE issues SET title = ?2 WHERE id = ?1")?
            .execute((owner.issue, title(monitor, &environment)))?;
        index::remove_title(main, owner.issue)?;
        index_job(main, owner, monitor, &environment)?;
    }
    Ok(())
}

/// The id of the Issue of `environment` and what has become of it, if there is one.
pub fn issue_of(
    main: &Transaction<'_>,
    environment: i64,
) -> rusqlite::Result<Option<(i64, State)>> {
    let mut find = main.prepare_cached(
        "SELECT issue_id, state FROM cron_issues JOIN issues ON issues.id = issue_id
        WHERE cron_environment_id = ?1",
    )?;
    let found = find.query_row([environment], |row| {
        Ok((row.get(0)?, State::stored(1, &row.get::<_, String>(1)?)?))
    });
    found.optional()
}

/// Resolves the Issue of `environment`, if it is open, as enough runs in a row have succeeded at `at`.
pub fn resolve_recovered(
    main: &Transaction<'_>,
    environment: i64,
    at: Timestamp,
) -> Result<(), storage::Error> {
    if let Some((issue, State::Open)) = issue_of(main, environment)? {
        lifecycle::recover(main, issue, at)?;
    }
    Ok(())
}

/// Resolves the Issue of `environment`, if it is open, as the Member wants nothing more to be expected there.
pub fn resolve_unwatched(
    main: &Transaction<'_>,
    environment: i64,
    why: Unwatched,
    (member, now): (&Member, Timestamp),
) -> Result<(), storage::Error> {
    if let Some((issue, State::Open)) = issue_of(main, environment)? {
        lifecycle::resolve_unwatched(main, issue, why, Some(member), now)?;
    }
    Ok(())
}

/// Whether `issue` is about a job.
pub(super) fn is_about_job(main: &Transaction<'_>, issue: i64) -> rusqlite::Result<bool> {
    main.prepare_cached("SELECT 1 FROM cron_issues WHERE issue_id = ?1")?
        .exists([issue])
}

/// The job that `issue` is about, if it is about one.
pub(super) fn job(main: &Transaction<'_>, issue: i64) -> rusqlite::Result<Option<Job>> {
    let mut query = main.prepare_cached(
        "SELECT last_failure, cron_monitors.id, coalesce(cron_monitors.name, slug),
            cron_environments.name, failures, failures_to_open, successes, successes_to_resolve,
            stopped_at IS NOT NULL
        FROM cron_issues
        LEFT JOIN cron_environments ON cron_environments.id = cron_environment_id
        LEFT JOIN cron_monitors ON cron_monitors.id = cron_monitor_id
        WHERE issue_id = ?1",
    )?;
    let watched = |row: &Row<'_>, monitor| {
        Ok::<_, rusqlite::Error>(Watched {
            monitor,
            name: row.get(2)?,
            environment: row.get(3)?,
            failures: row.get(4)?,
            failures_to_open: row.get(5)?,
            successes: row.get(6)?,
            successes_to_resolve: row.get(7)?,
            is_stopped: row.get(8)?,
        })
    };
    let job = query.query_row([issue], |row| {
        let monitor: Option<i64> = row.get(1)?;
        Ok(Job {
            watched: monitor.map(|monitor| watched(row, monitor)).transpose()?,
            last_failure: Judgement::stored(0, &row.get::<_, String>(0)?)?,
        })
    });
    job.optional()
}

impl Job {
    /// Whether so many runs in a row have succeeded that the Issue need not be open.
    pub fn is_well(&self) -> bool {
        let watched = self.watched.as_ref();
        watched.is_some_and(|it| it.successes >= it.successes_to_resolve)
    }

    /// Why nothing is expected of the job, if a person wanted that.
    pub fn unwatched(&self) -> Option<Unwatched> {
        match &self.watched {
            None => Some(Unwatched::Deleted),
            Some(watched) => watched.is_stopped.then_some(Unwatched::Stopped),
        }
    }
}

/// When the last failure of an Issue was, of those up to a place.
pub(super) const LAST_FAILURE_BEFORE: &str = "SELECT judged_at FROM judgements
    WHERE cron_environment_id = (SELECT cron_environment_id FROM cron_issues WHERE issue_id = ?1)
        AND place <= ?2 ORDER BY place DESC LIMIT 1";
