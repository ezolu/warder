//! The data directory as it was at one moment, for a backup, while Warder goes on writing.
//!
//! The databases and the files do not commit together (ADR 0015), so a backup has to see all of them as they were at
//! the same moment of the writer: then what is still in its Backlog is processed again after a restore, and what has
//! left it is in its main database and its files of Logs, as after a crash. SQLite gives each database such a moment
//! for as long as a read transaction lasts. The main database and the Backlog get theirs in one piece of the writer's
//! work. There can be thousands of files of Logs, so each gets its own only before the writer next writes to it, or
//! when the backup comes to it, whichever is first. Payloads are written before the rows that lead to them, so all of
//! those that the main database leads to are there when the backup reads them, as long as nothing deletes files in the
//! meantime: expiry and the Purge wait for the backup.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use rusqlite::Connection;
use tokio::sync::OwnedRwLockWriteGuard;

use super::{Error, LogFile, LogFiles, open_read_only};

/// Read transactions that hold each database as it was at the moment of the snapshot. Dropping it lets go of them, and
/// lets files be deleted again.
pub(crate) struct Snapshot {
    pub main: Connection,
    pub backlog: Connection,
    pins: Pins,
    _no_deleting: OwnedRwLockWriteGuard<()>,
}

impl Snapshot {
    pub(super) fn new(
        main: Connection,
        backlog: Connection,
        pins: Pins,
        no_deleting: OwnedRwLockWriteGuard<()>,
    ) -> Self {
        Self {
            main,
            backlog,
            pins,
            _no_deleting: no_deleting,
        }
    }

    /// The next file of Logs to copy, with a connection that holds it as it was, until there are no more. Those that the
    /// writer has written to since come first, so that it can let go of what it keeps for them.
    pub fn next_log_file(&self) -> Result<Option<(LogFile, Connection)>, Error> {
        let mut pinning = self.pins.lock();
        let Some(pinning) = pinning.as_mut() else {
            return Ok(None);
        };
        if let Some(error) = pinning.failed.take() {
            return Err(error);
        }
        if let Some(file) = pinning.pinned.keys().next().copied() {
            let connection = pinning.pinned.remove(&file).expect("it is there");
            return Ok(Some((file, connection)));
        }
        let Some(file) = pinning.pending.pop_first() else {
            return Ok(None);
        };
        // While the lock is held, so that the writer cannot write to it first.
        let connection = hold(&pinning.files, file)?;
        Ok(Some((file, connection)))
    }
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        *self.pins.lock() = None;
    }
}

/// What a backup under way still has to copy of the files of Logs. The writer and the backup share it.
#[derive(Clone, Default)]
pub(super) struct Pins(Arc<Mutex<Option<Pinning>>>);

pub(super) struct Pinning {
    files: LogFiles,
    /// Those that were there at the moment of the snapshot, and are not held yet.
    pending: BTreeSet<LogFile>,
    /// Those that are held as they were then.
    pinned: BTreeMap<LogFile, Connection>,
    /// Why one could not be held. Then the backup fails.
    failed: Option<Error>,
}

impl Pins {
    fn lock(&self) -> MutexGuard<'_, Option<Pinning>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// From now on, `files` are held as they are now before anything is written to them. The writer does this.
    pub fn start(&self, files: LogFiles, pending: BTreeSet<LogFile>) {
        *self.lock() = Some(Pinning {
            files,
            pending,
            pinned: BTreeMap::new(),
            failed: None,
        });
    }

    /// Holds `file` as it is now, if a backup under way still needs it so. The writer calls this before it writes to it.
    pub fn before_writing(&self, file: LogFile) {
        let mut pinning = self.lock();
        let Some(pinning) = pinning.as_mut() else {
            return;
        };
        if !pinning.pending.remove(&file) {
            return;
        }
        match hold(&pinning.files, file) {
            Ok(connection) => {
                pinning.pinned.insert(file, connection);
            }
            Err(error) => pinning.failed = Some(error),
        }
    }
}

/// A connection in a read transaction, which sees `file` as it is now, however it changes.
fn hold(files: &LogFiles, file: LogFile) -> Result<Connection, Error> {
    let connection = open_read_only(&files.path(file))?;
    hold_database(&connection)?;
    Ok(connection)
}

/// Starts a read transaction on `connection`, which lasts until it is closed. It sees the database as it is now.
pub(super) fn hold_database(connection: &Connection) -> Result<(), Error> {
    connection.execute_batch("BEGIN")?;
    // A transaction only takes its moment when it first reads.
    connection.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))?;
    Ok(())
}
