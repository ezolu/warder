//! Adds up how many Logs have each value, and picks what is worth showing of that.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    hash::Hash,
};

use jiff::Timestamp;
use rusqlite::{Connection, Row};
use serde_json::Value;

use super::{Position, Severity, attributes, dictionary::Reader, storing::is_indexed};
use crate::storage::{Error, LogFile, LogFiles};

/// How many of the newest matches are counted if every one has to be read (ADR 0021).
pub const COUNTED: usize = 10_000;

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

#[derive(Default)]
pub struct Tally {
    /// By their numbers.
    pub severities: HashMap<u8, i64>,
    pub environments: HashMap<String, i64>,
    pub releases: HashMap<String, i64>,
    pub patterns: HashMap<String, i64>,
    pub other_patterns: i64,
}

impl Tally {
    pub fn add(&mut self, other: Self) {
        for (severity, logs) in other.severities {
            add(&mut self.severities, severity, logs);
        }
        for (all, more) in [
            (&mut self.environments, other.environments),
            (&mut self.releases, other.releases),
            (&mut self.patterns, other.patterns),
        ] {
            for (name, logs) in more {
                add(all, name, logs);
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
        Counts {
            reach,
            severities: severities.into_iter().rev().collect(),
            environments: Most::of(self.environments, SHOWN),
            releases: Most::of(self.releases, SHOWN),
            patterns: Most::of(self.patterns, SHOWN),
            other_patterns: self.other_patterns,
        }
    }
}

/// The severity, and the numbers of the Environment, the Release and the Log pattern.
type Combination = (u8, Option<i64>, Option<i64>, Option<i64>);

/// Counts the Logs of one file by the numbers that stand for names there, and looks those up in the end.
#[derive(Default)]
pub struct InFile(HashMap<Combination, i64>);

impl InFile {
    /// What [`InFile::add`] reads, in this order.
    pub const COLUMNS: &str = "severity, environment, release, template";

    pub fn add(&mut self, log: &Row<'_>) -> rusqlite::Result<()> {
        let values = (log.get(0)?, log.get(1)?, log.get(2)?, log.get(3)?);
        add(&mut self.0, values, 1);
        Ok(())
    }

    /// Log patterns with a number above `most_patterns` are counted together.
    pub fn finish(
        self,
        file: &Connection,
        most_patterns: i64,
        tally: &mut Tally,
    ) -> rusqlite::Result<()> {
        let (mut environments, mut releases) = (HashMap::new(), HashMap::new());
        let mut patterns = HashMap::new();
        for ((severity, environment, release, pattern), logs) in self.0 {
            add(&mut tally.severities, severity, logs);
            for (counts, id) in [
                (&mut environments, environment),
                (&mut releases, release),
                (&mut patterns, pattern),
            ] {
                if let Some(id) = id {
                    add(counts, id, logs);
                }
            }
        }
        patterns.retain(|id, logs| {
            let is_kept = *id <= most_patterns;
            if !is_kept {
                tally.other_patterns += *logs;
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
            for (id, logs) in ids {
                let name: String = find.query_row([id], |row| row.get(0))?;
                add(names, name, logs);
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
                        in_file.add(log)?;
                        self.add_attributes(attributes(&mut reader, log.get_ref(4)?)?);
                    }
                }
                Ok(in_file.finish(logs, i64::MAX, &mut self.tally)?)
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
