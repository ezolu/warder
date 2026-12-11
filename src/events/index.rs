//! What the search for Issues finds an Event by. All of it is in one index of words, `event_index`, because that
//! writes little for each Event however many Tags it has, and finds what has to be true of the same one.
//!
//! The column `words` has the text. The column `tags` has one word for each Tag, which is a hash of it, as they
//! are found only as they are, and these, which say whose the Event is: `o` and the id of the Organisation, `p`
//! and that of the Project, and `i` and that of the Issue. No hash starts with one of these letters.

use rusqlite::Transaction;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{payload, search::Search, storing::ENVIRONMENT};
use crate::{people::hex, storage};

/// How much of an Event's text can be found, in characters. The payload has all of it.
const LONGEST: usize = 16 * 1024;
const LONGEST_PART: usize = 2 * 1024;

/// How many of the exceptions can be found by what they say, from the outermost.
const MOST_EXCEPTIONS: usize = 32;

/// The bits of a `rowid` that have the number of the Event in its Issue.
const NUMBER_BITS: u32 = 32;

/// The number in place of an Event's for the title of the Issue.
const TITLE: i64 = 0;

/// The `rowid` of an Event.
fn row(issue: i64, number: i64) -> i64 {
    // Beyond 4 billion Events of one Issue, the last one that fits stands for the rest.
    issue << NUMBER_BITS | number.min((1 << NUMBER_BITS) - 1)
}

/// The Issue that has the Event with this `rowid`.
pub fn issue_in(row: i64) -> i64 {
    row >> NUMBER_BITS
}

/// The last `rowid` that an Event of `issue` can have.
pub fn last_row(issue: i64) -> i64 {
    row(issue, i64::MAX)
}

/// The text of an Event that can be searched: what kinds of exceptions it has, where it happened, and what it
/// says. What is most useful comes first, in case that not all of it fits.
pub fn words(event: &Value) -> String {
    let exceptions: Vec<_> = payload::exceptions(event)
        .iter()
        .rev()
        .take(MOST_EXCEPTIONS)
        .collect();
    let part = |name| {
        exceptions
            .iter()
            .filter_map(move |it| payload::text(&it[name]))
    };
    let own_frame = payload::frames(event)
        .iter()
        .rev()
        .find(|frame| frame["in_app"] == true);
    let place = own_frame.into_iter().flat_map(|frame| {
        let module = payload::text(&frame["module"]).or_else(|| payload::text(&frame["filename"]));
        module.into_iter().chain(payload::text(&frame["function"]))
    });
    let names = [&event["culprit"], &event["transaction"]];
    let parts = part("type")
        .chain(place)
        .chain(names.into_iter().filter_map(payload::text))
        .chain(part("value"))
        .chain(payload::sent_message(event));
    let mut words = String::new();
    for part in parts {
        // On a line of its own. To the index, that is the same as a space.
        words.extend(part.chars().take(LONGEST_PART));
        words.push('\n');
    }
    words.chars().take(LONGEST).collect()
}

/// The word that stands for a Tag.
fn tag(key: &str, value: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(key.len().to_le_bytes());
    hash.update(key);
    hash.update(value);
    hex(&hash.finalize()[..8])
}

/// Whose an Event is.
#[derive(Clone, Copy)]
pub struct Owner {
    pub organisation: i64,
    pub project: i64,
    pub issue: i64,
}

/// What is to be added to the index.
#[derive(Default)]
pub struct NewRows(Vec<(i64, String, String)>);

impl NewRows {
    pub fn add_title(&mut self, owner: Owner, title: &str) {
        self.add(owner, TITLE, title, &[]);
    }

    /// The same for the Issue of a Cron Monitor, which has no Events: it is found by `words`, and by its Environment.
    pub fn add_job(&mut self, owner: Owner, words: &str, environment: &str) {
        let tags = [(ENVIRONMENT.to_owned(), environment.to_owned())];
        self.add(owner, TITLE, words, &tags);
    }

    /// Adds the Event with the number `number` in its Issue.
    pub fn add(&mut self, owner: Owner, number: i64, words: &str, tags: &[(String, String)]) {
        let Owner {
            organisation,
            project,
            issue,
        } = owner;
        let mut all = format!("o{organisation} p{project} i{issue}");
        for (key, value) in tags {
            all.push(' ');
            all += &tag(key, value);
        }
        self.0.push((row(issue, number), words.to_owned(), all));
    }

    pub fn store(mut self, main: &Transaction<'_>) -> Result<(), storage::Error> {
        // Otherwise the index starts a new part of itself each time that one is lower than the last.
        self.0.sort_unstable_by_key(|(row, ..)| *row);
        let mut add = main
            .prepare_cached("INSERT INTO event_index (rowid, words, tags) VALUES (?1, ?2, ?3)")?;
        for row in self.0 {
            add.execute(row)?;
        }
        Ok(())
    }
}

/// Removes the row of the Event with the number `number` in `issue`. The title stays.
pub fn remove_event(main: &Transaction<'_>, issue: i64, number: i64) -> rusqlite::Result<()> {
    main.prepare_cached("DELETE FROM event_index WHERE rowid = ?1")?
        .execute([row(issue, number.max(TITLE + 1))])?;
    Ok(())
}

/// Removes the title of `issue`, so that it can get another.
pub fn remove_title(main: &Transaction<'_>, issue: i64) -> rusqlite::Result<()> {
    main.prepare_cached("DELETE FROM event_index WHERE rowid = ?1")?
        .execute([row(issue, TITLE)])?;
    Ok(())
}

/// Which Events a search looks at.
#[derive(Clone, Copy)]
pub enum Within {
    Organisation(i64),
    Project(i64),
    Issue(i64),
}

/// What to ask the index for, to find the Events that have everything in `search`.
pub fn query(search: &Search, within: Within) -> String {
    let within = match within {
        Within::Organisation(id) => format!("o{id}"),
        Within::Project(id) => format!("p{id}"),
        Within::Issue(id) => format!("i{id}"),
    };
    let mut query = format!("tags : {within}");
    for (key, value) in &search.tags {
        query += &format!(" AND tags : \"{}\"", tag(key, value));
    }
    for text in &search.texts {
        // To FTS5, a query ends at a NUL. Between words, it is the same as a space.
        let text = text.replace('\0', " ").replace('"', "\"\"");
        query += &format!(" AND words : \"{text}\"");
    }
    query
}
