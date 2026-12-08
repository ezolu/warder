//! Adds up how many Logs have each value, and picks what is worth showing of that.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    hash::Hash,
};

use jiff::Timestamp;
use rusqlite::{Connection, Row};
use serde_json::Value;

use super::{
    IDS_A_MICROSECOND, Position, Severity, attributes, dictionary::Reader, reading::Period,
    storing::is_indexed,
};
use crate::storage::{Day, Error, LogFile, LogFiles};

/// In microseconds, as all times that are counted with.
pub const SECOND: i64 = 1_000_000;
pub const HOUR: i64 = 3600 * SECOND;
pub const A_DAY: i64 = 24 * HOUR;

/// How many of the newest matches are counted if every one has to be read (ADR 0021).
pub const COUNTED: usize = 10_000;

/// How many different Log patterns have a count of their own, which limits the memory for one count. Those
/// that are found after them are counted together.
pub const MOST_NAMES: usize = 10_000;

/// How many values of each kind are shown.
const SHOWN: usize = 10;

/// The same for each Attribute, and how many Attributes there are.
const SHOWN_OF_ATTRIBUTE: usize = 5;
const SHOWN_ATTRIBUTES: usize = 10;

/// These limit the memory for one count of Attributes: how many of them are counted, how many different
/// values each can have, and how long a value can be, in bytes of JSON.
const MOST_ATTRIBUTES: usize = 100;
const MOST_VALUES: usize = 500;
const LONGEST_VALUE: usize = 256;

/// Which Logs were counted, of all that the search finds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reach {
    Everything,
    /// The newest [`COUNTED`]. There are more.
    Newest,
    /// The time was up. Everything from here on was counted.
    BackTo(Timestamp),
}

impl Reach {
    /// For a count of `period` that got back to `time`, in microseconds since 1970. That can be after its end,
    /// as whole hours are counted.
    pub fn back_to(time: i64, period: Period) -> Self {
        let time = Timestamp::from_microsecond(time).unwrap_or(period.until);
        Self::BackTo(time.min(period.until))
    }
}

/// How many Logs have each value.
#[derive(Debug)]
pub struct Counts {
    pub reach: Reach,
    /// One for each name of a severity, the worst first.
    pub severities: Vec<(Severity, i64)>,
    pub environments: Most<String>,
    pub releases: Most<String>,
    pub patterns: Most<String>,
    /// Those of all Log patterns after the first 1,000 of a day.
    pub other_patterns: i64,
}

#[derive(Debug)]
pub struct AttributeCounts {
    pub reach: Reach,
    /// Those that most Logs have, by key.
    pub attributes: Vec<(String, Most<Value>)>,
    /// The keys of those with too many different values.
    pub too_many: Vec<String>,
}

/// The values that most Logs have, the most first.
#[derive(Debug)]
pub struct Most<T> {
    pub values: Vec<(T, i64)>,
    /// How many other values there are.
    pub others: usize,
}

impl<T: Ord> Most<T> {
    fn of(counts: impl IntoIterator<Item = (T, i64)>, shown: usize) -> Self {
        let mut values: Vec<_> = counts.into_iter().collect();
        values
            .sort_by(|(one, logs), (other, others)| others.cmp(logs).then_with(|| one.cmp(other)));
        let others = values.len().saturating_sub(shown);
        values.truncate(shown);
        Self { values, others }
    }
}

fn add<K: Eq + Hash>(counts: &mut HashMap<K, i64>, key: K, logs: i64) {
    *counts.entry(key).or_default() += logs;
}

/// What is counted for each Environment, Release and Log pattern.
#[derive(Clone, Copy)]
pub struct OfName {
    pub logs: i64,
    /// The start of the first hour that has any of them.
    pub since: i64,
}

impl OfName {
    fn add(&mut self, other: Self) {
        self.logs += other.logs;
        self.since = self.since.min(other.since);
    }
}

pub fn add_name<K: Eq + Hash>(names: &mut HashMap<K, OfName>, name: K, more: OfName) {
    let of_name = names.entry(name).and_modify(|of_name| of_name.add(more));
    of_name.or_insert(more);
}

