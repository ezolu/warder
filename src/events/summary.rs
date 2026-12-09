//! What the Dashboard shows of each Project: its new Issues, its Regressed Issues and its Events.
//!
//! They are counted as Events arrive, by the hours of the clock, so a page only adds up hours. An Event counts when it
//! happened, and an Issue is new when it was first seen, as the lists say it. A Regression is something that Warder
//! notices, so it counts when its Event arrived, also if that happened long before. What a list has that a figure opens
//! is in `list.rs`, and has to be the same.

use std::collections::HashSet;

use jiff::{SignedDuration, Timestamp};
use rusqlite::Transaction;

use super::{Issue, read_issue};
use crate::{
    projects::Project,
    storage::{self, timestamp},
};

/// In milliseconds.
const HOUR: i64 = 60 * 60 * 1000;

/// How many Regressions and how many new Issues are shown.
const SHOWN: usize = 5;

/// A time from its start until just before its end.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Period {
    pub start: Timestamp,
    pub end: Timestamp,
}

impl Period {
    /// So many hours of the clock, of which the last is that of `now`.
    pub fn last_hours(hours: i64, now: Timestamp) -> Option<Self> {
        let end = Timestamp::from_millisecond(hour_of(now) + HOUR).ok()?;
        let start = end.checked_sub(SignedDuration::from_hours(hours)).ok()?;
        Some(Self { start, end })
    }

    /// Both as the database has them.
    pub(super) fn stored(self) -> (i64, i64) {
        (self.start.as_millisecond(), self.end.as_millisecond())
    }
}

/// What makes a figure count an Issue.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Had {
    /// It was first seen.
    Start,
    /// It had a Regression.
    Regression,
    /// It had an Event.
    Event,
}

#[derive(Clone, Debug)]
pub struct Summary {
    /// In the order of the Projects that were asked for.
    pub projects: Vec<Counted>,
    /// The Issues with the last Regressions, each with when that was. The last comes first.
    pub regressions: Vec<(Issue, Timestamp)>,
    /// The Issues that were first seen last, in the same way.
    pub newest: Vec<(Issue, Timestamp)>,
}

/// What is counted of one Project.
#[derive(Clone, Debug)]
pub struct Counted {
    pub new: i64,
    pub regressed: i64,
    /// The Events in each part of the time, the earliest first.
    pub events: Vec<i64>,
    /// Whether it ever had an Issue.
    pub has_any: bool,
}

/// The hour of the clock that has `time` in it, by its start.
fn hour_of(time: Timestamp) -> i64 {
    time.as_millisecond().div_euclid(HOUR) * HOUR
}

/// Counts an Event that happened at `happened_at`. `first_seen_at` is when its Issue had been first seen before, or
/// `None` if the Issue is new.
pub(super) fn count(
    main: &Transaction<'_>,
    (organisation, project): (i64, i64),
    happened_at: Timestamp,
    first_seen_at: Option<Timestamp>,
) -> rusqlite::Result<()> {
    let hour = hour_of(happened_at);
    let before = first_seen_at.map(hour_of);
    if let Some(before) = before.filter(|before| *before > hour) {
        // It is new in an earlier hour than it seemed.
        let sql = "UPDATE event_hours SET new_issues = new_issues - 1
            WHERE project_id = ?1 AND hour_at = ?2";
        main.prepare_cached(sql)?.execute((project, before))?;
    }
    let is_new = before.is_none_or(|before| before > hour);
    main.prepare_cached(
        "INSERT INTO event_hours (project_id, hour_at, organisation_id, events, new_issues)
        VALUES (?1, ?2, ?3, 1, ?4)
        ON CONFLICT DO UPDATE SET events = events + 1, new_issues = new_issues + excluded.new_issues",
    )?
    .execute((project, hour, organisation, is_new))?;
    Ok(())
}

/// Counts the new Issue of a Cron Monitor, which was first seen at `first_seen_at`. Its failures are no Events.
pub(super) fn count_new_issue(
    main: &Transaction<'_>,
    (organisation, project): (i64, i64),
    first_seen_at: Timestamp,
) -> rusqlite::Result<()> {
    main.prepare_cached(
        "INSERT INTO event_hours (project_id, hour_at, organisation_id, events, new_issues)
        VALUES (?1, ?2, ?3, 0, 1)
        ON CONFLICT DO UPDATE SET new_issues = new_issues + 1",
    )?
    .execute((project, hour_of(first_seen_at), organisation))?;
    Ok(())
}

