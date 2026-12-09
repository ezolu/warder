//! The number of Logs in each hour, which the main database keeps (ADR 0021). Logs are in files of their own,
//! and the two do not commit together, so each batch has a number in its file: the main database knows up to
//! which one it has counted, and changes that together with the counts.

use std::{
    collections::{BTreeMap, HashMap},
    ops::Range,
};

use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::{
    Log,
    reading::Period,
    search::Severities,
    slices::{self, Wanted},
    tally::{A_DAY, HOUR, OfName, Reach, Tally, add_name},
};
use crate::storage::{Day, Error, LogFile, LogFiles, TimeLimit, timestamp};

/// How many Log patterns of a Project are kept for each day: the first that came, which are those with the
/// lowest ids in the day's file. The rest are counted together.
pub const MOST_PATTERNS: i64 = 1000;

/// What the Logs that are counted together share, as the column `kind` has it.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
enum Kind {
    All = 0,
    Environment = 1,
    Release = 2,
    Pattern = 3,
}

/// The counts of the batches in one file that the main database does not have yet.
pub struct NewCounts {
    /// The number of the last of these batches.
    pub up_to: i64,
    /// By the start of the hour, the name if there is one, and the number of the severity. In this order,
    /// those that are next to each other in the table are changed one after the other.
    logs: BTreeMap<(i64, Kind, Option<String>, u8), i64>,
}

impl NewCounts {
    pub fn after(counted: i64) -> Self {
        Self {
            up_to: counted,
            logs: BTreeMap::new(),
        }
    }

    pub fn add(&mut self, log: &Log, keeps_pattern: bool) {
        let hour = log.happened_at.as_microsecond().div_euclid(HOUR) * HOUR;
        let mut add = |kind, name: Option<&String>| {
            let key = (hour, kind, name.cloned(), log.severity.0);
            *self.logs.entry(key).or_default() += 1;
        };
        add(Kind::All, None);
        if log.environment.is_some() {
            add(Kind::Environment, log.environment.as_ref());
        }
        if log.release.is_some() {
            add(Kind::Release, log.release.as_ref());
        }
        if log.template.is_some() {
            add(
                Kind::Pattern,
                log.template.as_ref().filter(|_| keeps_pattern),
            );
        }
    }
}

/// As the main database has it.
fn milliseconds(microseconds: i64) -> i64 {
    microseconds / 1000
}

/// The number of the last batch that is counted in each of `files`, in their order.
pub fn counted(main: &Transaction<'_>, files: &[LogFile]) -> Result<Vec<i64>, Error> {
    let mut find = main
        .prepare_cached("SELECT batch FROM counted_logs WHERE project_id = ?1 AND day_at = ?2")?;
    let counted = files.iter().map(|file| {
        let key = (file.project_id, milliseconds(file.day.start()));
        let batch = find.query_row(key, |row| row.get(0)).optional()?;
        Ok(batch.unwrap_or_default())
    });
    counted.collect()
}

/// Deletes up to `most` of the counts of `file`, whose Logs are gone: those of its hours, then the names that they had,
/// and then the number of the last batch that was counted, which must be last. Until it is gone, a batch that is sent
/// again is not counted again. Returns how many rows it deleted: fewer than `most` once none are left.
pub fn forget(main: &Transaction<'_>, file: LogFile, most: usize) -> Result<usize, Error> {
    let LogFile { project_id, day } = file;
    let start = day.start_in_milliseconds();
    let end = start + A_DAY / 1000;
    let deleted = main
        .prepare_cached(
            "DELETE FROM log_counts WHERE (project_id, hour_at, kind, name, severity) IN (
                SELECT project_id, hour_at, kind, name, severity FROM log_counts
                WHERE project_id = ?1 AND hour_at >= ?2 AND hour_at < ?3 LIMIT ?4)",
        )?
        .execute((project_id, start, end, most as i64))?;
    if deleted == most {
        return Ok(deleted);
    }
    let deleted = deleted
        + main
            .prepare_cached(
                "DELETE FROM log_names WHERE id IN (
                    SELECT id FROM log_names WHERE project_id = ?1 AND day_at = ?2 LIMIT ?3)",
            )?
            .execute((project_id, start, (most - deleted) as i64))?;
    if deleted == most {
        return Ok(deleted);
    }
    let sql = "DELETE FROM counted_logs WHERE project_id = ?1 AND day_at = ?2";
    Ok(deleted + main.prepare_cached(sql)?.execute((project_id, start))?)
}

