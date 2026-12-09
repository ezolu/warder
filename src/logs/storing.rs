//! Puts Logs into their files.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    mem,
    sync::Arc,
};

use jiff::Timestamp;
use rusqlite::{CachedStatement, OptionalExtension, Transaction, types::Value as Column};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{
    IDS_A_MICROSECOND, Live, Log,
    dictionary::{Dictionary, Writer},
    hourly::{self, MOST_PATTERNS, NewCounts},
    sent,
};
use crate::{
    ingest::envelope::Malformed,
    storage::{Day, Envelope, Error, LogFile, LogFiles, Storage},
};

/// How many dictionaries processing remembers. Each takes about 100 KB.
const DICTIONARIES: usize = 16;

/// How much of a text the index of Attributes holds, in bytes. Whoever looks for a longer one finds those
/// that start like it, and has to compare the rest.
pub const LONGEST_INDEXED: usize = 128;

/// Attributes that describe the SDK, the process, the thread, the server or the line of code. They are
/// nearly the same on every Log, and are not indexed.
const NOT_INDEXED: [&str; 5] = ["sentry.", "process.", "thread.", "server.", "code."];

/// What processing keeps from one round to the next.
pub struct Dictionaries {
    files: LogFiles,
    /// The latest at the end.
    latest: VecDeque<(LogFile, Dictionary)>,
}

impl Dictionaries {
    pub fn new(storage: &Storage) -> Self {
        Self {
            files: storage.log_files().clone(),
            latest: VecDeque::new(),
        }
    }

    fn of(&mut self, file: LogFile) -> Result<&Dictionary, Error> {
        let found = self.latest.iter().position(|(found, _)| *found == file);
        let dictionary = match found.and_then(|position| self.latest.remove(position)) {
            Some((_, dictionary)) => dictionary,
            None => {
                while self.latest.len() >= DICTIONARIES {
                    self.latest.pop_front();
                }
                Dictionary::of(&self.files, file)?
            }
        };
        self.latest.push_back((file, dictionary));
        let (_, dictionary) = self.latest.back().expect("it was just added");
        Ok(dictionary)
    }
}

/// Logs that are ready to be stored, by file.
#[derive(Default)]
pub struct NewLogs(BTreeMap<LogFile, NewInFile>);

struct NewInFile {
    organisation_id: i64,
    dictionary: Arc<[u8]>,
    batches: Vec<Batch>,
}

/// The Logs of one batch that go into the same file.
struct Batch {
    hash: [u8; 16],
    logs: Vec<NewLog>,
}

/// Everything about a Log that goes into the file.
struct NewLog {
    /// The lowest id it can have.
    first_id: i64,
    log: Log,
    /// `None` if it is stored as it is.
    message: Option<Vec<u8>>,
    attributes: Column,
    /// For the index.
    values: Vec<(String, Column)>,
}

impl NewLogs {
    /// The earliest day of the Logs, if there are any.
    pub fn first_day(&self) -> Option<Day> {
        self.0.keys().map(|file| file.day).min()
    }

    /// Reads and compresses the Logs in `batch`, which the Project sent in `envelope`, the one with the id
    /// `id` in the Backlog. This blocks.
    pub fn add(
        &mut self,
        dictionaries: &mut Dictionaries,
        id: i64,
        envelope: &Envelope,
        batch: &[u8],
    ) -> Result<Result<(), Malformed>, Error> {
        let &Envelope {
            organisation_id,
            project_id,
            received_at,
            ..
        } = envelope;
        let Ok((_, _, readable)) = sent::check(batch) else {
            return Ok(Err(Malformed));
        };
        let mut days = BTreeMap::new();
        let mut have_times = true;
        let read = sent::read(&readable, |log| {
            have_times &= log.has_time();
            *days
                .entry(Day::of(log.happened_at(received_at)))
                .or_insert(0) += 1;
        });
        debug_assert!(read.is_ok());
        let hash = hash(batch, (!have_times).then_some((received_at, id)));
        // It is read again for each day, so that however many there are, one dictionary is needed at a
        // time. Nearly always there is one day.
        for (day, count) in days {
            let file = LogFile { project_id, day };
            let dictionary = dictionaries.of(file)?;
            let mut writer = dictionary.writer()?;
            let mut logs = Vec::with_capacity(count);
            let mut result = Ok(());
            let read = sent::read(&readable, |log| {
                let happened_at = log.happened_at(received_at);
                if result.is_ok() && Day::of(happened_at) == day {
                    let log = NewLog::new(&mut writer, day, log.into_log(happened_at));
                    result = log.map(|log| logs.push(log));
                }
            });
            result?;
            debug_assert!(read.is_ok());
            let of_file = self.0.entry(file).or_insert_with(|| NewInFile {
                organisation_id,
                dictionary: dictionary.bytes.clone(),
                batches: Vec::new(),
            });
            of_file.batches.push(Batch { hash, logs });
        }
        Ok(Ok(()))
    }

