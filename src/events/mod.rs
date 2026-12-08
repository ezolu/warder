//! Events, and the Issues they are grouped into.

mod breakdown;
mod grouping;
mod hours;
mod in_trace;
mod index;
mod list;
mod payload;
mod search;
mod storing;
mod tags;

use jiff::Timestamp;
use rusqlite::{OptionalExtension, Row, Transaction};
use tokio::task::spawn_blocking;

use self::storing::NameKind;
pub use self::{
    breakdown::{Breakdown, MOST_KEYS, TagCounts},
    hours::Hours,
    in_trace::InTrace,
    list::{Listed, Position, State, Wanted},
    payload::{name, parse as parse_payload, sent_message, text, time, without_half_characters},
    search::Search,
    storing::{NewEvent, known, store},
};
use crate::{
    people::hex,
    projects::Project,
    storage::{self, Storage, timestamp},
};

#[derive(Clone, Debug)]
pub struct Issue {
    pub id: i64,
    pub project_id: i64,
    pub title: String,
    pub state: State,
    pub event_count: i64,
    pub first_seen_at: Timestamp,
    pub last_seen_at: Timestamp,
    /// The last of them is the one in which it was last seen.
    pub hours: Hours,
}

/// The names that a filter offers, the newest first.
#[derive(Clone, Debug)]
pub struct Names {
    pub environments: Vec<String>,
    pub releases: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Event {
    /// As the SDK gave it, in hex.
    pub id: String,
    pub happened_at: Timestamp,
    pub release: Option<String>,
    pub environment: Option<String>,
    pub trace_id: Option<[u8; 16]>,
    /// By key.
    pub tags: Vec<(String, String)>,
    /// The JSON that the SDK sent, or `None` if its file cannot be read.
    pub payload: Option<Vec<u8>>,
}

/// The id that an SDK gave to an Event.
pub type EventId = [u8; 16];

/// An Event, and the way from it to others of its Issue.
#[derive(Clone, Debug)]
pub struct OpenEvent {
    pub event: Event,
    pub steps: Steps,
}

/// The ids of other Events of an Issue, in hex. They are in the order in which they happened. The first and
/// the older are `None` for the first one, and the newer and the latest for the latest one.
#[derive(Clone, Debug)]
pub struct Steps {
    pub first: Option<String>,
    pub older: Option<String>,
    pub newer: Option<String>,
    pub latest: Option<String>,
}

/// Reads what processing has stored. Cloning it is cheap.
#[derive(Clone)]
pub struct Issues(Storage);

impl Issues {
    pub fn new(storage: Storage) -> Self {
        Self(storage)
    }

    /// The next page of the Issues of `projects`, which belong to one Organisation.
    pub async fn list(
        &self,
        projects: &[Project],
        wanted: Wanted,
    ) -> Result<Listed, storage::Error> {
        let projects = projects.to_vec();
        let list = move |main: &Transaction<'_>| list::list(main, &projects, &wanted);
        self.0.read(list).await
    }

    /// The Environments and Releases that Events of `projects` came with.
    pub async fn names(&self, projects: &[Project]) -> Result<Names, storage::Error> {
        let projects = projects.to_vec();
        let find = move |main: &Transaction<'_>| {
            Ok(Names {
                environments: list::names(main, &projects, NameKind::Environment)?,
                releases: list::names(main, &projects, NameKind::Release)?,
            })
        };
        self.0.read(find).await
    }

    /// How the Events of the Issue with the id `issue` divide over the values of each Tag.
    pub async fn breakdown(&self, issue: i64) -> Result<Option<Breakdown>, storage::Error> {
        let read = move |main: &Transaction<'_>| breakdown::read(main, issue);
        self.0.read(read).await
    }

    /// The Issues of `projects` with an Event in the trace with the id `trace`. Give it all those of one Organisation.
    pub async fn in_trace(
        &self,
        projects: &[Project],
        trace: [u8; 16],
    ) -> Result<InTrace, storage::Error> {
        let projects = projects.to_vec();
        let find = move |main: &Transaction<'_>| in_trace::find(main, &projects, trace);
        self.0.read(find).await
    }

    /// The Issue with the id `id`, if it belongs to one of `projects`, and its Event with the id
    /// `event`, or else its latest. There is no such Issue if it does not have that Event.
    pub async fn find(
        &self,
        projects: &[Project],
        id: i64,
        event: Option<EventId>,
    ) -> Result<Option<(Issue, Option<OpenEvent>)>, storage::Error> {
        let projects: Vec<_> = projects.iter().map(|project| project.id).collect();
        let find = move |transaction: &Transaction<'_>| {
            let issue = read_issue(transaction, id).optional()?;
            let Some(issue) = issue.filter(|issue| projects.contains(&issue.project_id)) else {
                return Ok(None);
            };
            let found = find_event(transaction, id, event)?;
            if event.is_some() && found.is_none() {
                return Ok(None);
            }
            Ok::<_, storage::Error>(Some((issue, found)))
        };
        let Some((issue, found)) = self.0.read(find).await? else {
            return Ok(None);
        };
        let Some((mut open, path)) = found else {
            return Ok(Some((issue, None)));
        };
        let payloads = self.0.payloads().clone();
        let reading = spawn_blocking(move || payloads.read(&path));
        match reading.await.map_err(|_| storage::Error::Closed)? {
            Ok(payload) => open.event.payload = Some(payload),
            Err(error) => tracing::error!(%error, "the payload of an Event cannot be read"),
        }
        Ok(Some((issue, Some(open))))
    }
}

