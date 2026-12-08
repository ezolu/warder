//! Stores Events, each in its Issue.

use std::collections::HashSet;

use jiff::Timestamp;
use rusqlite::{OptionalExtension, Transaction};
use serde_json::Value;

use super::{grouping, payload, tags::tags};
use crate::{
    people::hex,
    storage::{self, Envelope, Payloads, Waiting},
};

/// Forgets the id of every Event that is stored already, or is in an earlier one of the envelopes, so that
/// it is left out. Only processing stores Events, one batch at a time, so this stays true until they are
/// stored.
pub fn forget_known(
    main: &Transaction<'_>,
    mut waiting: Vec<Waiting>,
) -> Result<Vec<Waiting>, storage::Error> {
    let mut query =
        main.prepare_cached("SELECT 1 FROM events WHERE project_id = ?1 AND event_id = ?2")?;
    let mut seen = HashSet::new();
    for Waiting { envelope, .. } in &mut waiting {
        if let Some(event) = envelope.event_id {
            let key = (envelope.project_id, event);
            if !seen.insert(key) || query.exists(key)? {
                envelope.event_id = None;
            }
        }
    }
    Ok(waiting)
}

/// Everything about an Event that goes into the database.
pub struct NewEvent {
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
    /// The path of its file.
    pub payload: String,
}

impl NewEvent {
    /// The Event in `envelope` with the id `event_id`.
    pub fn new(envelope: &Envelope, event_id: [u8; 16], event: &Value) -> Self {
        let &Envelope {
            organisation_id,
            project_id,
            received_at,
            ..
        } = envelope;
        Self {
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
}

pub fn store(main: &Transaction<'_>, event: &NewEvent) -> Result<(), storage::Error> {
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
