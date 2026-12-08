//! Logs. Each Project has a file for each UTC day, where they are compressed and in the order of time
//! (ADR 0020).

mod dictionary;
mod sent;
mod storing;

use std::{cmp::Reverse, collections::BTreeMap, fmt, str::FromStr};

use jiff::{SignedDuration, Timestamp};
use rusqlite::{Row, Transaction};
use serde_json::Value;

use self::dictionary::Reader;
pub use self::{
    sent::check,
    storing::{Dictionaries, NewLogs},
};
use crate::{
    Clock,
    projects::Project,
    storage::{self, Day, LogFile, Storage},
};

/// How many Logs one page of a list shows.
pub const LISTED: usize = 100;

/// How much of a message a list shows, in characters.
const LONGEST_LISTED: usize = 500;

/// How many Logs can have the same microsecond before they get the next one.
const IDS_A_MICROSECOND: i64 = 1 << 16;

/// How bad it is, as OpenTelemetry numbers it from 1 to 24. 0 is for one that nobody knows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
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
    fn happened_at(self) -> Result<Timestamp, storage::Error> {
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

/// Reads what processing has stored. Cloning it is cheap.
#[derive(Clone)]
pub struct Logs {
    storage: Storage,
    clock: Clock,
}

impl Logs {
    pub fn new(storage: Storage, clock: Clock) -> Self {
        Self { storage, clock }
    }

    /// The latest Logs of `projects` that were written in the last `range` and come before `before`, the
    /// latest first: [`LISTED`] of them, and one more if there are more.
    pub async fn latest(
        &self,
        projects: &[Project],
        range: SignedDuration,
        before: Option<Position>,
    ) -> Result<Vec<Listed>, storage::Error> {
        let until = self.clock.now();
        let since = until - range;
        let projects: Vec<_> = projects.iter().map(|project| project.id).collect();
        let find = move |files: &storage::LogFiles| {
            let mut logs = Vec::new();
            let (first, mut day) = (Day::of(since), Day::of(until));
            while day >= first && logs.len() <= LISTED {
                let since = first_id(day, since);
                logs.extend(latest_of_day(files, &projects, day, since, before)?);
                day = day.before(1);
            }
            logs.truncate(LISTED + 1);
            Ok(logs)
        };
        self.storage.read_logs(find).await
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
        let find = move |files: &storage::LogFiles| {
            let file = LogFile { project_id, day };
            let found = files.read(file, |logs, dictionary| one(logs, dictionary, position))?;
            Ok(found.flatten())
        };
        self.storage.read_logs(find).await
    }
}

/// The lowest id that a Log written at `time` or later can have on `day`.
fn first_id(day: Day, time: Timestamp) -> i64 {
    (time.as_microsecond() - day.start()).max(0) * IDS_A_MICROSECOND
}

/// The latest Logs of one day, at most one more than [`LISTED`], from the id `since` on.
fn latest_of_day(
    files: &storage::LogFiles,
    projects: &[i64],
    day: Day,
    mut since: i64,
    before: Option<Position>,
) -> Result<Vec<Listed>, storage::Error> {
    let mut latest = Vec::new();
    for &project_id in projects {
        let first_after = match before {
            Some(before) if before.day < day => continue,
            Some(before) if before.day == day => {
                // Of those with the same id, the one of a later Project comes first.
                before
                    .id
                    .saturating_add(i64::from(project_id < before.project_id))
            }
            _ => i64::MAX,
        };
        let file = LogFile { project_id, day };
        let found = files.read(file, |logs, dictionary| {
            let mut reader = Reader::new(dictionary)?;
            let mut query = logs.prepare(
                "SELECT id, severity, message FROM logs WHERE id >= ?1 AND id < ?2
                ORDER BY id DESC LIMIT ?3",
            )?;
            let mut rows = query.query((since, first_after, LISTED as i64 + 1))?;
            let mut found = Vec::new();
            while let Some(row) = rows.next()? {
                let position = Position {
                    day,
                    id: row.get(0)?,
                    project_id,
                };
                let message = reader.text(row.get_ref(2)?)?;
                found.push(Listed {
                    position,
                    happened_at: position.happened_at()?,
                    severity: Severity(row.get(1)?),
                    message: message.chars().take(LONGEST_LISTED).collect(),
                });
            }
            Ok(found)
        })?;
        latest.extend(found.unwrap_or_default());
        latest.sort_by_key(|log: &Listed| Reverse(log.position));
        latest.truncate(LISTED + 1);
        // Those of the next Projects have to be at least as late.
        if let Some(last) = latest.get(LISTED) {
            since = last.position.id;
        }
    }
    Ok(latest)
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
        let attributes = reader.text(row.get_ref(2)?)?;
        Ok::<_, storage::Error>(Log {
            happened_at: position.happened_at()?,
            severity: Severity(row.get(0)?),
            message: reader.text(row.get_ref(1)?)?,
            environment: row.get(3)?,
            release: row.get(4)?,
            template: row.get(5)?,
            trace_id: row.get(6)?,
            span_id: row.get(7)?,
            attributes: serde_json::from_str(&attributes)
                .map_err(|error| storage::Error::Compression(error.into()))?,
        })
    };
    let mut rows = query.query([position.id])?;
    rows.next()?.map(read).transpose()
}

#[cfg(test)]
mod tests;
