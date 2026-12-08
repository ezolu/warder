//! The Backlog: what was accepted and is not processed yet, in a database of its own (ADR 0015).

use std::collections::{HashMap, VecDeque};

use jiff::Timestamp;
use rusqlite::{Connection, Transaction};

use super::{Error, timestamp};
use crate::room::{Room, Sender};

/// How much the Backlog holds at most, in bytes.
pub(super) const SIZE: usize = 256 * 1024 * 1024;

/// What an envelope takes on disk beside its items, in bytes, with some to spare.
const ROW: usize = 100;

/// How much is handed out to be processed at once. One envelope always is, whatever its size.
const ENVELOPES_AT_ONCE: usize = 32;
const BYTES_AT_ONCE: usize = 2 * 1024 * 1024;

/// What Warder keeps of an envelope that an SDK sent.
#[derive(Debug)]
pub(crate) struct Envelope {
    pub organisation_id: i64,
    pub project_id: i64,
    pub received_at: Timestamp,
    /// The id of the Event in it, if there is one.
    pub event_id: Option<[u8; 16]>,
    /// The items to process, as `ingest::envelope` frames them.
    pub items: Vec<u8>,
}

impl Envelope {
    /// How much room it takes in the Backlog.
    pub fn size(&self) -> usize {
        Self::size_with(self.items.len())
    }

    /// How much room one with so many bytes of items takes.
    pub fn size_with(items: usize) -> usize {
        ROW + items
    }
}

/// An envelope in the Backlog.
#[derive(Debug)]
pub(crate) struct Waiting {
    pub id: i64,
    pub envelope: Envelope,
}