    /// Stores them, one file after the other, and then counts them. What is there already, from an earlier
    /// try or because the SDK sent it twice, is not stored again, and only counted if it was not yet.
    ///
    /// Those who watch in `live` learn of each Log once, when it is on disk.
    ///
    /// Only processing may call this, for one group of envelopes after the other. The batches of a Project
    /// have to come in the order in which they were accepted, also when they come again.
    pub async fn store(self, storage: &Storage, live: &Live) -> Result<(), Error> {
        if self.0.is_empty() {
            return Ok(());
        }
        let files: Vec<_> = self.0.keys().copied().collect();
        let counted = storage.read(move |main| hourly::counted(main, &files));
        let mut uncounted = Vec::new();
        for ((file, new), counted) in self.0.into_iter().zip(counted.await?) {
            // Each is work of its own for the writer, so that others get their turn.
            let (organisation_id, batches) = (new.organisation_id, new.batches);
            let mut ids = live.is_watched(organisation_id, file).then(Vec::new);
            let store = move |file: &Transaction<'_>| {
                let counts = store(file, batches, counted, ids.as_mut())?;
                Ok((counts, ids))
            };
            let (counts, ids) = storage.write_logs(file, new.dictionary, store).await?;
            live.stored(organisation_id, file, ids.as_deref());
            if counts.up_to > counted {
                uncounted.push((organisation_id, file, counts));
            }
        }
        if uncounted.is_empty() {
            return Ok(());
        }
        storage
            .write(move |main| hourly::add(main, &uncounted))
            .await
    }
}

/// Tells batches apart. The same one has the same times in it, to the microsecond or with a counter. If it
/// has none, it is only the same if it is in the same envelope, which is known by when it was received and
/// its id.
fn hash(batch: &[u8], envelope: Option<(Timestamp, i64)>) -> [u8; 16] {
    let mut hash = Sha256::new();
    hash.update(batch);
    if let Some((received_at, id)) = envelope {
        hash.update(received_at.as_millisecond().to_be_bytes());
        hash.update(id.to_be_bytes());
    }
    let mut short = [0; 16];
    short.copy_from_slice(&hash.finalize()[..16]);
    short
}

impl NewLog {
    fn new(writer: &mut Writer<'_>, day: Day, mut log: Log) -> Result<Self, Error> {
        let attributes = Value::Object(mem::take(&mut log.attributes).into_iter().collect());
        let json = attributes.to_string();
        let mut values = Vec::new();
        if let Value::Object(attributes) = attributes {
            for (key, value) in attributes {
                if !is_indexed(&key) {
                    continue;
                }
                match value {
                    Value::Array(list) => {
                        let list = list.iter().filter_map(indexed_value);
                        values.extend(list.map(|value| (key.clone(), value)));
                    }
                    value => values.extend(indexed_value(&value).map(|value| (key, value))),
                }
            }
        }
        Ok(Self {
            first_id: super::first_id(day, log.happened_at),
            message: writer.compress(&log.message)?,
            attributes: match writer.compress(&json)? {
                Some(compressed) => Column::Blob(compressed),
                None => Column::Text(json),
            },
            values,
            log,
        })
    }
}

/// Whether the values of the Attribute `key` are in the index.
pub fn is_indexed(key: &str) -> bool {
    !NOT_INDEXED.iter().any(|start| key.starts_with(start))
}

/// What the index holds of one value, which can be in a list. It has nothing for other values than texts,
/// numbers, and true and false.
pub fn indexed_value(value: &Value) -> Option<Column> {
    match value {
        Value::Null | Value::Array(_) | Value::Object(_) => None,
        // SQLite has no type for it, and it is not the same as a number.
        Value::Bool(value) => Some(Column::Blob(vec![u8::from(*value)])),
        Value::Number(number) => {
            let integer = number.as_i64().map(Column::Integer);
            integer.or_else(|| number.as_f64().map(Column::Real))
        }
        Value::String(text) => {
            let start = &text[..text.floor_char_boundary(LONGEST_INDEXED)];
            Some(Column::Text(start.to_owned()))
        }
    }
}