#[derive(Default)]
pub struct Tally {
    /// By their numbers.
    pub severities: HashMap<u8, i64>,
    pub environments: HashMap<String, OfName>,
    pub releases: HashMap<String, OfName>,
    pub patterns: HashMap<String, OfName>,
    pub other_patterns: i64,
}

impl Tally {
    /// Adds what was counted in the time before.
    pub fn add(&mut self, other: Self) {
        for (severity, logs) in other.severities {
            add(&mut self.severities, severity, logs);
        }
        for (all, more) in [
            (&mut self.environments, other.environments),
            (&mut self.releases, other.releases),
        ] {
            for (name, of_name) in more {
                add_name(all, name, of_name);
            }
        }
        for (pattern, of_pattern) in other.patterns {
            // Once it is full, one that is not there never comes in, so those that are have all their Logs.
            if self.patterns.len() < MOST_NAMES || self.patterns.contains_key(&pattern) {
                add_name(&mut self.patterns, pattern, of_pattern);
            } else {
                self.other_patterns += of_pattern.logs;
            }
        }
        self.other_patterns += other.other_patterns;
    }

    pub fn finish(self, reach: Reach) -> Counts {
        // By the lowest number that has the same name.
        let mut severities = BTreeMap::new();
        for (number, logs) in self.severities {
            *severities.entry(Severity(number).family()).or_default() += logs;
        }
        let most = |names: HashMap<String, OfName>| {
            let names = names
                .into_iter()
                .map(|(name, of_name)| (name, of_name.logs));
            Most::of(names, SHOWN)
        };
        Counts {
            reach,
            severities: severities.into_iter().rev().collect(),
            environments: most(self.environments),
            releases: most(self.releases),
            patterns: most(self.patterns),
            other_patterns: self.other_patterns,
        }
    }
}

/// The hour of the day, the severity, and the numbers of the Environment, the Release and the Log pattern.
type Combination = (i64, u8, Option<i64>, Option<i64>, Option<i64>);

/// Counts the Logs of one file by the numbers that stand for names there, and looks those up in the end.
#[derive(Default)]
pub struct InFile(HashMap<Combination, i64>);

impl InFile {
    /// What [`InFile::add`] reads of a Log, before any other columns.
    pub const COLUMNS: &str = "severity, environment, release, template";

    pub fn add(&mut self, id: i64, log: &Row<'_>) -> rusqlite::Result<()> {
        let hour = id / (HOUR * IDS_A_MICROSECOND);
        let values = (hour, log.get(0)?, log.get(1)?, log.get(2)?, log.get(3)?);
        add(&mut self.0, values, 1);
        Ok(())
    }

