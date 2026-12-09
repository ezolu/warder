//! Logs. Each Project has a file for each UTC day, where they are compressed and in the order of time
//! (ADR 0020).

mod around;
mod candidates;
mod dictionary;
pub mod hourly;
mod live;
mod patterns;
mod reading;
mod saved;
mod search;
mod sent;
mod slices;
mod storing;
mod tally;

use std::{cmp::Reverse, collections::BTreeMap, fmt, str::FromStr};

use jiff::{SignedDuration, Timestamp};
use rusqlite::{Connection, Row, Transaction, types::ValueRef};
use serde_json::Value;

pub use self::{
    around::{Around, period_around},
    live::{Live, New, Watch},
    patterns::{Pattern, Patterns},
    reading::{Period, Rest},
    saved::{Kept, SavedSearch},
    search::{
        Search, Terms, add, attribute_term, environment_term, pattern_term, release_term,
        severity_term, trace_term,
    },
    sent::check,
    storing::{Dictionaries, NewLogs},
    tally::{AttributeCounts, Counts, Most, Reach},
};
use self::{
    dictionary::Reader,
    reading::Scope,
    tally::{COUNTED, Matches, by_file},
};
use crate::{
    Clock,
    people::Organisation,
    projects::Project,
    storage::{self, Day, LogFile, LogFiles, LogTurn, Storage, TimeLimit},
};

/// How many Logs one page of a list shows.
pub const LISTED: usize = 100;

/// How much of a message a list shows, in characters.
const LONGEST_LISTED: usize = 500;

/// How long someone waits for their turn to count Log patterns. Each count before theirs takes up to a second.
const LONGEST_WAIT: SignedDuration = SignedDuration::from_secs(10);

/// How many Logs can have the same microsecond before they get the next one.
const IDS_A_MICROSECOND: i64 = 1 << 16;

/// How bad it is, as OpenTelemetry numbers it from 1 to 24. 0 is for one that nobody knows.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Severity(u8);

impl Severity {
    fn numbered(number: &Value) -> Option<Self> {
        let number = u8::try_from(number.as_u64()?).ok()?;
        (1..=24).contains(&number).then_some(Self(number))
    }

    fn named(level: &str) -> Self {
        Self(match level.to_ascii_lowercase().as_str() {
            "trace" => 1,
            "debug" => 5,
            "info" => 9,
            "warn" | "warning" => 13,
            "error" => 17,
            "fatal" | "critical" => 21,
            _ => 0,
        })
    }

    /// The lowest one with the same name.
    fn family(self) -> Self {
        Self(match self.0 {
            0 => 0,
            number => (number - 1) / 4 * 4 + 1,
        })
    }

    pub fn name(self) -> &'static str {
        match self.0 {
            0 => "unknown",
            1..=4 => "trace",
            5..=8 => "debug",
            9..=12 => "info",
            13..=16 => "warn",
            17..=20 => "error",
            _ => "fatal",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Log {
    pub happened_at: Timestamp,
    pub severity: Severity,
    pub message: String,
    pub environment: Option<String>,
    pub release: Option<String>,
    /// What the message was made from, if the SDK says.
    pub template: Option<String>,
    pub trace_id: Option<[u8; 16]>,
    pub span_id: Option<[u8; 8]>,
    /// By key. Each value has its type in JSON.
    pub attributes: BTreeMap<String, Value>,
}

/// Which Log it is, and its place in a list. A later Log is greater, whatever its Project.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Position {
    pub day: Day,
    /// Of its row.
    pub id: i64,
    pub project_id: i64,
}

impl Position {
    pub fn happened_at(self) -> Result<Timestamp, storage::Error> {
        let time = Timestamp::from_microsecond(self.day.start() + self.id / IDS_A_MICROSECOND);
        // The days that there are files for are all valid.
        time.map_err(|_| rusqlite::Error::IntegralValueOutOfRange(0, self.id).into())
    }
}

/// As it is written in an address.
impl fmt::Display for Position {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            day,
            id,
            project_id,
        } = self;
        write!(formatter, "{day}.{id}.{project_id}")
    }
}

impl FromStr for Position {
    type Err = InvalidPosition;

    fn from_str(text: &str) -> Result<Self, InvalidPosition> {
        let mut parts = text.splitn(3, '.');
        let mut next = || parts.next().ok_or(InvalidPosition);
        Ok(Self {
            day: next()?.parse().map_err(|_| InvalidPosition)?,
            id: next()?.parse().map_err(|_| InvalidPosition)?,
            project_id: next()?.parse().map_err(|_| InvalidPosition)?,
        })
    }
}