/// The Issue with the id `id`, whatever Project it belongs to.
fn read_issue(main: &Transaction<'_>, id: i64) -> rusqlite::Result<Issue> {
    let mut query = main.prepare_cached(
        "SELECT project_id, title, state, event_count, first_seen_at, last_seen_at, hours
        FROM issues WHERE id = ?1",
    )?;
    query.query_row([id], |row| {
        Ok(Issue {
            id,
            project_id: row.get(0)?,
            title: row.get(1)?,
            state: State::stored(2, &row.get::<_, String>(2)?)?,
            event_count: row.get(3)?,
            first_seen_at: timestamp(4, row.get(4)?)?,
            last_seen_at: timestamp(5, row.get(5)?)?,
            hours: Hours::from(row.get::<_, hours::Stored>(6)?),
        })
    })
}

/// An Event of `issue`, the one with the id `event` or else the latest, without its payload, and the path to
/// that.
fn find_event(
    transaction: &Transaction<'_>,
    issue: i64,
    event: Option<EventId>,
) -> rusqlite::Result<Option<(OpenEvent, String)>> {
    let columns = "id, event_id, happened_at, release, environment, trace_id, payload";
    let read = |row: &Row<'_>| {
        let event = Event {
            id: hex(&row.get::<_, EventId>(1)?),
            happened_at: timestamp(2, row.get(2)?)?,
            release: row.get(3)?,
            environment: row.get(4)?,
            trace_id: row.get(5)?,
            tags: Vec::new(),
            payload: None,
        };
        let place: (i64, i64) = (row.get(2)?, row.get(0)?);
        Ok((place, event, row.get(6)?))
    };
    let found = match event {
        Some(event) => transaction
            .prepare_cached(&format!(
                "SELECT {columns} FROM events WHERE issue_id = ?1 AND event_id = ?2
                    AND project_id = (SELECT project_id FROM issues WHERE id = ?1)"
            ))?
            .query_row((issue, event), read),
        None => transaction
            .prepare_cached(&format!(
                "SELECT {columns} FROM events WHERE issue_id = ?1
                ORDER BY happened_at DESC, id DESC LIMIT 1"
            ))?
            .query_row([issue], read),
    };
    let Some((place, mut event, path)) = found.optional()? else {
        return Ok(None);
    };
    let mut query =
        transaction.prepare_cached("SELECT key, value FROM event_tags WHERE event = ?1")?;
    let tags = query.query_map([place.1], |row| Ok((row.get(0)?, row.get(1)?)))?;
    event.tags = tags.collect::<Result<_, _>>()?;
    event.tags.sort();
    let steps = find_steps(transaction, issue, place)?;
    Ok(Some((OpenEvent { event, steps }, path)))
}

/// Where to go from the Event of `issue` that happened at the first of `place`, in the row with the second as
/// its id. The latter decides between those that happened at the same time.
fn find_steps(
    transaction: &Transaction<'_>,
    issue: i64,
    (happened_at, row): (i64, i64),
) -> rusqlite::Result<Steps> {
    let find = |sql| {
        let mut query = transaction.prepare_cached(sql)?;
        let id = query.query_row((issue, happened_at, row), |row| row.get::<_, EventId>(0));
        Ok::<_, rusqlite::Error>(id.optional()?.map(|id| hex(&id)))
    };
    Ok(Steps {
        first: find(
            "SELECT event_id FROM events WHERE issue_id = ?1 AND (happened_at, id) < (?2, ?3)
            ORDER BY happened_at, id LIMIT 1",
        )?,
        older: find(
            "SELECT event_id FROM events WHERE issue_id = ?1 AND (happened_at, id) < (?2, ?3)
            ORDER BY happened_at DESC, id DESC LIMIT 1",
        )?,
        newer: find(
            "SELECT event_id FROM events WHERE issue_id = ?1 AND (happened_at, id) > (?2, ?3)
            ORDER BY happened_at, id LIMIT 1",
        )?,
        latest: find(
            "SELECT event_id FROM events WHERE issue_id = ?1 AND (happened_at, id) > (?2, ?3)
            ORDER BY happened_at DESC, id DESC LIMIT 1",
        )?,
    })
}

/// Reads an id of `N` bytes in hex. Some SDKs write dashes in it.
pub fn hex_id<const N: usize>(text: &str) -> Option<[u8; N]> {
    let mut digits = text.chars().filter(|character| *character != '-');
    let mut id = [0; N];
    for byte in &mut id {
        let (high, low) = (digits.next()?.to_digit(16)?, digits.next()?.to_digit(16)?);
        *byte = u8::try_from(high * 16 + low).ok()?;
    }
    digits.next().is_none().then_some(id)
}

/// Reads the id of a trace. Where there is no trace, some SDKs write one that is all zeros, which would link
/// everything that has nothing to do with each other.
pub fn trace_id(text: &str) -> Option<[u8; 16]> {
    hex_id(text).filter(|id| *id != [0; 16])
}

#[cfg(test)]
mod tests;