    /// `file` has the Logs of `day`. Log patterns with a number above `most_patterns` are counted together.
    pub fn finish(
        self,
        file: &Connection,
        day: Day,
        most_patterns: i64,
        tally: &mut Tally,
    ) -> rusqlite::Result<()> {
        let (mut environments, mut releases) = (HashMap::new(), HashMap::new());
        let mut patterns = HashMap::new();
        for ((hour, severity, environment, release, pattern), logs) in self.0 {
            add(&mut tally.severities, severity, logs);
            let since = day.start() + hour * HOUR;
            for (names, id) in [
                (&mut environments, environment),
                (&mut releases, release),
                (&mut patterns, pattern),
            ] {
                if let Some(id) = id {
                    add_name(names, id, OfName { logs, since });
                }
            }
        }
        patterns.retain(|id, of_pattern| {
            let is_kept = *id <= most_patterns;
            if !is_kept {
                tally.other_patterns += of_pattern.logs;
            }
            is_kept
        });
        let name = "SELECT name FROM names WHERE id = ?1";
        let template = "SELECT template FROM templates WHERE id = ?1";
        for (sql, ids, names) in [
            (name, environments, &mut tally.environments),
            (name, releases, &mut tally.releases),
            (template, patterns, &mut tally.patterns),
        ] {
            let mut find = file.prepare_cached(sql)?;
            for (id, of_name) in ids {
                add_name(names, find.query_row([id], |row| row.get(0))?, of_name);
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct OfAttribute {
    logs: i64,
    /// By the value in JSON, which tells its type. `None` once there are more than [`MOST_VALUES`].
    values: Option<HashMap<String, i64>>,
}

/// Counts Logs that a search has found, with everything in them.
#[derive(Default)]
pub struct Matches {
    tally: Tally,
    attributes: HashMap<String, OfAttribute>,
}

impl Matches {
    pub fn add(&mut self, files: &LogFiles, found: &[Position]) -> Result<(), Error> {
        for (file, ids) in by_file(found) {
            files.read(file, |logs, dictionary| {
                let mut reader = Reader::new(dictionary)?;
                let mut in_file = InFile::default();
                let columns = InFile::COLUMNS;
                let sql = format!("SELECT {columns}, attributes FROM logs WHERE id = ?1");
                let mut query = logs.prepare(&sql)?;
                for id in ids {
                    let mut rows = query.query([id])?;
                    if let Some(log) = rows.next()? {
                        in_file.add(id, log)?;
                        self.add_attributes(attributes(&mut reader, log.get_ref(4)?)?);
                    }
                }
                Ok(in_file.finish(logs, file.day, i64::MAX, &mut self.tally)?)
            })?;
        }
        Ok(())
    }

    /// Only those that the application sets. The others are nearly the same on every Log.
    fn add_attributes(&mut self, attributes: BTreeMap<String, Value>) {
        for (key, value) in attributes.into_iter().filter(|(key, _)| is_indexed(key)) {
            // A search for one of the values in a list finds it, so each counts, but only once.
            let values = match value {
                Value::Array(list) => list,
                value => vec![value],
            };
            let values = values
                .iter()
                .filter(|it| !matches!(it, Value::Null | Value::Array(_) | Value::Object(_)));
            let values: BTreeSet<_> = values.map(Value::to_string).collect();
            if values.is_empty() {
                continue;
            }
            if !self.attributes.contains_key(&key) && self.attributes.len() >= MOST_ATTRIBUTES {
                continue;
            }
            let of_key = self.attributes.entry(key).or_insert_with(|| OfAttribute {
                logs: 0,
                values: Some(HashMap::new()),
            });
            of_key.logs += 1;
            let Some(counts) = &mut of_key.values else {
                continue;
            };
            for value in values.into_iter().filter(|it| it.len() <= LONGEST_VALUE) {
                add(counts, value, 1);
            }
            if counts.len() > MOST_VALUES {
                of_key.values = None;
            }
        }
    }

    pub fn finish(self, reach: Reach) -> (Counts, AttributeCounts) {
        let mut all: Vec<_> = self.attributes.into_iter().collect();
        all.sort_by(|(one, of_one), (other, of_other)| {
            of_other.logs.cmp(&of_one.logs).then_with(|| one.cmp(other))
        });
        let mut attributes = Vec::new();
        let mut too_many = Vec::new();
        for (key, OfAttribute { values, .. }) in all {
            match values {
                None if too_many.len() < SHOWN_ATTRIBUTES => too_many.push(key),
                Some(values) if attributes.len() < SHOWN_ATTRIBUTES && !values.is_empty() => {
                    let Most { values, others } = Most::of(values, SHOWN_OF_ATTRIBUTE);
                    let read = |(json, logs): (String, i64)| {
                        let value = serde_json::from_str(&json);
                        (value.expect("it was written from a value"), logs)
                    };
                    let values = values.into_iter().map(read).collect();
                    attributes.push((key, Most { values, others }));
                }
                _ => {}
            }
        }
        let attributes = AttributeCounts {
            reach,
            attributes,
            too_many,
        };
        (self.tally.finish(reach), attributes)
    }
}

/// The ids of the rows in each file.
pub fn by_file(positions: &[Position]) -> BTreeMap<LogFile, Vec<i64>> {
    let mut files = BTreeMap::<_, Vec<_>>::new();
    for &Position {
        day,
        id,
        project_id,
    } in positions
    {
        files
            .entry(LogFile { project_id, day })
            .or_default()
            .push(id);
    }
    files
}