#[derive(Debug)]
pub struct InvalidPosition;

/// What a list shows of a Log.
#[derive(Clone, Debug)]
pub struct Listed {
    pub position: Position,
    pub happened_at: Timestamp,
    pub severity: Severity,
    /// The start of it.
    pub message: String,
}

/// What a page of a search shows.
#[derive(Debug)]
pub struct Found {
    /// The newest first, at most [`LISTED`].
    pub logs: Vec<Listed>,
    pub rest: Rest,
    /// Of everything that the search finds, whichever page it is.
    pub counts: Counts,
    pub attributes: AttributeCounts,
}

/// Some Logs for someone who watches.
#[derive(Debug)]
pub struct Arrived {
    /// The newest first, at most [`LISTED`].
    pub logs: Vec<Listed>,
    pub left_out: LeftOut,
}

/// Whether Logs arrived that the search finds, and that are not shown.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LeftOut {
    None,
    /// There was no time to check all of them.
    Perhaps,
    Some,
}

/// Reads what processing has stored. Cloning it is cheap.
#[derive(Clone)]
pub struct Logs {
    storage: Storage,
    live: Live,
    clock: Clock,
}

impl Logs {
    /// `live` is the one that processing has too.
    pub fn new(storage: Storage, live: Live, clock: Clock) -> Self {
        Self {
            storage,
            live,
            clock,
        }
    }

    /// The time up to which there can be Logs.
    pub fn now(&self) -> Timestamp {
        self.clock.now()
    }

    /// The latest Logs of `projects` in `period` that `search` finds, from those before `before` on, and how
    /// many have which values. It reads for one second at most, and stops when the caller goes away.
    ///
    /// The newest matches are counted as they are found. If the search is only for severities, the main
    /// database knows more than that, except about Attributes. That is read at the same time, so that neither
    /// has to wait if the other takes long.
    ///
    /// `now` is the time from which `period` was made, and not a moment later: that tells whether it goes on
    /// until now.
    pub async fn search(
        &self,
        projects: &[Project],
        search: Search,
        period: Period,
        before: Option<Position>,
        now: Timestamp,
    ) -> Result<Found, storage::Error> {
        let projects: Vec<_> = projects.iter().map(|project| project.id).collect();
        let severities = search.severities();
        let of_hours = projects.clone();
        let find = move |files: &LogFiles, time: &TimeLimit| {
            let scope = Scope {
                projects: &projects,
                condition: search.condition.as_ref(),
                period,
            };
            find(files, time, scope, before)
        };
        let finding = self.read(find);
        let Some(severities) = severities else {
            return finding.await;
        };
        let count = move |files: &LogFiles, time: &TimeLimit| {
            let (tally, reach) = hourly::count(files, time, &of_hours, severities, period, now)?;
            Ok(tally.finish(reach))
        };
        let (found, counts) = tokio::try_join!(finding, self.read(count))?;
        Ok(Found { counts, ..found })
    }

    /// The same Logs as on the first page of [`Logs::search`], without counting anything.
    pub async fn newest(
        &self,
        projects: &[Project],
        search: Search,
        period: Period,
    ) -> Result<(Vec<Listed>, Rest), storage::Error> {
        let projects: Vec<_> = projects.iter().map(|project| project.id).collect();
        let find = move |files: &LogFiles, time: &TimeLimit| {
            let scope = Scope {
                projects: &projects,
                condition: search.condition.as_ref(),
                period,
            };
            let mut page = Vec::new();
            let rest = reading::search(files, time, scope, None, LISTED, |found| {
                page.extend_from_slice(found);
                Ok(())
            })?;
            Ok((listed(files, &page)?, rest))
        };
        self.read(find).await
    }

    /// The Logs of the trace with the id `trace` that are closest to `moment`, in any of `projects`. The first of
    /// them is the first to be read. It reads for one second at most, and stops when the caller goes away.
    pub async fn around(
        &self,
        projects: Vec<i64>,
        trace: [u8; 16],
        moment: Timestamp,
    ) -> Result<Around, storage::Error> {
        let find = move |files: &LogFiles, time: &TimeLimit| {
            Ok(around::find(files, time, &projects, trace, moment))
        };
        self.read(find).await
    }