/// Adds a Regression of `issue`, whose Event or failure arrived at `arrived_at`.
pub(super) fn add_regression(
    main: &Transaction<'_>,
    issue: i64,
    arrived_at: Timestamp,
) -> rusqlite::Result<()> {
    // Two can arrive in the same millisecond.
    main.prepare_cached(
        "INSERT INTO regressions (project_id, arrived_at, issue_id, organisation_id)
        SELECT project_id, ?2, id, organisation_id FROM issues WHERE id = ?1
        ON CONFLICT DO NOTHING",
    )?
    .execute((issue, arrived_at.as_millisecond()))?;
    Ok(())
}

pub(super) const HOURS: &str = "SELECT hour_at, events, new_issues FROM event_hours
    WHERE project_id = ?1 AND hour_at >= ?2 AND hour_at < ?3";

/// The Regressions of a Project, the last first.
pub(super) const REGRESSIONS: &str = "SELECT arrived_at, issue_id FROM regressions
    WHERE project_id = ?1 AND arrived_at >= ?2 AND arrived_at < ?3
    ORDER BY arrived_at DESC, issue_id DESC";

pub(super) const NEWEST: &str = "SELECT first_seen_at, id FROM issues
    WHERE project_id = ?1 AND first_seen_at >= ?2 AND first_seen_at < ?3
    ORDER BY first_seen_at DESC, id DESC LIMIT ?4";

/// The Regressed Issues of `project`, each with when its last Regression in `period` was. The last comes first.
pub(super) fn regressed(
    main: &Transaction<'_>,
    project: i64,
    period: Period,
) -> rusqlite::Result<Vec<(i64, i64)>> {
    let (start, end) = period.stored();
    let mut query = main.prepare_cached(REGRESSIONS)?;
    let rows = query.query_map((project, start, end), |row| Ok((row.get(0)?, row.get(1)?)))?;
    let mut found = HashSet::new();
    let mut last = Vec::new();
    for row in rows {
        let (arrived_at, issue) = row?;
        if found.insert(issue) {
            last.push((arrived_at, issue));
        }
    }
    Ok(last)
}

/// Sums up `projects` over `period`, which has whole hours, and their Events in each of `parts` of the same length.
pub fn read(
    main: &Transaction<'_>,
    projects: &[Project],
    period: Period,
    parts: usize,
) -> Result<Summary, storage::Error> {
    let (start, end) = period.stored();
    let length = (end - start) / parts as i64;
    let mut counted = Vec::with_capacity(projects.len());
    let (mut regressions, mut newest) = (Vec::new(), Vec::new());
    for project in projects {
        let mut new = 0;
        let mut events = vec![0; parts];
        let mut hours = main.prepare_cached(HOURS)?;
        let mut hours = hours.query((project.id, start, end))?;
        while let Some(row) = hours.next()? {
            let part = (row.get::<_, i64>(0)? - start) / length;
            events[part as usize] += row.get::<_, i64>(1)?;
            new += row.get::<_, i64>(2)?;
        }
        let regressed = regressed(main, project.id, period)?;
        regressions.extend(regressed.iter().take(SHOWN));
        let mut query = main.prepare_cached(NEWEST)?;
        let key = (project.id, start, end, SHOWN as i64);
        for row in query.query_map(key, |row| Ok((row.get(0)?, row.get(1)?)))? {
            newest.push(row?);
        }
        let mut any = main.prepare_cached("SELECT 1 FROM issues WHERE project_id = ?1 LIMIT 1")?;
        counted.push(Counted {
            new,
            regressed: regressed.len() as i64,
            events,
            has_any: any.exists([project.id])?,
        });
    }
    Ok(Summary {
        projects: counted,
        regressions: last_of(main, regressions)?,
        newest: last_of(main, newest)?,
    })
}

/// The Issues with the last of these times.
fn last_of(
    main: &Transaction<'_>,
    mut issues: Vec<(i64, i64)>,
) -> rusqlite::Result<Vec<(Issue, Timestamp)>> {
    issues.sort_unstable_by(|one, other| other.cmp(one));
    issues.truncate(SHOWN);
    let read = |(at, issue)| Ok((read_issue(main, issue)?, timestamp(0, at)?));
    issues.into_iter().map(read).collect()
}
