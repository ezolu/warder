//! Searches one file of Logs. An index gives candidates, the newest first, and each is then checked against
//! the whole search. So it is known at any moment how far back the file was searched.

use std::collections::{BTreeMap, VecDeque};

use rusqlite::{
    Connection, OptionalExtension, Row, ToSql, params, params_from_iter, types::Value as Column,
};
use serde_json::Value;

use super::{
    Position, attributes,
    dictionary::Reader,
    search::{Comparison, Condition},
    storing::{indexed_value, is_indexed},
    tally::InFile,
};
use crate::{
    events::hex_id,
    storage::{Error, LogFile, LogFiles, TimeLimit},
};

/// Fewer Logs than this are all taken from an index at once (ADR 0021).
const FEW: usize = 1000;

/// The most ids that are read ahead of the one that is looked for.
const MOST_AHEAD: usize = 128;

/// One file, ready to be searched.
pub struct Searched {
    file: LogFile,
    connection: Connection,
    reader: Reader,
    candidates: Candidates,
    test: Test,
}

/// What came of searching a part of a file.
pub struct Scanned {
    /// The newest first.
    pub found: Vec<Position>,
    /// Every Log with this id or a higher one was searched.
    pub back_to: i64,
    pub is_time_up: bool,
}

impl Searched {
    /// Prepares the search for `condition` from `highest` down to `lowest`. Returns `None` if there is no
    /// such file.
    pub fn open(
        files: &LogFiles,
        file: LogFile,
        time: &TimeLimit,
        condition: Option<&Condition>,
        (lowest, highest): (i64, i64),
    ) -> Result<Option<Self>, Error> {
        let Some((connection, dictionary)) = files.open(file, time)? else {
            return Ok(None);
        };
        let preparing = Preparing {
            file: &connection,
            lowest,
            highest,
        };
        let (test, candidates) = match condition {
            Some(condition) => preparing.prepare(condition)?,
            None => (Test::Always(true), Candidates::everything()),
        };
        Ok(Some(Self {
            file,
            reader: Reader::new(&dictionary)?,
            connection,
            candidates,
            test,
        }))
    }

    /// Prepares the same search among the Logs with the ids `ids`, the highest first.
    pub fn among(
        files: &LogFiles,
        file: LogFile,
        time: &TimeLimit,
        condition: Option<&Condition>,
        ids: Vec<i64>,
    ) -> Result<Option<Self>, Error> {
        let (Some(highest), Some(lowest)) = (ids.first(), ids.last()) else {
            return Ok(None);
        };
        let searched = Self::open(files, file, time, condition, (*lowest, *highest))?;
        Ok(searched.map(|searched| Self {
            candidates: Candidates::Few(ids.into()),
            ..searched
        }))
    }

    /// Finds the newest Logs, at most `most`, from `highest` down to `lowest`. Each call has to start below
    /// the one before.
    pub fn scan(
        &mut self,
        ids: (i64, i64),
        most: usize,
        time: &TimeLimit,
    ) -> Result<Scanned, Error> {
        let LogFile { project_id, day } = self.file;
        let mut found = Vec::new();
        let back_to = self.each(ids, time, |id, _| {
            found.push(Position {
                day,
                id,
                project_id,
            });
            Ok(found.len() < most)
        })?;
        Ok(Scanned {
            found,
            back_to,
            is_time_up: time.is_up() && back_to > ids.0,
        })
    }

