//! Searches the files of several Projects and days, from the newest Log back, for a limited time.

use std::{cmp::Reverse, mem};

use jiff::{SignedDuration, Timestamp};

use super::{
    IDS_A_MICROSECOND, Position,
    candidates::{Scanned, Searched},
    first_id,
    search::Condition,
    tally::by_file,
};
use crate::storage::{Day, Error, LogFile, LogFiles, TimeLimit};

/// How long one search may read (ADR 0021).
pub const TIME: SignedDuration = SignedDuration::from_secs(1);

/// How many files a search keeps open at a time. Each takes up to 1 MB of memory.
const OPEN_FILES: usize = 8;

/// The ids of a second.
const SECOND: i64 = 1_000_000 * IDS_A_MICROSECOND;

const A_DAY: i64 = 24 * 60 * 60 * SECOND;

/// The time that a search covers.
#[derive(Clone, Copy, Debug)]
pub struct Period {
    pub since: Timestamp,
    /// Logs of this very time are left out.
    pub until: Timestamp,
}

/// What to search for, and where.
#[derive(Clone, Copy)]
pub struct Scope<'a> {
    pub projects: &'a [i64],
    /// `None` finds every Log.
    pub condition: Option<&'a Condition>,
    pub period: Period,
}

/// What a search has left. It goes on with the Logs before the position.
#[derive(Clone, Copy, Debug)]
pub enum Rest {
    Nothing,
    /// There are more Logs than were asked for.
    More(Position),
    /// The time was up. Everything after the position was searched.
    NotSearched(Position),
}

/// Finds the newest Logs, at most `most`, and calls `found` with some after the other, the newest first.
///
/// It searches a slice of time in every Project, and then the one before it. So whenever the time is up, it is
/// known how far back all of them were searched.
///
/// The slices are also why one step never takes long: SQLite cannot be stopped while it looks for words,
/// only between two Logs that have them.
pub fn search(
    files: &LogFiles,
    time: &TimeLimit,
    Scope {
        projects,
        condition,
        period,
    }: Scope<'_>,
    before: Option<Position>,
    most: usize,
    mut found: impl FnMut(&[Position]) -> Result<(), Error>,
) -> Result<Rest, Error> {
    let mut wanted = most;
    let mut last = None;
    let mut slice = SECOND;
    let first = Day::of(period.since);
    let mut day = Day::of(period.until);
    if let Some(before) = before {
        day = day.min(before.day);
    }
    while day >= first {
        let lowest = first_id(day, period.since);
        let mut end = first_id(day, period.until).min(A_DAY);
        let before = before.filter(|before| before.day == day);
        if let Some(before) = before {
            // The last Log may have the same id as one of another Project.
            end = end.min(before.id.saturating_add(1));
        }
        let mut of_day = OfDay {
            files,
            time,
            condition,
            before,
            lowest,
            end,
            projects: projects
                .iter()
                .map(|project_id| {
                    let project_id = *project_id;
                    (LogFile { project_id, day }, File::NotOpen)
                })
                .collect(),
        };
        while end > lowest {
            let left = time.left();
            let start = end.saturating_sub(slice).max(lowest);
            // With one more, it is known whether there are more.
            let scanned = of_day.scan(start, end, wanted + 1)?;
            let of_slice = &scanned.found[..scanned.found.len().min(wanted)];
            found(of_slice)?;
            last = of_slice.last().copied().or(last);
            if let Some(last) = last
                && scanned.found.len() > wanted
            {
                return Ok(Rest::More(last));
            }
            wanted -= of_slice.len();
            if scanned.is_time_up {
                let back_to = Position {
                    day,
                    id: scanned.back_to,
                    // Before that of any Project.
                    project_id: 0,
                };
                // If it got nowhere, it starts from the same Log again, and not from the one after it.
                let back_to = before.map_or(back_to, |before| back_to.min(before));
                return Ok(Rest::NotSearched(back_to));
            }
            if of_day.is_empty() {
                break;
            }
            // It can be shorter than planned, at the start of the day.
            let next = (end - start) as f64 * growth(left, time.left());
            slice = (next as i64).clamp(SECOND / 1000, A_DAY);
            end = start;
        }
        day = day.before(1);
    }
    Ok(Rest::Nothing)
}

