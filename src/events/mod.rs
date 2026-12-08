//! Events, and the Issues they are grouped into.

mod grouping;
mod payload;
mod storing;
mod tags;

use jiff::Timestamp;
use rusqlite::{OptionalExtension, Row, Transaction};
use tokio::task::spawn_blocking;

pub use self::{
    payload::{name, parse as parse_payload, time, without_half_characters},
    storing::{NewEvent, forget_known, store},
};
use crate::{
    people::hex,
    projects::Project,
    storage::{self, Storage, timestamp},
};

/// How many Issues the list of a Project shows.
pub const LISTED: usize = 100;

#[derive(Clone, Debug)]
pub struct Issue {
    pub id: i64,
    pub title: String,
    pub event_count: i64,
    pub first_seen_at: Timestamp,
    pub last_seen_at: Timestamp,
}

#[derive(Clone, Debug)]
pub struct Event {
    /// As the SDK gave it, in hex.
    pub id: String,
    pub happened_at: Timestamp,
    pub release: Option<String>,
    pub environment: Option<String>,
    /// In hex.
    pub trace_id: Option<String>,
    /// By key.
    pub tags: Vec<(String, String)>,
    /// The JSON that the SDK sent, or `None` if its file cannot be read.
    pub payload: Option<Vec<u8>>,
}

/// Reads what processing has stored. Cloning it is cheap.
#[derive(Clone)]
pub struct Issues(Storage);

impl Issues {
    pub fn new(storage: Storage) -> Self {
        Self(storage)
    }

    /// The [`LISTED`] Issues of `project` that were seen last, the latest first.
    pub async fn latest(&self, project: &Project) -> Result<Vec<Issue>, storage::Error> {
        let project = project.id;
        let find = move |transaction: &Transaction<'_>| {
            let mut query = transaction.prepare_cached(
                "SELECT id, title, event_count, first_seen_at, last_seen_at FROM issues
                WHERE project_id = ?1 ORDER BY last_seen_at DESC, id DESC LIMIT ?2",
            )?;
            let issues = query.query_map((project, LISTED as i64), issue)?;
            Ok(issues.collect::<Result<_, _>>()?)
        };
        self.0.read(find).await
    }

    /// The Issue of `project` with the id `id`, and its latest Event.
    pub async fn find(
        &self,
        project: &Project,
        id: i64,
    ) -> Result<Option<(Issue, Option<Event>)>, storage::Error> {
        let project = project.id;
        let find = move |transaction: &Transaction<'_>| {
            let mut query = transaction.prepare_cached(
                "SELECT id, title, event_count, first_seen_at, last_seen_at FROM issues
                WHERE project_id = ?1 AND id = ?2",
            )?;
            let Some(issue) = query.query_row((project, id), issue).optional()? else {
                return Ok(None);
            };
            Ok::<_, storage::Error>(Some((issue, latest_event(transaction, id)?)))
        };
        let Some((issue, latest)) = self.0.read(find).await? else {
            return Ok(None);
        };
        let Some((mut event, path)) = latest else {
            return Ok(Some((issue, None)));
        };
        let payloads = self.0.payloads().clone();
        let reading = spawn_blocking(move || payloads.read(&path));
        match reading.await.map_err(|_| storage::Error::Closed)? {
            Ok(payload) => event.payload = Some(payload),
            Err(error) => tracing::error!(%error, "the payload of an Event cannot be read"),
        }
        Ok(Some((issue, Some(event))))
    }
}

fn issue(row: &Row<'_>) -> rusqlite::Result<Issue> {
    Ok(Issue {
        id: row.get(0)?,
        title: row.get(1)?,
        event_count: row.get(2)?,
        first_seen_at: timestamp(3, row.get(3)?)?,
        last_seen_at: timestamp(4, row.get(4)?)?,
    })
}

/// The Event of an Issue that happened last, without its payload, and the path to that.
fn latest_event(
    transaction: &Transaction<'_>,
    issue: i64,
) -> rusqlite::Result<Option<(Event, String)>> {
    let mut query = transaction.prepare_cached(
        "SELECT id, event_id, happened_at, release, environment, trace_id, payload FROM events
        WHERE issue_id = ?1 ORDER BY happened_at DESC, id DESC LIMIT 1",
    )?;
    let found = query.query_row([issue], |row| {
        let event = Event {
            id: hex(&row.get::<_, [u8; 16]>(1)?),
            happened_at: timestamp(2, row.get(2)?)?,
            release: row.get(3)?,
            environment: row.get(4)?,
            trace_id: row.get::<_, Option<[u8; 16]>>(5)?.map(|id| hex(&id)),
            tags: Vec::new(),
            payload: None,
        };
        Ok((row.get::<_, i64>(0)?, event, row.get(6)?))
    });
    let Some((row, mut event, path)) = found.optional()? else {
        return Ok(None);
    };
    let mut query =
        transaction.prepare_cached("SELECT key, value FROM event_tags WHERE event = ?1")?;
    let tags = query.query_map([row], |row| Ok((row.get(0)?, row.get(1)?)))?;
    event.tags = tags.collect::<Result<_, _>>()?;
    event.tags.sort();
    Ok(Some((event, path)))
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