    /// Counts all Logs from `highest` down to `lowest`. Returns whether there was time for that.
    pub fn count(
        &mut self,
        ids: (i64, i64),
        time: &TimeLimit,
        in_file: &mut InFile,
    ) -> Result<bool, Error> {
        let back_to = self.each(ids, time, |id, log| {
            in_file.add(id, log)?;
            Ok(true)
        })?;
        Ok(back_to <= ids.0)
    }

    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    /// Calls `found` for each Log that the search finds, the newest first, until that returns false or the time
    /// is up. Returns the id down to which every Log was searched.
    fn each(
        &mut self,
        (lowest, mut highest): (i64, i64),
        time: &TimeLimit,
        mut found: impl FnMut(i64, &Row<'_>) -> Result<bool, Error>,
    ) -> Result<i64, Error> {
        loop {
            let next = self.candidates.next(&self.connection, lowest, highest);
            let next = match time.unless_up(next)? {
                Some(next) if !time.is_up() => next,
                _ => break,
            };
            let Some(id) = next else {
                highest = lowest - 1;
                break;
            };
            let checked = self.check(id, lowest, &mut found);
            let Some(goes_on) = time.unless_up(checked)? else {
                highest = id;
                break;
            };
            highest = id - 1;
            if !goes_on {
                break;
            }
        }
        Ok(highest + 1)
    }

    /// Calls `found` if the search finds the Log with the id `id`. Returns whether to go on.
    fn check(
        &mut self,
        id: i64,
        lowest: i64,
        found: &mut impl FnMut(i64, &Row<'_>) -> Result<bool, Error>,
    ) -> Result<bool, Error> {
        let mut query = self.connection.prepare_cached(
            // It starts with what `InFile` reads.
            "SELECT severity, environment, release, template, trace_id, span_id, attributes
            FROM logs WHERE id = ?1",
        )?;
        let mut rows = query.query([id])?;
        let Some(row) = rows.next()? else {
            return Ok(true);
        };
        let mut candidate = Candidate {
            file: &self.connection,
            id,
            lowest,
            row,
            reader: &mut self.reader,
            attributes: None,
        };
        if self.test.holds(&mut candidate)? {
            found(id, row)
        } else {
            Ok(true)
        }
    }
}

/// Something that gives the ids of Logs in the order of time.
enum Index {
    Everything,
    /// Those that a query in the language of FTS5 finds.
    Words(String),
    /// The id of the key, and the value as it is indexed.
    Attribute(i64, Column),
    Trace([u8; 16]),
    /// The id of the template.
    Pattern(i64),
}

impl Index {
    /// At most `most` ids from `highest` down to `lowest`.
    fn read(
        &self,
        file: &Connection,
        (lowest, highest): (i64, i64),
        most: usize,
    ) -> Result<VecDeque<i64>, Error> {
        let (sql, values): (_, Vec<&dyn ToSql>) = match self {
            Self::Everything => (
                "SELECT id FROM logs WHERE id >= ?1 AND id <= ?2 ORDER BY id DESC LIMIT ?3",
                vec![],
            ),
            Self::Words(words) => (
                "SELECT rowid FROM words WHERE words MATCH ?4 AND rowid >= ?1 AND rowid <= ?2
                ORDER BY rowid DESC LIMIT ?3",
                vec![words],
            ),
            Self::Attribute(key, value) => (
                "SELECT log FROM attribute_values
                WHERE key = ?4 AND value = ?5 AND log >= ?1 AND log <= ?2 ORDER BY log DESC LIMIT ?3",
                vec![key, value],
            ),
            Self::Trace(id) => (
                "SELECT id FROM logs WHERE trace_id = ?4 AND id >= ?1 AND id <= ?2
                ORDER BY id DESC LIMIT ?3",
                vec![id],
            ),
            Self::Pattern(id) => (
                "SELECT id FROM logs WHERE template = ?4 AND id >= ?1 AND id <= ?2
                ORDER BY id DESC LIMIT ?3",
                vec![id],
            ),
        };
        let most = most as i64;
        let range: [&dyn ToSql; 3] = [&lowest, &highest, &most];
        let values = range.into_iter().chain(values);
        let mut query = file.prepare_cached(sql)?;
        let ids = query.query_map(params_from_iter(values), |row| row.get(0))?;
        Ok(ids.collect::<Result<_, _>>()?)
    }
}

/// Goes through an index, from the newest Log back, and reads some ids ahead.
struct Cursor {
    index: Index,
    ahead: VecDeque<i64>,
    /// The ids from here on are in `ahead`, or were passed.
    read_to: i64,
    /// How many to read the next time.
    most: usize,
}

impl Cursor {
    fn new(index: Index) -> Self {
        Self {
            index,
            ahead: VecDeque::new(),
            read_to: i64::MAX,
            most: 4,
        }
    }

    /// The highest id from `highest` down to `lowest`. `highest` never rises from one call to the next.
    fn next(&mut self, file: &Connection, lowest: i64, highest: i64) -> Result<Option<i64>, Error> {
        while self.ahead.front().is_some_and(|id| *id > highest) {
            self.ahead.pop_front();
        }
        if self.ahead.is_empty() && self.read_to > lowest {
            let highest = highest.min(self.read_to - 1);
            self.ahead = self.index.read(file, (lowest, highest), self.most)?;
            self.read_to = match self.ahead.back() {
                Some(last) if self.ahead.len() == self.most => *last,
                _ => lowest,
            };
            self.most = (self.most * 2).min(MOST_AHEAD);
        }
        Ok(self.ahead.front().copied().filter(|id| *id >= lowest))
    }
}

/// Where to look for Logs. Every one that the search finds is among them.
enum Candidates {
    /// The newest first.
    Few(VecDeque<i64>),
    Cursor(Cursor),
    AnyOf(Vec<Candidates>),
}

impl Candidates {
    fn everything() -> Self {
        Self::Cursor(Cursor::new(Index::Everything))
    }

    /// Guesses how many there are.
    fn count(&self) -> usize {
        match self {
            Self::Few(ids) => ids.len(),
            Self::Cursor(cursor) => match cursor.index {
                Index::Everything => usize::MAX,
                // At least `FEW` Logs have the others.
                Index::Words(_) => FEW,
                _ => FEW + 1,
            },
            Self::AnyOf(several) => {
                let counts = several.iter().map(Self::count);
                counts.fold(0, usize::saturating_add)
            }
        }
    }

    fn next(&mut self, file: &Connection, lowest: i64, highest: i64) -> Result<Option<i64>, Error> {
        match self {
            Self::Few(ids) => {
                while ids.front().is_some_and(|id| *id > highest) {
                    ids.pop_front();
                }
                Ok(ids.front().copied().filter(|id| *id >= lowest))
            }
            Self::Cursor(cursor) => cursor.next(file, lowest, highest),
            Self::AnyOf(several) => {
                let mut newest = None;
                for candidates in several {
                    newest = newest.max(candidates.next(file, lowest, highest)?);
                }
                Ok(newest)
            }
        }
    }
}

/// A [`Condition`] for one file, with the numbers that stand for texts there.
enum Test {
    Always(bool),
    All(Vec<Test>),
    Any(Vec<Test>),
    Not(Box<Test>),
    Severity(u8, u8),
    Environment(i64),
    Release(i64),
    Pattern(i64),
    Trace([u8; 16]),
    Span([u8; 8]),
    Words(Cursor),
    Attribute(String, Comparison, Value),
}

/// A Log to check.
struct Candidate<'a> {
    file: &'a Connection,
    id: i64,
    /// Where the part of the file that is searched ends.
    lowest: i64,
    row: &'a Row<'a>,
    reader: &'a mut Reader,
    /// Once they were needed.
    attributes: Option<BTreeMap<String, Value>>,
}

impl Test {
    fn holds(&mut self, log: &mut Candidate<'_>) -> Result<bool, Error> {
        let is = |column, id: i64| {
            let found: Option<i64> = log.row.get(column)?;
            Ok(found == Some(id))
        };
        match self {
            Self::Always(holds) => Ok(*holds),
            Self::All(tests) => {
                for test in tests {
                    if !test.holds(log)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            Self::Any(tests) => {
                for test in tests {
                    if test.holds(log)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            Self::Not(test) => Ok(!test.holds(log)?),
            Self::Severity(lowest, highest) => Ok((*lowest..=*highest).contains(&log.row.get(0)?)),
            Self::Environment(id) => is(1, *id),
            Self::Release(id) => is(2, *id),
            Self::Pattern(id) => is(3, *id),
            Self::Trace(id) => Ok(log.row.get::<_, Option<[u8; 16]>>(4)? == Some(*id)),
            Self::Span(id) => Ok(log.row.get::<_, Option<[u8; 8]>>(5)? == Some(*id)),
            Self::Words(cursor) => Ok(cursor.next(log.file, log.lowest, log.id)? == Some(log.id)),
            Self::Attribute(key, comparison, wanted) => {
                if log.attributes.is_none() {
                    log.attributes = Some(attributes(log.reader, log.row.get_ref(6)?)?);
                }
                let found = log.attributes.as_ref().and_then(|all| all.get(key));
                Ok(found.is_some_and(|found| comparison.holds(found, wanted)))
            }
        }
    }

    /// Those that take longer come later.
    fn cost(&self) -> u8 {
        match self {
            Self::Words(_) => 1,
            Self::Attribute(..) => 2,
            Self::All(tests) | Self::Any(tests) => {
                tests.iter().map(Self::cost).max().unwrap_or_default()
            }
            Self::Not(test) => test.cost(),
            _ => 0,
        }
    }
}

/// Makes a [`Test`] for one file, and finds the shortest way to what it is true of.
struct Preparing<'a> {
    file: &'a Connection,
    lowest: i64,
    highest: i64,
}

impl Preparing<'_> {
    fn prepare(&self, condition: &Condition) -> Result<(Test, Candidates), Error> {
        let everything = |test| Ok((test, Candidates::everything()));
        let nothing = || Ok((Test::Always(false), Candidates::Few(VecDeque::new())));
        match condition {
            Condition::All(conditions) => {
                // Together, FTS5 finds them faster than one after the other.
                let (texts, others): (Vec<_>, Vec<_>) = conditions
                    .iter()
                    .partition(|it| matches!(it, Condition::Text(_)));
                let texts: Vec<_> = texts.into_iter().filter_map(words).collect();
                let mut prepared = Vec::new();
                if !texts.is_empty() {
                    prepared.push(found_by_words(&texts.join(" AND ")));
                }
                for condition in others {
                    prepared.push(self.prepare(condition)?);
                }
                let (mut tests, candidates): (Vec<_>, Vec<_>) = prepared.into_iter().unzip();
                tests.sort_by_key(Test::cost);
                let fewest = candidates.into_iter().min_by_key(Candidates::count);
                let fewest = fewest.unwrap_or_else(Candidates::everything);
                Ok((Test::All(tests), fewest))
            }
            Condition::Any(conditions) => {
                let prepared: Result<Vec<_>, _> =
                    conditions.iter().map(|it| self.prepare(it)).collect();
                let (mut tests, candidates): (Vec<_>, Vec<_>) = prepared?.into_iter().unzip();
                tests.sort_by_key(Test::cost);
                let mut candidates = Candidates::AnyOf(candidates);
                if candidates.count() == usize::MAX {
                    candidates = Candidates::everything();
                }
                Ok((Test::Any(tests), candidates))
            }
            Condition::Not(condition) => {
                let (test, _) = self.prepare(condition)?;
                everything(Test::Not(Box::new(test)))
            }
            Condition::Text(_) => Ok(found_by_words(&words(condition).unwrap_or_default())),
            Condition::Severity { lowest, highest } => {
                everything(Test::Severity(*lowest, *highest))
            }
            Condition::Environment(name) => match self.id("names", "name", name)? {
                Some(id) => everything(Test::Environment(id)),
                None => nothing(),
            },
            Condition::Release(name) => match self.id("names", "name", name)? {
                Some(id) => everything(Test::Release(id)),
                None => nothing(),
            },
            Condition::Pattern(template) => match self.id("templates", "template", template)? {
                Some(id) => Ok((Test::Pattern(id), self.from(Index::Pattern(id))?)),
                None => nothing(),
            },
            Condition::Trace(id) => match hex_id(id) {
                Some(id) => Ok((Test::Trace(id), self.from(Index::Trace(id))?)),
                None => nothing(),
            },
            Condition::Span(id) => match hex_id(id) {
                Some(id) => everything(Test::Span(id)),
                None => nothing(),
            },
            Condition::Attribute {
                key,
                comparison,
                value,
            } => {
                let candidates = self.with_attribute(key, *comparison, value)?;
                let test = Test::Attribute(key.clone(), *comparison, value.clone());
                Ok((test, candidates))
            }
        }
    }

    /// The id of `text` in one of the tables that keep each text once.
    fn id(&self, table: &str, column: &str, text: &str) -> Result<Option<i64>, Error> {
        let sql = format!("SELECT id FROM {table} WHERE {column} = ?1");
        let mut query = self.file.prepare_cached(&sql)?;
        Ok(query.query_row([text], |row| row.get(0)).optional()?)
    }

    /// The Logs in `index`: their ids if there are few.
    fn from(&self, index: Index) -> Result<Candidates, Error> {
        let ids = index.read(self.file, (self.lowest, self.highest), FEW)?;
        if ids.len() < FEW {
            return Ok(Candidates::Few(ids));
        }
        Ok(Candidates::Cursor(Cursor::new(index)))
    }

    fn with_attribute(
        &self,
        key: &str,
        comparison: Comparison,
        value: &Value,
    ) -> Result<Candidates, Error> {
        // A list has each of its values in the index, so that one of them finds it.
        let value = match value {
            Value::Array(list) => list.iter().find_map(indexed_value),
            value => indexed_value(value),
        };
        let Some(value) = value.filter(|_| is_indexed(key)) else {
            return Ok(Candidates::everything());
        };
        let Some(key) = self.id("attribute_keys", "key", key)? else {
            return Ok(Candidates::Few(VecDeque::new()));
        };
        // Large whole numbers are rounded in the index, so it has to look for those that are equal too. Texts
        // come after all numbers.
        let sql = match comparison {
            Comparison::Equal => return self.from(Index::Attribute(key, value)),
            Comparison::Less | Comparison::AtMost => {
                "SELECT log FROM attribute_values WHERE key = ?1 AND value <= ?2 LIMIT ?3"
            }
            Comparison::Greater | Comparison::AtLeast => {
                "SELECT log FROM attribute_values WHERE key = ?1 AND value >= ?2 AND value < ''
                LIMIT ?3"
            }
        };
        let mut query = self.file.prepare_cached(sql)?;
        let ids = query.query_map(params![key, value, FEW as i64], |row| row.get(0))?;
        let mut ids: Vec<i64> = ids.collect::<Result<_, _>>()?;
        if ids.len() >= FEW {
            // They come in the order of their values, and all of them would have to be sorted.
            return Ok(Candidates::everything());
        }
        ids.sort_unstable_by(|one, other| other.cmp(one));
        ids.dedup();
        Ok(Candidates::Few(ids.into()))
    }
}

fn found_by_words(words: &str) -> (Test, Candidates) {
    let cursor = || Cursor::new(Index::Words(words.to_owned()));
    (Test::Words(cursor()), Candidates::Cursor(cursor()))
}

/// The query for a text in the language of FTS5: a phrase, in which nothing has a meaning of its own.
fn words(condition: &Condition) -> Option<String> {
    let Condition::Text(text) = condition else {
        return None;
    };
    // To FTS5, a query ends at a NUL. Between words, it is the same as a space.
    let text = text.replace('\0', " ").replace('"', "\"\"");
    Some(format!("\"{text}\""))
}
