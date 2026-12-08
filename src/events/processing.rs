//! Takes what was accepted out of the Backlog, and stores the Events in it.

use std::{collections::HashSet, time::Duration};

use jiff::Timestamp;
use rusqlite::{OptionalExtension, Transaction};
use serde_json::Value;
use tokio::{
    sync::oneshot,
    task::{JoinHandle, spawn_blocking},
};

use super::{grouping, payload, tags::tags};
use crate::{
    Clock,
    ingest::envelope::{self, Items},
    people::hex,
    storage::{self, Envelope, Payloads, Storage, Waiting},
};

/// How long to wait after a failure before trying again.
const RETRY: Duration = Duration::from_secs(10);

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error(transparent)]
    Storage(#[from] storage::Error),
    #[error("the envelope {0} in the Backlog is damaged")]
    Damaged(i64),
}

/// The one task that processes. It sleeps until something arrives.
pub struct Processing {
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Processing {
    /// Starts with what is in the Backlog already.
    pub fn start(storage: Storage, clock: Clock) -> Self {
        let (stop, stopping) = oneshot::channel();
        let task = tokio::spawn(run(storage, clock, stopping));
        Self { stop, task }
    }

    /// Finishes what is being processed now. The rest stays in the Backlog for the next start.
    pub async fn stop(self) {
        let _ = self.stop.send(());
        let _ = self.task.await;
    }
}

async fn run(storage: Storage, clock: Clock, mut stopping: oneshot::Receiver<()>) {
    loop {
        // In a task of its own, so that a panic ends only that.
        let processed = match tokio::spawn(process_next(storage.clone())).await {
            Ok(result) => result.map_err(|error| error.to_string()),
            Err(panic) => Err(panic.to_string()),
        };
        let wait = async {
            match processed {
                Ok(0) => storage.arrived().await,
                Ok(_) => {}
                Err(error) => {
                    tracing::error!(error, "processing failed, and will be tried again");
                    clock.sleep_until(clock.now() + RETRY).await;
                }
            }
        };
        tokio::select! {
            biased;
            _ = &mut stopping => return,
            () = wait => {}
        }
    }
}

/// Processes the next envelopes together, and returns how many there were.
///
/// Warder can stop at any point in here, and then starts again with the same envelopes. An Event
/// whose row is there already is left out, as is one that an SDK sent twice. A file without a row is
/// written again.
async fn process_next(storage: Storage) -> Result<usize, Error> {
    let waiting = storage.waiting().await?;
    if waiting.is_empty() {
        return Ok(0);
    }
    let ids: Vec<_> = waiting.iter().map(|one| one.id).collect();
    let count = ids.len();
    let new = storage.read(|main| without_known(main, waiting)).await?;
    let payloads = storage.payloads().clone();
    // Slow work, which would hold up the writer.
    let preparing = spawn_blocking(move || prepare(&payloads, new));
    let events = preparing.await.expect("preparing Events panicked")?;
    let store = move |main: &Transaction<'_>| {
        for event in &events {
            store(main, event)?;
        }
        Ok(())
    };
    storage
        .write_processed::<storage::Error>(ids, store)
        .await?;
    Ok(count)
}

/// Leaves out the envelopes whose Event is stored already, or is in an earlier one of them. Only
/// processing stores Events, one batch at a time, so this stays true until they are stored.
fn without_known(
    main: &Transaction<'_>,
    waiting: Vec<Waiting>,
) -> Result<Vec<Waiting>, storage::Error> {
    let mut query =
        main.prepare_cached("SELECT 1 FROM events WHERE project_id = ?1 AND event_id = ?2")?;
    let mut seen = HashSet::new();
    let mut new = Vec::new();
    for one in waiting {
        if let Some(event) = one.envelope.event_id {
            let key = (one.envelope.project_id, event);
            if !seen.insert(key) || query.exists(key)? {
                continue;
            }
        }
        new.push(one);
    }
    Ok(new)
}

/// Everything about an Event that goes into the database.
struct NewEvent {
    organisation_id: i64,
    project_id: i64,
    event_id: [u8; 16],
    key: grouping::Key,
    title: String,
    happened_at: Timestamp,
    received_at: Timestamp,
    release: Option<String>,
    environment: Option<String>,
    trace_id: Option<[u8; 16]>,
    span_id: Option<[u8; 8]>,
    tags: Vec<(String, String)>,
    payload: String,
}