/// Stores the batches that are new, and adds the ids of their Logs to `ids`. Returns the counts of those after
/// the one with the number `counted`.
///
/// Those were stored before Warder stopped or failed, and could not be counted any more. They are still in
/// the Backlog, so they come again before any new one, and in the same order. That is why the number after
/// the last that is counted is always free for a new one.
fn store(
    file: &Transaction<'_>,
    batches: Vec<Batch>,
    counted: i64,
    mut ids: Option<&mut Vec<i64>>,
) -> Result<NewCounts, Error> {
    let mut templates = Ids::new(
        file.prepare_cached("SELECT id FROM templates WHERE template = ?1")?,
        file.prepare_cached("INSERT INTO templates (template) VALUES (?1)")?,
    );
    let mut counts = NewCounts::after(counted);
    let mut new = Vec::new();
    {
        let mut find_batch = file.prepare_cached("SELECT number FROM batches WHERE hash = ?1")?;
        let mut add_batch =
            file.prepare_cached("INSERT INTO batches (hash, number) VALUES (?1, ?2)")?;
        for Batch { hash, logs } in batches {
            let known = find_batch.query_row([hash], |row| row.get(0)).optional()?;
            let number = known.unwrap_or(counts.up_to + 1);
            if number > counts.up_to {
                for NewLog { log, .. } in &logs {
                    let template = log.template.as_deref();
                    let id = template.map(|it| templates.of(it)).transpose()?;
                    counts.add(log, id.is_some_and(|id| id <= MOST_PATTERNS));
                }
                counts.up_to = number;
            }
            if known.is_none() {
                add_batch.execute((hash, number))?;
                new.extend(logs);
            }
        }
    }
    // The index of words starts a new part whenever an id is lower than the last one. Those of the same
    // time stay in the order in which they came.
    new.sort_by_key(|log| log.first_id);

    let mut names = Ids::new(
        file.prepare_cached("SELECT id FROM names WHERE name = ?1")?,
        file.prepare_cached("INSERT INTO names (name) VALUES (?1)")?,
    );
    let mut keys = Ids::new(
        file.prepare_cached("SELECT id FROM attribute_keys WHERE key = ?1")?,
        file.prepare_cached("INSERT INTO attribute_keys (key) VALUES (?1)")?,
    );
    let mut add_log = file.prepare_cached(
        "INSERT INTO logs (id, severity, template, environment, release, trace_id, span_id,
            message, attributes)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
    )?;
    let mut add_words =
        file.prepare_cached("INSERT INTO words (rowid, message) VALUES (?1, ?2)")?;
    let mut add_value = file.prepare_cached(
        "INSERT INTO attribute_values (key, value, log) VALUES (?1, ?2, ?3)
        ON CONFLICT DO NOTHING",
    )?;
    for new in new {
        let id = free_id(file, new.first_id)?;
        if let Some(ids) = &mut ids {
            ids.push(id);
        }
        let log = new.log;
        let template = log.template.map(|it| templates.of(&it)).transpose()?;
        let environment = log.environment.map(|it| names.of(&it)).transpose()?;
        let release = log.release.map(|it| names.of(&it)).transpose()?;
        add_words.execute((id, &log.message))?;
        let message = new.message.map_or(Column::Text(log.message), Column::Blob);
        add_log.execute((
            id,
            log.severity.0,
            template,
            environment,
            release,
            log.trace_id,
            log.span_id,
            message,
            new.attributes,
        ))?;
        for (key, value) in new.values {
            add_value.execute((keys.of(&key)?, value, id))?;
        }
    }
    Ok(counts)
}

/// The id after that of the last Log of the same microsecond. If that has no more, the next one has.
fn free_id(file: &Transaction<'_>, mut first: i64) -> Result<i64, Error> {
    let mut last = file.prepare_cached("SELECT max(id) FROM logs WHERE id >= ?1 AND id < ?2")?;
    loop {
        let end = first + IDS_A_MICROSECOND;
        match last.query_row((first, end), |row| row.get::<_, Option<i64>>(0))? {
            None => return Ok(first),
            Some(last) if last + 1 < end => return Ok(last + 1),
            Some(_) => first = end,
        }
    }
}

/// The numbers that stand for texts in one file.
struct Ids<'a> {
    find: CachedStatement<'a>,
    add: CachedStatement<'a>,
    known: HashMap<String, i64>,
}

impl<'a> Ids<'a> {
    fn new(find: CachedStatement<'a>, add: CachedStatement<'a>) -> Self {
        let known = HashMap::new();
        Self { find, add, known }
    }

    fn of(&mut self, text: &str) -> rusqlite::Result<i64> {
        if let Some(id) = self.known.get(text) {
            return Ok(*id);
        }
        let found = self.find.query_row([text], |row| row.get(0)).optional()?;
        let id = match found {
            Some(id) => id,
            None => self.add.insert([text])?,
        };
        self.known.insert(text.to_owned(), id);
        Ok(id)
    }
}