    /// Starts to watch what is stored for one Project, or for all of the Organisation. Returns `None` if too
    /// many do that already.
    pub fn watch(&self, organisation: &Organisation, project: Option<&Project>) -> Option<Watch> {
        let project = project.map(|project| project.id);
        self.live.watch(organisation.id, project)
    }

    /// Those of the Logs at `positions` that a search in `period` finds. It reads for one second at most, and
    /// stops when the caller goes away. `has_dropped` says whether some are missing already.
    pub async fn arrived(
        &self,
        projects: &[Project],
        search: Search,
        period: Period,
        positions: Vec<Position>,
        has_dropped: bool,
    ) -> Result<Arrived, storage::Error> {
        let projects: Vec<_> = projects.iter().map(|project| project.id).collect();
        let find = move |files: &LogFiles, time: &TimeLimit| {
            let scope = Scope {
                projects: &projects,
                condition: search.condition.as_ref(),
                period,
            };
            // With one more, it is known whether there are more.
            let found = reading::search_among(files, time, scope, positions, LISTED + 1)?;
            let (mut found, is_complete) = found;
            let left_out = match (found.len() > LISTED, is_complete && !has_dropped) {
                (true, _) => LeftOut::Some,
                (false, false) => LeftOut::Perhaps,
                (false, true) => LeftOut::None,
            };
            found.truncate(LISTED);
            let logs = listed(files, &found)?;
            Ok(Arrived { logs, left_out })
        };
        self.read(find).await
    }

    /// Runs `work` for one second at most, once it is its turn.
    async fn read<T: Send + 'static>(
        &self,
        work: impl FnOnce(&LogFiles, &TimeLimit) -> Result<T, storage::Error> + Send + 'static,
    ) -> Result<T, storage::Error> {
        let turn = self.storage.log_turn().await?;
        let reading = self
            .storage
            .read_logs_for(turn, reading::TIME, &self.clock, work);
        reading.await
    }

    /// Waits for the turn to count Log patterns, as one count runs at a time. Returns `None` if others took
    /// too long. A caller who goes away no longer waits.
    pub async fn turn_to_count(&self) -> Result<Option<TurnToCount>, storage::Error> {
        let give_up_at = self.clock.now() + LONGEST_WAIT;
        tokio::select! {
            biased;
            turn = self.storage.pattern_count_turn() => Ok(Some(TurnToCount(turn?))),
            () = self.clock.sleep_until(give_up_at) => Ok(None),
        }
    }

    /// Counts the Log patterns of all Logs of `projects` in `period` that `search` finds. It reads for one
    /// second at most, and stops when the caller goes away.
    ///
    /// `now` is the same as for [`Logs::search`], so make both once it is the caller's turn.
    pub async fn count_patterns(
        &self,
        turn: TurnToCount,
        projects: &[Project],
        search: Search,
        period: Period,
        now: Timestamp,
    ) -> Result<Patterns, storage::Error> {
        let projects: Vec<_> = projects.iter().map(|project| project.id).collect();
        let count = move |files: &LogFiles, time: &TimeLimit| {
            patterns::count(files, time, &projects, &search, period, now)
        };
        let counting = self
            .storage
            .read_logs_for(turn.0, reading::TIME, &self.clock, count);
        counting.await
    }

    /// The Log of `project` on `day` whose row has the id `id`.
    pub async fn find(
        &self,
        project: &Project,
        day: Day,
        id: i64,
    ) -> Result<Option<Log>, storage::Error> {
        let project_id = project.id;
        let position = Position {
            day,
            id,
            project_id,
        };
        let find = move |files: &LogFiles| {
            let file = LogFile { project_id, day };
            let found = files.read(file, |logs, dictionary| one(logs, dictionary, position))?;
            Ok(found.flatten())
        };
        self.storage.read_logs(find).await
    }
}

/// Lets its holder count Log patterns. Dropping it lets the next one in.
pub struct TurnToCount(LogTurn);

