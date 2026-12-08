//! The Backlog: what was accepted and is not processed yet, in a database of its own (ADR 0015).

use jiff::Timestamp;
use rusqlite::{Connection, Transaction};

use super::{Error, timestamp};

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

/// The envelopes to process next, the oldest first.
pub(super) fn next(backlog: &Transaction<'_>) -> Result<Vec<Waiting>, Error> {
    let mut query = backlog.prepare_cached(
        "SELECT id, organisation_id, project_id, received_at, event_id, items FROM envelopes
        ORDER BY id",
    )?;
    let mut rows = query.query([])?;
    let mut next = Vec::new();
    let mut bytes = 0;
    while next.len() < ENVELOPES_AT_ONCE
        && bytes < BYTES_AT_ONCE
        && let Some(row) = rows.next()?
    {
        let envelope = Envelope {
            organisation_id: row.get(1)?,
            project_id: row.get(2)?,
            received_at: timestamp(3, row.get(3)?)?,
            event_id: row.get(4)?,
            items: row.get(5)?,
        };
        bytes += envelope.items.len();
        next.push(Waiting {
            id: row.get(0)?,
            envelope,
        });
    }
    Ok(next)
}

pub(super) fn remove(backlog: &mut Connection, envelopes: &[i64]) -> Result<(), Error> {
    let transaction = backlog.transaction()?;
    {
        let mut delete = transaction.prepare_cached("DELETE FROM envelopes WHERE id = ?1")?;
        for id in envelopes {
            delete.execute([id])?;
        }
    }
    Ok(transaction.commit()?)
}
