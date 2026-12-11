//! Finds the Logs of a trace around a moment, such as that of an error.
//!
//! The index on the trace leads to the few that are closest in each file. So there is nothing to go through, and
//! the time is spent on opening the files of every Project that the trace may have passed through.

use std::cmp::Reverse;

use jiff::{SignedDuration, Timestamp};
use rusqlite::{Connection, params};

use super::{Listed, Period, dictionary::Reader, first_id, read_listed};
use crate::storage::{Day, Error, LogFile, LogFiles, TimeLimit};

/// How far from a moment Logs of the same trace are looked for. Most traces last for seconds, but one in a browser
/// can last as long as a page is open.
const REACH: SignedDuration = SignedDuration::from_hours(24);

/// How many Logs are shown from before the moment, and from after it. The former say what led to it.
const BEFORE: usize = 10;
const AFTER: usize = 5;

/// What is stored of the time of an Event. A Log from the same one counts as from before it.
const MILLISECOND: SignedDuration = SignedDuration::from_millis(1);

/// The time in which a trace is looked for that had something at `moment`.
pub fn period_around(moment: Timestamp) -> Period {
    Period {
        since: moment.checked_sub(REACH).unwrap_or(Timestamp::MIN),
        until: moment.checked_add(REACH).unwrap_or(Timestamp::MAX),
    }
}

/// The Logs of a trace that are closest to a moment.
#[derive(Debug, Default)]
pub struct Around {
    /// The newest first, in both.
    pub after: Vec<Listed>,
    pub before: Vec<Listed>,
    /// Whether there was no time to look into every file.
    pub is_time_up: bool,
    /// Whether a file could not be read. The others were.
    pub has_failed: bool,
}

/// Looks in the Projects with the ids `projects`, in this order for each day, and first on that of `moment`.
pub fn find(
    files: &LogFiles,
    time: &TimeLimit,
    projects: &[i64],
    trace: [u8; 16],
    moment: Timestamp,
) -> Around {
    let Period { since, until } = period_around(moment);
    let after = moment.checked_add(MILLISECOND).unwrap_or(until);
    let today = Day::of(moment);
    let mut around = Around::default();
    for day in [today, today.before(1), today.before(-1)] {
        let is_full = day < today && around.before.len() == BEFORE
            || day > today && around.after.len() == AFTER;
        if is_full || day < Day::of(since) || day > Day::of(until) {
            continue;
        }
        let [since, after, until] = [since, after, until].map(|time| first_id(day, time));
        for &project_id in projects {
            if time.is_up() {
                around.is_time_up = true;
                return around;
            }
            let file = LogFile { project_id, day };
            let read = || {
                let Some((logs, dictionary)) = files.open(file, time)? else {
                    return Ok(None);
                };
                let mut reader = Reader::new(&dictionary)?;
                let mut closest = |sql, from, to, most| {
                    let ids = ids(&logs, sql, trace, (from, to), most)?;
                    read_listed(&logs, &mut reader, file, &ids)
                };
                let newest = "SELECT id FROM logs WHERE trace_id = ?1 AND id >= ?2 AND id < ?3
                    ORDER BY id DESC LIMIT ?4";
                let oldest = "SELECT id FROM logs WHERE trace_id = ?1 AND id >= ?2 AND id < ?3
                    ORDER BY id LIMIT ?4";
                Ok(Some((
                    closest(newest, since, after, BEFORE)?,
                    closest(oldest, after, until, AFTER)?,
                )))
            };
            match time.unless_up(read()) {
                Ok(Some(Some((before, after)))) => around.add(before, after),
                Ok(Some(None)) => {}
                Ok(None) => {
                    around.is_time_up = true;
                    return around;
                }
                Err(error) => {
                    tracing::error!(%error, project_id, %day, "a day of Logs cannot be read");
                    around.has_failed = true;
                }
            }
        }
    }
    around
}

impl Around {
    /// Keeps the closest.
    fn add(&mut self, before: Vec<Listed>, after: Vec<Listed>) {
        self.before.extend(before);
        self.before.sort_by_key(|log| Reverse(log.position));
        self.before.truncate(BEFORE);
        self.after.extend(after);
        self.after.sort_by_key(|log| Reverse(log.position));
        self.after.drain(..self.after.len().saturating_sub(AFTER));
    }
}

fn ids(
    logs: &Connection,
    sql: &str,
    trace: [u8; 16],
    (from, to): (i64, i64),
    most: usize,
) -> Result<Vec<i64>, Error> {
    if from >= to {
        return Ok(Vec::new());
    }
    let mut query = logs.prepare(sql)?;
    let ids = query.query_map(params![trace, from, to, most as i64], |row| row.get(0))?;
    Ok(ids.collect::<Result<_, _>>()?)
}