/// Finds the newest Logs among those at `positions`, at most `most`. Returns them, the newest first, and whether
/// there was time to check all that could be among them.
pub fn search_among(
    files: &LogFiles,
    time: &TimeLimit,
    Scope {
        projects,
        condition,
        period,
    }: Scope<'_>,
    mut positions: Vec<Position>,
    most: usize,
) -> Result<(Vec<Position>, bool), Error> {
    let is_in_period = |position: &Position| {
        let time = position.happened_at();
        time.is_ok_and(|time| (period.since..period.until).contains(&time))
    };
    positions.retain(|it| projects.contains(&it.project_id) && is_in_period(it));
    positions.sort_unstable_by_key(|position| Reverse(*position));
    let mut found = Vec::new();
    for (file, ids) in by_file(&positions) {
        let seconds: Vec<_> = ids
            .chunk_by(|one, next| one / SECOND == next / SECOND)
            .map(|ids| (ids[ids.len() - 1], ids[0]))
            .collect();
        let opened = Searched::among(files, file, time, condition, ids);
        let Some(opened) = time.unless_up(opened)? else {
            return Ok((newest(found, most), false));
        };
        let Some(mut searched) = opened else {
            continue;
        };
        let mut wanted = most;
        // One late Log can be hours before the others, and the slices of a search are short for a reason.
        for second in seconds {
            let scanned = searched.scan(second, wanted, time)?;
            wanted -= scanned.found.len();
            found.extend(scanned.found);
            if scanned.is_time_up {
                return Ok((newest(found, most), false));
            }
            if wanted == 0 {
                break;
            }
        }
    }
    Ok((newest(found, most), true))
}

fn newest(mut found: Vec<Position>, most: usize) -> Vec<Position> {
    found.sort_unstable_by_key(|log| Reverse(*log));
    found.truncate(most);
    found
}

/// How many times as long as the last slice the next one can be to take half of the time that is left, if the
/// last one tells. What is done of a slice when the time is up may have to be done again.
pub fn growth(left_before: SignedDuration, left: SignedDuration) -> f64 {
    let spent = (left_before - left).as_secs_f64().max(1e-6);
    (left.as_secs_f64() / 2.0 / spent).clamp(0.125, 8.0)
}

/// The files of one day.
struct OfDay<'a> {
    files: &'a LogFiles,
    time: &'a TimeLimit,
    condition: Option<&'a Condition>,
    /// If the search goes on from there.
    before: Option<Position>,
    lowest: i64,
    /// Above all ids that are searched.
    end: i64,
    projects: Vec<(LogFile, File)>,
}

enum File {
    NotOpen,
    Missing,
    Open(Box<Searched>),
}

impl OfDay<'_> {
    /// Whether no Project has Logs on this day. This is known once a slice was searched.
    fn is_empty(&self) -> bool {
        let mut files = self.projects.iter();
        files.all(|(_, file)| matches!(file, File::Missing))
    }

    /// The newest Logs of all Projects, at most `most`, with ids from `start` up to `end`.
    fn scan(&mut self, start: i64, end: i64, most: usize) -> Result<Scanned, Error> {
        let mut all = Scanned {
            found: Vec::new(),
            back_to: start,
            is_time_up: false,
        };
        for number in 0..self.projects.len() {
            // Once there are enough, those of the next Projects have to be at least as new.
            let full = all.found.get(most - 1);
            let lowest = full.map_or(start, |last: &Position| last.id);
            let scanned = self.scan_project(number, (lowest, end - 1), most)?;
            all.back_to = all.back_to.max(scanned.back_to);
            all.found.extend(scanned.found);
            all.found.sort_by_key(|log| Reverse(*log));
            all.found.truncate(most);
            if scanned.is_time_up {
                all.is_time_up = true;
                if number + 1 < self.projects.len() {
                    all.back_to = end;
                }
                // The others come again when the search goes on.
                all.found.retain(|log| log.id >= all.back_to);
                break;
            }
        }
        Ok(all)
    }

    fn scan_project(
        &mut self,
        number: usize,
        (lowest, mut highest): (i64, i64),
        most: usize,
    ) -> Result<Scanned, Error> {
        let (file, state) = &mut self.projects[number];
        let file = *file;
        let nothing = |is_time_up| Scanned {
            found: Vec::new(),
            back_to: if is_time_up { highest + 1 } else { lowest },
            is_time_up,
        };
        if self.time.is_up() {
            return Ok(nothing(true));
        }
        let mut searched = match mem::replace(state, File::NotOpen) {
            File::Open(searched) => searched,
            File::Missing => {
                *state = File::Missing;
                return Ok(nothing(false));
            }
            File::NotOpen => {
                let ids = (self.lowest, self.end - 1);
                let opened = Searched::open(self.files, file, self.time, self.condition, ids);
                match self.time.unless_up(opened)? {
                    Some(Some(searched)) => Box::new(searched),
                    Some(None) => {
                        *state = File::Missing;
                        return Ok(nothing(false));
                    }
                    None => return Ok(nothing(true)),
                }
            }
        };
        if let Some(before) = self.before {
            // Of those with the same id, the one of a later Project comes first.
            let is_passed = file.project_id >= before.project_id;
            highest = highest.min(before.id.saturating_sub(i64::from(is_passed)));
        }
        let scanned = searched.scan((lowest, highest), most, self.time)?;
        if number < OPEN_FILES {
            *state = File::Open(searched);
        }
        Ok(scanned)
    }
}
