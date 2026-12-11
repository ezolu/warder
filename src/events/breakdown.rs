//! How the Events of an Issue divide over the values of each Tag, counted as they arrive.
//!
//! Some Tags have a new value on every Event, such as the id of a request, so only [`MOST_VALUES`] of each key have
//! a row. If a value comes that has none, it takes the row with the lowest count. It goes on from that count, as
//! nobody knows how often it came before, and the row remembers as `missed` how much of the count is not its own.
//! (This is the Space-Saving algorithm of Metwally, Agrawal and El Abbadi.) So:
//!
//! - A value that more than one in [`MOST_VALUES`] of the Events have always has a row, whenever it first came.
//! - What is counted as its own is never too high. It is exact for every key with no more values than fit.
//! - The counts of a key add up to the number of Events that have it, so no other row has to be written for that.

use rusqlite::{OptionalExtension, Transaction};

use super::{NewEvent, search::Search};
use crate::storage;

/// How many values of one key have a row. The migration that made the table has this number, too.
const MOST_VALUES: i64 = 30;

/// How many keys of one Issue are counted: those that came first.
pub const MOST_KEYS: u32 = 100;

/// Longer values are counted together if they start with the same characters, so many of them.
const LONGEST: usize = 200;

/// At the end of those. With it, they are longer than any other.
const CUT: char = '…';

/// What the Events of an Issue share, counting those that were deleted.
#[derive(Clone, Debug)]
pub struct Breakdown {
    /// How many Events there are.
    pub events: i64,
    /// By key.
    pub tags: Vec<TagCounts>,
}

#[derive(Clone, Debug)]
pub struct TagCounts {
    pub key: String,
    /// The most frequent first.
    pub values: Vec<ValueCount>,
    /// How many Events have the key and were not counted for any of the values.
    pub others: i64,
}

#[derive(Clone, Debug)]
pub struct ValueCount {
    pub value: String,
    pub events: i64,
}

impl TagCounts {
    /// How many Events have the key.
    pub fn events(&self) -> i64 {
        self.others + self.values.iter().map(|value| value.events).sum::<i64>()
    }
}

impl ValueCount {
    /// What to search for to find the Issues with an Event that has this value for `key`. `None` if no search can
    /// ask for it: it is empty, or only the start of it is known.
    pub fn search(&self, key: &str) -> Option<String> {
        let is_whole = self.value.chars().count() <= LONGEST;
        is_whole.then(|| Search::for_tag(key, &self.value))?
    }
}

/// Counts the Tags of an Event that was just added to `issue`.
pub fn count(main: &Transaction<'_>, event: &NewEvent, issue: i64) -> Result<(), storage::Error> {
    let mut add = main.prepare_cached(
        "UPDATE issue_tags SET events = events + 1 WHERE issue_id = ?1 AND key = ?2 AND value = ?3",
    )?;
    // Only asked for if a key is new.
    let mut keys = None;
    for (key, value) in &event.tags {
        let value = shortened(value);
        if add.execute((issue, key, &value))? > 0 {
            continue;
        }
        let values: i64 = main
            .prepare_cached("SELECT count(*) FROM issue_tags WHERE issue_id = ?1 AND key = ?2")?
            .query_row((issue, key), |row| row.get(0))?;
        if values == 0 {
            let keys = match &mut keys {
                Some(keys) => keys,
                None => keys.insert(count_keys(main, issue)?),
            };
            if *keys >= MOST_KEYS {
                continue;
            }
            *keys += 1;
        }
        let missed = match values < MOST_VALUES {
            true => 0,
            false => remove_rarest(main, issue, key)?,
        };
        main.prepare_cached(
            "INSERT INTO issue_tags (issue_id, key, value, organisation_id, events, missed)
            VALUES (?1, ?2, ?3, ?4, ?5 + 1, ?5)",
        )?
        .execute((issue, key, &value, event.organisation_id, missed))?;
    }
    Ok(())
}

fn shortened(value: &str) -> String {
    match value.char_indices().nth(LONGEST) {
        Some((end, _)) => format!("{}{CUT}", &value[..end]),
        None => value.to_owned(),
    }
}

fn count_keys(main: &Transaction<'_>, issue: i64) -> rusqlite::Result<u32> {
    main.prepare_cached("SELECT count(DISTINCT key) FROM issue_tags WHERE issue_id = ?1")?
        .query_row([issue], |row| row.get(0))
}

/// Makes room for another value of `key`, and returns the count of the one that had it.
fn remove_rarest(main: &Transaction<'_>, issue: i64, key: &str) -> rusqlite::Result<i64> {
    // Of those with the same count, the one that was counted least goes.
    main.prepare_cached(
        "DELETE FROM issue_tags WHERE issue_id = ?1 AND key = ?2 AND value = (
            SELECT value FROM issue_tags WHERE issue_id = ?1 AND key = ?2
            ORDER BY events, missed DESC LIMIT 1
        ) RETURNING events",
    )?
    .query_row((issue, key), |row| row.get(0))
}

/// The breakdown of the Issue with the id `issue`, or `None` if there is no such Issue.
pub fn read(main: &Transaction<'_>, issue: i64) -> Result<Option<Breakdown>, storage::Error> {
    let events = main
        .prepare_cached("SELECT event_count FROM issues WHERE id = ?1")?
        .query_row([issue], |row| row.get(0))
        .optional()?;
    let Some(events) = events else {
        return Ok(None);
    };
    let mut query = main.prepare_cached(
        "SELECT key, value, events - missed, missed FROM issue_tags WHERE issue_id = ?1
        ORDER BY key, events - missed DESC, value",
    )?;
    let mut rows = query.query([issue])?;
    let mut tags = Vec::<TagCounts>::new();
    while let Some(row) = rows.next()? {
        let key: String = row.get(0)?;
        if tags.last().is_none_or(|last| last.key != key) {
            tags.push(TagCounts {
                key,
                values: Vec::new(),
                others: 0,
            });
        }
        if let Some(tag) = tags.last_mut() {
            tag.others += row.get::<_, i64>(3)?;
            tag.values.push(ValueCount {
                value: row.get(1)?,
                events: row.get(2)?,
            });
        }
    }
    Ok(Some(Breakdown { events, tags }))
}