/// The days of Logs before `before` that have counts, by the number of their last batch that was counted.
pub fn counted_before(main: &Transaction<'_>, before: Day) -> Result<Vec<LogFile>, Error> {
    let mut query = main.prepare_cached(
        "SELECT project_id, day_at FROM counted_logs WHERE day_at < ?1 ORDER BY day_at, project_id",
    )?;
    let found = query.query_map([before.start_in_milliseconds()], |row| {
        let day_at = row.get::<_, i64>(1)?;
        let day = timestamp(1, day_at).map(Day::of)?;
        Ok(LogFile {
            project_id: row.get(0)?,
            day,
        })
    })?;
    Ok(found.collect::<Result<_, _>>()?)
}

/// The first day of Logs that has counts, if any has.
pub fn first_counted(main: &Transaction<'_>) -> Result<Option<Day>, Error> {
    let sql = "SELECT min(day_at) FROM counted_logs";
    let first: Option<i64> = main.prepare_cached(sql)?.query_row([], |row| row.get(0))?;
    Ok(first
        .map(|day_at| timestamp(0, day_at))
        .transpose()?
        .map(Day::of))
}

/// Adds the counts of some files, each with the Organisation that it belongs to.
pub fn add(main: &Transaction<'_>, counts: &[(i64, LogFile, NewCounts)]) -> Result<(), Error> {
    let mut find_name = main.prepare_cached(
        "SELECT id FROM log_names
        WHERE project_id = ?1 AND day_at = ?2 AND kind = ?3 AND name = ?4",
    )?;
    let mut add_name = main.prepare_cached(
        "INSERT INTO log_names (project_id, day_at, kind, name, organisation_id)
        VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    let mut add_logs = main.prepare_cached(
        "INSERT INTO log_counts (organisation_id, project_id, hour_at, kind, name, severity, logs)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
        ON CONFLICT DO UPDATE SET logs = logs + excluded.logs",
    )?;
    let mut set_counted = main.prepare_cached(
        "INSERT INTO counted_logs (organisation_id, project_id, day_at, batch)
        VALUES (?1, ?2, ?3, ?4)
        ON CONFLICT DO UPDATE SET batch = excluded.batch",
    )?;
    for (organisation, LogFile { project_id, day }, new) in counts {
        let day = milliseconds(day.start());
        let mut ids = HashMap::new();
        for ((hour, kind, name, severity), logs) in &new.logs {
            let kind_id = *kind as i64;
            let id = match name {
                None => 0,
                Some(name) => match ids.get(&(*kind, name)) {
                    Some(id) => *id,
                    None => {
                        let key = params![project_id, day, kind_id, name];
                        let found = find_name.query_row(key, |row| row.get(0)).optional()?;
                        let id = match found {
                            Some(id) => id,
                            None => add_name.insert(params![
                                project_id,
                                day,
                                kind_id,
                                name,
                                organisation
                            ])?,
                        };
                        ids.insert((*kind, name), id);
                        id
                    }
                },
            };
            let hour = milliseconds(*hour);
            add_logs.execute(params![
                organisation,
                project_id,
                hour,
                kind_id,
                id,
                severity,
                logs
            ])?;
        }
        set_counted.execute((organisation, project_id, day, new.up_to))?;
    }
    Ok(())
}

/// Counts the Logs of `projects` in `period` that have one of `severities`. Whole hours come from the main
/// database, and Logs are only read for the part hours at either end. If the period goes on until `now`, when it
/// was made, its last hour is as good as whole, because no Log is later than that.
///
/// It goes from the newest back, in slices of time, and leaves out the one in which the time is up.
pub fn count(
    files: &LogFiles,
    time: &TimeLimit,
    projects: &[i64],
    severities: Severities,
    period: Period,
    now: Timestamp,
) -> Result<(Tally, Reach), Error> {
    let start = period.since.as_microsecond();
    let mut end = period.until.as_microsecond();
    if period.until > now {
        end = up_to_hour(end);
    }
    let (first, last) = (up_to_hour(start), end.div_euclid(HOUR) * HOUR);
    let parts = if first < last {
        [
            (false, last..end),
            (true, first..last),
            (false, start..first),
        ]
    } else {
        let end = period.until.as_microsecond();
        [(false, start..end), (true, 0..0), (false, 0..0)]
    };
    let mut tally = Tally::default();
    for (are_whole, part) in parts {
        let uncounted = if are_whole {
            count_hours(files, time, projects, severities, part, &mut tally)?
        } else {
            let wanted = Wanted::Severities(severities);
            slices::count(files, time, projects, wanted, part, &mut tally)?
        };
        if let Some(back_to) = uncounted {
            return Ok((tally, Reach::back_to(back_to, period)));
        }
    }
    Ok((tally, Reach::Everything))
}

fn up_to_hour(time: i64) -> i64 {
    (time + HOUR - 1).div_euclid(HOUR) * HOUR
}

/// Counts whole hours, one day after the other. Returns how far back it got if the time is up before it is
/// through.
fn count_hours(
    files: &LogFiles,
    time: &TimeLimit,
    projects: &[i64],
    severities: Severities,
    hours: Range<i64>,
    tally: &mut Tally,
) -> Result<Option<i64>, Error> {
    if hours.is_empty() {
        return Ok(None);
    }
    let Some(main) = time.unless_up(files.open_main(time))? else {
        return Ok(Some(hours.end));
    };
    let mut end = hours.end;
    while end > hours.start {
        let start = ((end - 1).div_euclid(A_DAY) * A_DAY).max(hours.start);
        let mut slice = Tally::default();
        for project in projects {
            if time.is_up() {
                return Ok(Some(end));
            }
            let counted = add_kept(&main, *project, severities, start..end, &mut slice);
            if time.unless_up(counted)?.is_none() {
                return Ok(Some(end));
            }
        }
        tally.add(slice);
        end = start;
    }
    Ok(None)
}

fn add_kept(
    main: &Connection,
    project: i64,
    severities: Severities,
    hours: Range<i64>,
    tally: &mut Tally,
) -> Result<(), Error> {
    let mut query = main.prepare_cached(
        "SELECT kind, name, severity, logs, hour_at FROM log_counts
        WHERE project_id = ?1 AND hour_at >= ?2 AND hour_at < ?3 ORDER BY hour_at",
    )?;
    let hours = (milliseconds(hours.start), milliseconds(hours.end));
    let mut rows = query.query((project, hours.0, hours.1))?;
    let mut named = HashMap::<i64, (i64, OfName)>::new();
    while let Some(row) = rows.next()? {
        let (kind, name, severity, logs): (i64, i64, u8, i64) =
            (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?);
        if !severities.contain(severity) {
            continue;
        }
        if kind == Kind::All as i64 {
            *tally.severities.entry(severity).or_default() += logs;
        } else if name == 0 {
            tally.other_patterns += logs;
        } else {
            // The first is of the earliest hour.
            let since = row.get::<_, i64>(4)? * 1000;
            let first = (kind, OfName { logs: 0, since });
            named.entry(name).or_insert(first).1.logs += logs;
        }
    }
    let mut find = main.prepare_cached("SELECT name FROM log_names WHERE id = ?1")?;
    for (id, (kind, of_name)) in named {
        let names = if kind == Kind::Environment as i64 {
            &mut tally.environments
        } else if kind == Kind::Release as i64 {
            &mut tally.releases
        } else {
            &mut tally.patterns
        };
        add_name(names, find.query_row([id], |row| row.get(0))?, of_name);
    }
    Ok(())
}