/// Reads the Events in the envelopes, and saves their payloads.
fn prepare(payloads: &Payloads, waiting: Vec<Waiting>) -> Result<Vec<NewEvent>, Error> {
    let mut saving = payloads.save();
    let mut events = Vec::new();
    for Waiting { id, envelope } in waiting {
        for item in Items::new(&envelope.items) {
            let item = item.map_err(|_| Error::Damaged(id))?;
            if item.kind != envelope::EVENT {
                continue;
            }
            let event_id = envelope.event_id.ok_or(Error::Damaged(id))?;
            let event = serde_json::from_slice(item.payload).map_err(|_| Error::Damaged(id))?;
            let event = read(&envelope, event_id, &event);
            saving.add(&event.payload, item.payload)?;
            events.push(event);
        }
    }
    saving.finish()?;
    Ok(events)
}

fn read(envelope: &Envelope, event_id: [u8; 16], event: &Value) -> NewEvent {
    let &Envelope {
        organisation_id,
        project_id,
        received_at,
        ..
    } = envelope;
    NewEvent {
        organisation_id,
        project_id,
        event_id,
        key: grouping::key(event),
        title: payload::title(event),
        happened_at: payload::happened_at(event, received_at),
        received_at,
        release: payload::name(&event["release"]),
        environment: payload::name(&event["environment"]),
        trace_id: payload::trace_id(event),
        span_id: payload::span_id(event),
        tags: tags(event).into_iter().collect(),
        payload: Payloads::path(project_id, received_at, &hex(&event_id)),
    }
}

fn store(main: &Transaction<'_>, event: &NewEvent) -> Result<(), storage::Error> {
    let issue = issue_of(main, event)?;
    main.prepare_cached(
        "UPDATE issues SET event_count = event_count + 1,
            first_seen_at = min(first_seen_at, ?2), last_seen_at = max(last_seen_at, ?2)
        WHERE id = ?1",
    )?
    .execute((issue, event.happened_at.as_millisecond()))?;
    main.prepare_cached(
        "INSERT INTO events (organisation_id, project_id, issue_id, event_id, happened_at,
            received_at, release, environment, trace_id, span_id, payload)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
    )?
    .execute((
        event.organisation_id,
        event.project_id,
        issue,
        event.event_id,
        event.happened_at.as_millisecond(),
        event.received_at.as_millisecond(),
        &event.release,
        &event.environment,
        event.trace_id,
        event.span_id,
        &event.payload,
    ))?;
    let row = main.last_insert_rowid();
    let mut add_tag = main.prepare_cached(
        "INSERT INTO event_tags (event, key, value, organisation_id) VALUES (?1, ?2, ?3, ?4)",
    )?;
    for (key, value) in &event.tags {
        add_tag.execute((row, key, value, event.organisation_id))?;
    }
    Ok(())
}

/// The id of the Issue that the Event belongs to. If there is none yet, it is created, with no
/// Events.
fn issue_of(main: &Transaction<'_>, event: &NewEvent) -> Result<i64, storage::Error> {
    let found = main
        .prepare_cached(
            "SELECT issue_id FROM grouping_keys
            WHERE project_id = ?1 AND version = ?2 AND hash = ?3",
        )?
        .query_row((event.project_id, grouping::VERSION, event.key), |row| {
            row.get(0)
        })
        .optional()?;
    if let Some(issue) = found {
        return Ok(issue);
    }
    let happened_at = event.happened_at.as_millisecond();
    main.prepare_cached(
        "INSERT INTO issues
            (organisation_id, project_id, title, event_count, first_seen_at, last_seen_at)
        VALUES (?1, ?2, ?3, 0, ?4, ?4)",
    )?
    .execute((
        event.organisation_id,
        event.project_id,
        &event.title,
        happened_at,
    ))?;
    let issue = main.last_insert_rowid();
    main.prepare_cached(
        "INSERT INTO grouping_keys (organisation_id, project_id, version, hash, issue_id)
        VALUES (?1, ?2, ?3, ?4, ?5)",
    )?
    .execute((
        event.organisation_id,
        event.project_id,
        grouping::VERSION,
        event.key,
        issue,
    ))?;
    Ok(issue)
}