/// Saves the envelopes in one transaction, so with one sync to disk.
pub(super) fn save<'a>(
    backlog: &mut Connection,
    envelopes: impl Iterator<Item = &'a Envelope>,
) -> Result<(), Error> {
    let transaction = backlog.transaction()?;
    {
        let mut insert = transaction.prepare_cached(
            "INSERT INTO envelopes (organisation_id, project_id, received_at, event_id, items)
            VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
        for envelope in envelopes {
            insert.execute((
                envelope.organisation_id,
                envelope.project_id,
                envelope.received_at.as_millisecond(),
                envelope.event_id,
                &envelope.items,
            ))?;
        }
    }
    Ok(transaction.commit()?)
}

/// Counts what waits already in `room`.
pub(super) fn count(backlog: &Connection, room: &Room) -> Result<(), Error> {
    let mut query = backlog.prepare(
        "SELECT organisation_id, project_id, sum(length(items) + ?1) FROM envelopes
        GROUP BY organisation_id, project_id",
    )?;
    let mut rows = query.query([Envelope::size_with(0) as i64])?;
    while let Some(row) = rows.next()? {
        let sender = Sender {
            organisation_id: row.get(0)?,
            project_id: row.get(1)?,
        };
        room.count(sender, bytes(row.get(2)?));
    }
    Ok(())
}

/// What SQLite says that something takes.
fn bytes(stored: i64) -> usize {
    usize::try_from(stored).unwrap_or_default()
}

/// Whose turn it is: Organisations take turns, and so do the Projects of each. Each turn is one
/// envelope.
#[derive(Debug, Default)]
pub(super) struct Turns {
    last_organisation: Option<i64>,
    /// The Project of each Organisation that had the last turn.
    last_projects: HashMap<i64, i64>,
}

/// An Organisation with envelopes to hand out.
struct Lane {
    organisation: i64,
    /// Its Projects with the last envelope that was handed out of each, the next one first.
    projects: Option<VecDeque<(i64, i64)>>,
}

/// The envelopes to process next: the oldest of each Project in turn. Those of one Project keep their
/// order.
pub(super) fn next(backlog: &Transaction<'_>, turns: &mut Turns) -> Result<Vec<Waiting>, Error> {
    let mut find_organisation = backlog
        .prepare_cached("SELECT min(organisation_id) FROM envelopes WHERE organisation_id > ?1")?;
    let organisations = after(turns.last_organisation, |last| {
        find_organisation.query_row([last], |row| row.get(0))
    })?;
    let mut lanes: VecDeque<_> = organisations
        .into_iter()
        .map(|organisation| Lane {
            organisation,
            projects: None,
        })
        .collect();
    let mut next = Vec::new();
    let mut bytes = 0;
    while next.len() < ENVELOPES_AT_ONCE
        && bytes < BYTES_AT_ONCE
        && let Some(mut lane) = lanes.pop_front()
    {
        // If it has no more, it is left out from now on.
        if let Some(waiting) = lane.next(backlog, turns)? {
            bytes += waiting.envelope.items.len();
            next.push(waiting);
            turns.last_organisation = Some(lane.organisation);
            lanes.push_back(lane);
        }
    }
    Ok(next)
}

impl Lane {
    fn next(
        &mut self,
        backlog: &Transaction<'_>,
        turns: &mut Turns,
    ) -> Result<Option<Waiting>, Error> {
        let organisation = self.organisation;
        let projects = match &mut self.projects {
            Some(projects) => projects,
            none => {
                let mut find_project = backlog.prepare_cached(
                    "SELECT min(project_id) FROM envelopes
                    WHERE organisation_id = ?1 AND project_id > ?2",
                )?;
                let last = turns.last_projects.get(&organisation).copied();
                let projects = after(last, |last| {
                    find_project.query_row([organisation, last], |row| row.get(0))
                })?;
                none.insert(projects.into_iter().map(|it| (it, i64::MIN)).collect())
            }
        };
        let mut find_envelope = backlog.prepare_cached(
            "SELECT id, received_at, event_id, items FROM envelopes
            WHERE organisation_id = ?1 AND project_id = ?2 AND id > ?3 ORDER BY id LIMIT 1",
        )?;
        while let Some((project, last)) = projects.pop_front() {
            let mut rows = find_envelope.query([organisation, project, last])?;
            if let Some(row) = rows.next()? {
                let id = row.get(0)?;
                projects.push_back((project, id));
                turns.last_projects.insert(organisation, project);
                let envelope = Envelope {
                    organisation_id: organisation,
                    project_id: project,
                    received_at: timestamp(1, row.get(1)?)?,
                    event_id: row.get(2)?,
                    items: row.get(3)?,
                };
                return Ok(Some(Waiting { id, envelope }));
            }
        }
        Ok(None)
    }
}

/// The ids after `last`, and then from the first one on up to `last`, as many as can have a turn at
/// once. `find` finds the lowest one above another.
fn after(
    last: Option<i64>,
    mut find: impl FnMut(i64) -> rusqlite::Result<Option<i64>>,
) -> Result<Vec<i64>, Error> {
    let last = last.unwrap_or(i64::MIN);
    let mut ids = Vec::new();
    for (mut from, to) in [(last, i64::MAX), (i64::MIN, last)] {
        while ids.len() < ENVELOPES_AT_ONCE
            && let Some(id) = find(from)?.filter(|id| *id <= to)
        {
            ids.push(id);
            from = id;
        }
    }
    Ok(ids)
}

/// Removes the envelopes, and then gives back their room.
pub(super) fn remove(
    backlog: &mut Connection,
    envelopes: &[i64],
    room: &Room,
) -> Result<(), Error> {
    let transaction = backlog.transaction()?;
    let mut removed = Vec::new();
    {
        let mut delete = transaction.prepare_cached(
            "DELETE FROM envelopes WHERE id = ?1
            RETURNING organisation_id, project_id, length(items)",
        )?;
        for id in envelopes {
            let mut rows = delete.query([id])?;
            while let Some(row) = rows.next()? {
                let sender = Sender {
                    organisation_id: row.get(0)?,
                    project_id: row.get(1)?,
                };
                removed.push((sender, Envelope::size_with(bytes(row.get(2)?))));
            }
        }
    }
    transaction.commit()?;
    for (sender, bytes) in removed {
        room.give_back(sender, bytes);
    }
    Ok(())
}
