//! Counts Logs by reading each, from the newest back, one slice of time after the other. A slice counts only
//! if all of it was read, so the counts are exact for the time that they cover (ADR 0021).

use std::ops::Range;

use jiff::Timestamp;

use super::{
    candidates::Searched,
    first_id,
    hourly::MOST_PATTERNS,
    reading::growth,
    search::{Condition, Severities},
    tally::{A_DAY, InFile, MOST_NAMES, SECOND, Tally},
};
use crate::storage::{Day, Error, LogFile, LogFiles, TimeLimit};

/// Which Logs to count.
#[derive(Clone, Copy)]
pub enum Wanted<'a> {
    /// Of a day, the Log patterns that the hourly counts keep have a name here too, and the others have none.
    Severities(Severities),
    Condition(Option<&'a Condition>),
}

/// Adds the Logs of `projects` in `part`, in microseconds since 1970, to `tally`. Returns how far back it got
/// if the time is up before it is through.
pub fn count(
    files: &LogFiles,
    time: &TimeLimit,
    projects: &[i64],
    wanted: Wanted<'_>,
    part: Range<i64>,
    tally: &mut Tally,
) -> Result<Option<i64>, Error> {
    let mut end = part.end;
    let mut length = 60 * SECOND;
    while end > part.start {
        let left = time.left();
        let midnight = (end - 1).div_euclid(A_DAY) * A_DAY;
        let start = (end - length).max(midnight).max(part.start);
        let mut slice = Tally::default();
        for project in projects {
            if time.is_up() {
                return Ok(Some(end));
            }
            let counted = count_in_file(files, time, *project, wanted, start..end, &mut slice);
            if time.unless_up(counted)? != Some(true) {
                return Ok(Some(end));
            }
        }
        tally.add(slice);
        let next = (end - start) as f64 * growth(left, time.left());
        length = (next as i64).clamp(SECOND / 1000, A_DAY);
        end = start;
    }
    Ok(None)
}

/// Counts a part of one day. Returns whether there was time for all of it.
fn count_in_file(
    files: &LogFiles,
    time: &TimeLimit,
    project_id: i64,
    wanted: Wanted<'_>,
    part: Range<i64>,
    tally: &mut Tally,
) -> Result<bool, Error> {
    let day = Day::of(at(part.start)?);
    let file = LogFile { project_id, day };
    let (first, end) = (first_id(day, at(part.start)?), first_id(day, at(part.end)?));
    let mut in_file = InFile::default();
    match wanted {
        Wanted::Severities(severities) => {
            let Some((file, _)) = files.open(file, time)? else {
                return Ok(true);
            };
            let columns = InFile::COLUMNS;
            let mut query = file.prepare(&format!(
                "SELECT {columns}, id FROM logs WHERE id >= ?1 AND id < ?2"
            ))?;
            let mut rows = query.query((first, end))?;
            while let Some(log) = rows.next()? {
                if severities.contain(log.get(0)?) {
                    in_file.add(log.get(4)?, log)?;
                }
            }
            in_file.finish(&file, day, MOST_PATTERNS, tally)?;
        }
        Wanted::Condition(condition) => {
            let ids = (first, end - 1);
            let Some(mut searched) = Searched::open(files, file, time, condition, ids)? else {
                return Ok(true);
            };
            if !searched.count(ids, time, &mut in_file)? {
                return Ok(false);
            }
            in_file.finish(searched.connection(), day, MOST_NAMES as i64, tally)?;
        }
    }
    Ok(true)
}

fn at(microseconds: i64) -> Result<Timestamp, Error> {
    let time = Timestamp::from_microsecond(microseconds);
    time.map_err(|_| rusqlite::Error::IntegralValueOutOfRange(0, microseconds).into())
}
