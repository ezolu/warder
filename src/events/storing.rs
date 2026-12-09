//! Stores Events, each in its Issue.

use std::{collections::HashSet, sync::Arc};

use jiff::Timestamp;
use rusqlite::{OptionalExtension, Transaction};
use serde_json::Value;

use super::{
    breakdown, grouping,
    hours::{self, Hours},
    index::{self, NewRows, Owner},
    lifecycle::{self, Stored},
    payload, releases, summary,
    tags::tags,
};
use crate::{
    people::hex,
    storage::{self, Day, Envelope, Payloads, timestamp},
};

/// Those of `waiting` whose Event is stored already, or is in an earlier one of them, by their ids. Only
/// processing stores Events, one batch at a time, so this stays true until they are stored.
pub fn known(
    main: &Transaction<'_>,
    waiting: &[(i64, Arc<Envelope>)],
) -> Result<HashSet<i64>, storage::Error> {
    let mut query =
        main.prepare_cached("SELECT 1 FROM events WHERE project_id = ?1 AND event_id = ?2")?;
    let (mut seen, mut known) = (HashSet::new(), HashSet::new());
    for (id, envelope) in waiting {
        if let Some(event) = envelope.event_id {
            let key = (envelope.project_id, event);
            if !seen.insert(key) || query.exists(key)? {
                known.insert(*id);
            }
        }
    }
    Ok(known)
}

/// Everything about an Event that goes into the database.
pub struct NewEvent {
    pub(super) organisation_id: i64,
    project_id: i64,
    event_id: [u8; 16],
    key: grouping::Key,
    title: String,
    happened_at: Timestamp,
    received_at: Timestamp,
    /// The id of its envelope in the Backlog.
    envelope: i64,
    release: Option<String>,
    environment: Option<String>,
    trace_id: Option<[u8; 16]>,
    span_id: Option<[u8; 8]>,
    pub(super) tags: Vec<(String, String)>,
    /// What it can be found by, besides its Tags.
    words: String,
    /// The path of its file.
    pub payload: String,
}

impl NewEvent {
    pub fn received_at(&self) -> Timestamp {
        self.received_at
    }

    /// The Event with the id `event_id` in `envelope`, which has the id `waiting` in the Backlog.
    pub fn new(waiting: i64, envelope: &Envelope, event_id: [u8; 16], event: &Value) -> Self {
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
            envelope: waiting,
            release: payload::name(&event["release"]),
            environment: payload::name(&event["environment"]),
            trace_id: payload::trace_id(event),
            span_id: payload::span_id(event),
            tags: tags(event).into_iter().collect(),
            words: index::words(event),
            payload: Payloads::path(project_id, received_at, &hex(&event_id)),
        }
    }

    fn owner(&self, issue: i64) -> Owner {
        Owner {
            organisation: self.organisation_id,
            project: self.project_id,
            issue,
        }
    }
}

/// Stores `events`, in this order. Whatever is counted of an Event changes in the same transaction that adds its
/// row, so one that is processed again and is [`known`] by then is not counted twice. So does what has become of its
/// Issue, which the history says happened at `now`.
pub fn store(
    main: &Transaction<'_>,
    events: &[NewEvent],
    now: Timestamp,
) -> Result<(), storage::Error> {
    let mut rows = NewRows::default();
    for event in events {
        store_one(main, event, &mut rows, now)?;
    }
    rows.store(main)
}

