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
    Log, first_id,
    reading::{Period, growth},
    search::Severities,
    tally::{Counts, InFile, Reach, Tally},
};
use crate::storage::{Day, Error, LogFile, LogFiles, TimeLimit};

/// How many Log patterns of a Project are kept for each day: the first that came, which are those with the
/// lowest ids in the day's file. The rest are counted together.
pub const MOST_PATTERNS: i64 = 1000;

/// In microseconds, as all times here that are not in a table.
const SECOND: i64 = 1_000_000;
const HOUR: i64 = 3600 * SECOND;
const A_DAY: i64 = 24 * HOUR;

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
) -> Result<Counts, Error> {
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
    let counting = Counting {
        files,
        time,
        projects,
        severities,
    };
    let mut tally = Tally::default();
    for (are_whole, part) in parts {
        let uncounted = if are_whole {
            counting.hours(part, &mut tally)?
        } else {
            counting.logs(part, &mut tally)?
        };
        if let Some(back_to) = uncounted {
            let back_to = Timestamp::from_microsecond(back_to);
            // It is in the period, or at its end.
            let back_to = back_to.unwrap_or(period.until).min(period.until);
            return Ok(tally.finish(Reach::BackTo(back_to)));
        }
    }
    Ok(tally.finish(Reach::Everything))
}

fn up_to_hour(time: i64) -> i64 {
    (time + HOUR - 1).div_euclid(HOUR) * HOUR
}

struct Counting<'a> {
    files: &'a LogFiles,
    time: &'a TimeLimit,
    projects: &'a [i64],
    severities: Severities,
}

/// Both return how far back they got if the time is up before they are through.
impl Counting<'_> {
    /// Counts whole hours, one day after the other.
    fn hours(&self, hours: Range<i64>, tally: &mut Tally) -> Result<Option<i64>, Error> {
        if hours.is_empty() {
            return Ok(None);
        }
        let Some(main) = self.time.unless_up(self.files.open_main(self.time))? else {
            return Ok(Some(hours.end));
        };
        let mut end = hours.end;
        while end > hours.start {
            let start = ((end - 1).div_euclid(A_DAY) * A_DAY).max(hours.start);
            let mut slice = Tally::default();
            for project in self.projects {
                if self.time.is_up() {
                    return Ok(Some(end));
                }
                let counted = self.kept(&main, *project, start..end, &mut slice);
                if self.time.unless_up(counted)?.is_none() {
                    return Ok(Some(end));
                }
            }
            tally.add(slice);
            end = start;
        }
        Ok(None)
    }

    fn kept(
        &self,
        main: &Connection,
        project: i64,
        hours: Range<i64>,
        tally: &mut Tally,
    ) -> Result<(), Error> {
        let mut query = main.prepare_cached(
            "SELECT kind, name, severity, logs FROM log_counts
            WHERE project_id = ?1 AND hour_at >= ?2 AND hour_at < ?3",
        )?;
        let hours = (milliseconds(hours.start), milliseconds(hours.end));
        let mut rows = query.query((project, hours.0, hours.1))?;
        let mut named = HashMap::<i64, (i64, i64)>::new();
        while let Some(row) = rows.next()? {
            let (kind, name, severity, logs): (i64, i64, u8, i64) =
                (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?);
            if !self.severities.contain(severity) {
                continue;
            }
            if kind == Kind::All as i64 {
                *tally.severities.entry(severity).or_default() += logs;
            } else if name == 0 {
                tally.other_patterns += logs;
            } else {
                named.entry(name).or_insert((kind, 0)).1 += logs;
            }
        }
        let mut find = main.prepare_cached("SELECT name FROM log_names WHERE id = ?1")?;
        for (id, (kind, logs)) in named {
            let names = if kind == Kind::Environment as i64 {
                &mut tally.environments
            } else if kind == Kind::Release as i64 {
                &mut tally.releases
            } else {
                &mut tally.patterns
            };
            let name = find.query_row([id], |row| row.get(0))?;
            *names.entry(name).or_default() += logs;
        }
        Ok(())
    }

    /// Counts a part of an hour, or of two, by reading each Log.
    fn logs(&self, part: Range<i64>, tally: &mut Tally) -> Result<Option<i64>, Error> {
        let mut end = part.end;
        let mut length = 60 * SECOND;
        while end > part.start {
            let left = self.time.left();
            let midnight = (end - 1).div_euclid(A_DAY) * A_DAY;
            let start = (end - length).max(midnight).max(part.start);
            let mut slice = Tally::default();
            for project in self.projects {
                if self.time.is_up() {
                    return Ok(Some(end));
                }
                let counted = self.read(*project, start..end, &mut slice);
                if self.time.unless_up(counted)?.is_none() {
                    return Ok(Some(end));
                }
            }
            tally.add(slice);
            let next = (end - start) as f64 * growth(left, self.time.left());
            length = (next as i64).clamp(SECOND / 1000, HOUR);
            end = start;
        }
        Ok(None)
    }

    /// Reads the Logs of a part of one day.
    fn read(&self, project_id: i64, part: Range<i64>, tally: &mut Tally) -> Result<(), Error> {
        let day = Day::of(at(part.start)?);
        let file = LogFile { project_id, day };
        let Some((file, _)) = self.files.open(file, self.time)? else {
            return Ok(());
        };
        let columns = InFile::COLUMNS;
        let mut query = file.prepare(&format!(
            "SELECT {columns} FROM logs WHERE id >= ?1 AND id < ?2"
        ))?;
        let ids = (first_id(day, at(part.start)?), first_id(day, at(part.end)?));
        let mut rows = query.query(ids)?;
        let mut in_file = InFile::default();
        while let Some(log) = rows.next()? {
            if self.severities.contain(log.get(0)?) {
                in_file.add(log)?;
            }
        }
        Ok(in_file.finish(&file, MOST_PATTERNS, tally)?)
    }
}

fn at(microseconds: i64) -> Result<Timestamp, Error> {
    let time = Timestamp::from_microsecond(microseconds);
    time.map_err(|_| rusqlite::Error::IntegralValueOutOfRange(0, microseconds).into())
}