/// Finds one page of Logs, and counts the newest [`COUNTED`] that there are.
fn find(
    files: &LogFiles,
    time: &TimeLimit,
    scope: Scope<'_>,
    before: Option<Position>,
) -> Result<Found, storage::Error> {
    let mut page = Vec::new();
    let mut matches = Matches::default();
    let of_page = match before {
        None => None,
        // The page comes first, and what is counted starts again from the newest if there is time left.
        Some(_) => {
            let add = |found: &[Position]| {
                page.extend_from_slice(found);
                Ok(())
            };
            Some(reading::search(files, time, scope, before, LISTED, add)?)
        }
    };
    let counted = reading::search(files, time, scope, None, COUNTED, |found| {
        if of_page.is_none() {
            let missing = (LISTED + 1).saturating_sub(page.len());
            page.extend(found.iter().take(missing));
        }
        matches.add(files, found)
    })?;
    let rest = match of_page {
        Some(rest) => rest,
        None if page.len() > LISTED => {
            page.truncate(LISTED);
            Rest::More(page[LISTED - 1])
        }
        None => counted,
    };
    let reach = match counted {
        Rest::Nothing => Reach::Everything,
        Rest::More(_) => Reach::Newest,
        Rest::NotSearched(position) => Reach::BackTo(position.happened_at()?),
    };
    let (counts, attributes) = matches.finish(reach);
    Ok(Found {
        logs: listed(files, &page)?,
        rest,
        counts,
        attributes,
    })
}

/// What a list shows of the Logs at `positions`, the newest first.
fn listed(files: &LogFiles, positions: &[Position]) -> Result<Vec<Listed>, storage::Error> {
    let mut listed = Vec::with_capacity(positions.len());
    for (file, ids) in by_file(positions) {
        files.read(file, |logs, dictionary| {
            let mut reader = Reader::new(dictionary)?;
            listed.extend(read_listed(logs, &mut reader, file, &ids)?);
            Ok(())
        })?;
    }
    listed.sort_by_key(|log| Reverse(log.position));
    Ok(listed)
}

/// The same for those with the ids `ids` in `file`, which `logs` is a connection to. They keep their order.
fn read_listed(
    logs: &Connection,
    reader: &mut Reader,
    file: LogFile,
    ids: &[i64],
) -> Result<Vec<Listed>, storage::Error> {
    let LogFile { project_id, day } = file;
    let mut listed = Vec::with_capacity(ids.len());
    let mut query = logs.prepare("SELECT severity, message FROM logs WHERE id = ?1")?;
    for &id in ids {
        let mut rows = query.query([id])?;
        let Some(row) = rows.next()? else {
            continue;
        };
        let position = Position {
            day,
            id,
            project_id,
        };
        let message = reader.text(row.get_ref(1)?)?;
        listed.push(Listed {
            position,
            happened_at: position.happened_at()?,
            severity: Severity(row.get(0)?),
            message: message.chars().take(LONGEST_LISTED).collect(),
        });
    }
    Ok(listed)
}

/// The lowest id that a Log written at `time` or later can have on `day`.
fn first_id(day: Day, time: Timestamp) -> i64 {
    (time.as_microsecond() - day.start()).max(0) * IDS_A_MICROSECOND
}

fn one(
    logs: &Transaction<'_>,
    dictionary: &[u8],
    position: Position,
) -> Result<Option<Log>, storage::Error> {
    let mut query = logs.prepare(
        "SELECT severity, message, attributes, environments.name, releases.name, template.template,
            trace_id, span_id
        FROM logs
        LEFT JOIN names AS environments ON environments.id = logs.environment
        LEFT JOIN names AS releases ON releases.id = logs.release
        LEFT JOIN templates AS template ON template.id = logs.template
        WHERE logs.id = ?1",
    )?;
    let read = |row: &Row<'_>| {
        let mut reader = Reader::new(dictionary)?;
        Ok::<_, storage::Error>(Log {
            happened_at: position.happened_at()?,
            severity: Severity(row.get(0)?),
            message: reader.text(row.get_ref(1)?)?,
            environment: row.get(3)?,
            release: row.get(4)?,
            template: row.get(5)?,
            trace_id: row.get(6)?,
            span_id: row.get(7)?,
            attributes: attributes(&mut reader, row.get_ref(2)?)?,
        })
    };
    let mut rows = query.query([position.id])?;
    rows.next()?.map(read).transpose()
}

/// The Attributes in a column.
fn attributes(
    reader: &mut Reader,
    stored: ValueRef<'_>,
) -> Result<BTreeMap<String, Value>, storage::Error> {
    let attributes = serde_json::from_str(&reader.text(stored)?);
    attributes.map_err(|error| storage::Error::Compression(error.into()))
}

#[cfg(test)]
mod tests;