fn store_one(
    main: &Transaction<'_>,
    event: &NewEvent,
    rows: &mut NewRows,
    now: Timestamp,
) -> Result<(), storage::Error> {
    let mut issue = issue_of(main, event, rows)?;
    let number = issue.event_count + 1;
    main.prepare_cached(
        "INSERT INTO events (organisation_id, project_id, issue_id, number, event_id, happened_at,
            received_at, release, environment, trace_id, span_id, payload)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
    )?
    .execute((
        event.organisation_id,
        event.project_id,
        issue.id,
        number,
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
    issue.hours.add(issue.last_seen_at, event.happened_at);
    main.prepare_cached(
        "UPDATE issues SET event_count = ?2, hours = ?3, last_event = ?4,
            first_event = CASE ?2 WHEN 1 THEN ?4 ELSE first_event END,
            left_at = CASE WHEN ?6 THEN last_seen_at ELSE left_at END,
            last_seen_at = max(last_seen_at, ?5)
        WHERE id = ?1",
    )?
    .execute((
        issue.id,
        number,
        issue.hours.stored(),
        row,
        event.happened_at.as_millisecond(),
        !issue.has_events,
    ))?;
    if event.happened_at < issue.first_seen_at {
        // SQLite writes the indexes of each column that is set, also if it stays the same.
        let sql = "UPDATE issues SET first_seen_at = ?2 WHERE id = ?1";
        let happened_at = event.happened_at.as_millisecond();
        main.prepare_cached(sql)?.execute((issue.id, happened_at))?;
    }
    let project = (event.organisation_id, event.project_id);
    let first_seen_at = (number > 1).then_some(issue.first_seen_at);
    summary::count(main, project, event.happened_at, first_seen_at)?;
    let mut add_tag = main.prepare_cached(
        "INSERT INTO event_tags (event, key, value, organisation_id) VALUES (?1, ?2, ?3, ?4)",
    )?;
    for (key, value) in &event.tags {
        add_tag.execute((row, key, value, event.organisation_id))?;
    }
    breakdown::count(main, event, issue.id)?;
    if let Some(environment) = &event.environment {
        add_environment(main, project, environment, event.received_at)?;
    }
    let seen = event.release.as_ref();
    let seen = seen
        .map(|name| releases::see(main, project, name))
        .transpose()?;
    let stored = Stored {
        project: event.project_id,
        issue: issue.id,
        row,
        arrival: (event.envelope, event.received_at),
        is_first: number == 1,
        seen: seen.as_ref(),
    };
    lifecycle::follow(main, &stored, now)?;
    rows.add(event.owner(issue.id), number, &event.words, &event.tags);
    Ok(())
}

/// The `kind` of the names of Environments in `event_names`, and the key of the Tag that each Event with one has.
pub const ENVIRONMENT: &str = "environment";

/// Keeps the name of an Environment for the filters, if the Project did not have it before, with the day on which an Event
/// that `arrived_at` brought it. Nothing is written for one that it had, unless that day is a new one.
pub(super) fn add_environment(
    main: &Transaction<'_>,
    (organisation, project): (i64, i64),
    name: &str,
    arrived_at: Timestamp,
) -> Result<(), storage::Error> {
    let day = Day::of(arrived_at).start_in_milliseconds();
    let mut find = main.prepare_cached(
        "SELECT id, seen_at FROM event_names WHERE project_id = ?1 AND kind = ?2 AND name = ?3",
    )?;
    let found = find
        .query_row((project, ENVIRONMENT, name), |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
        })
        .optional()?;
    match found {
        None => {
            main.prepare_cached(
                "INSERT INTO event_names (organisation_id, project_id, kind, name, seen_at)
                VALUES (?1, ?2, ?3, ?4, ?5)",
            )?
            .execute((organisation, project, ENVIRONMENT, name, day))?;
        }
        Some((id, seen_at)) if seen_at < day => {
            let sql = "UPDATE event_names SET seen_at = ?2 WHERE id = ?1";
            main.prepare_cached(sql)?.execute((id, day))?;
        }
        Some(_) => {}
    }
    Ok(())
}

/// What changes in an Issue with each Event.
struct Counted {
    id: i64,
    event_count: i64,
    /// Whether any of them is still there.
    has_events: bool,
    first_seen_at: Timestamp,
    last_seen_at: Timestamp,
    hours: Hours,
}

/// The Issue that the Event belongs to. If there is none yet, it is created, with no Events.
fn issue_of(
    main: &Transaction<'_>,
    event: &NewEvent,
    rows: &mut NewRows,
) -> Result<Counted, storage::Error> {
    let found = main
        .prepare_cached(
            "SELECT id, event_count, last_seen_at, hours,
                EXISTS (SELECT 1 FROM events WHERE issue_id = issues.id), first_seen_at
            FROM issues WHERE id = (
                SELECT issue_id FROM grouping_keys
                WHERE project_id = ?1 AND version = ?2 AND hash = ?3
            )",
        )?
        .query_row((event.project_id, grouping::VERSION, event.key), |row| {
            Ok(Counted {
                id: row.get(0)?,
                event_count: row.get(1)?,
                last_seen_at: timestamp(2, row.get(2)?)?,
                hours: Hours::from(row.get::<_, hours::Stored>(3)?),
                has_events: row.get(4)?,
                first_seen_at: timestamp(5, row.get(5)?)?,
            })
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
    rows.add_title(event.owner(issue), &event.title);
    Ok(Counted {
        id: issue,
        event_count: 0,
        has_events: false,
        first_seen_at: event.happened_at,
        last_seen_at: event.happened_at,
        hours: Hours::default(),
    })
}
