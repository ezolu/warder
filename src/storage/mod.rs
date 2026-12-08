//! Everything Warder keeps, in SQLite files in one data directory.
//!
//! One thread, the writer, owns the only writable connection to each database and runs one piece
//! of work at a time. Readers have read-only connections of their own, so they neither wait for
//! the writer nor hold it up. Nothing here runs unless it is asked to.
//!
//! In every table, a time is a whole number of milliseconds since 1970 in a column whose name ends
//! in `_at`, and comes from the [`Clock`]: SQL never asks SQLite for the time.

mod migrations;
mod readers;
mod writer;

use std::{
    fs::{self, DirBuilder, File, OpenOptions, TryLockError},
    io,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Arc,
};

use rusqlite::{Connection, OpenFlags, Transaction};

use self::{
    readers::Readers,
    writer::{Writable, Writer},
};
use crate::Clock;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("database: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("{path}: {source}", path = path.display())]
    File { path: PathBuf, source: io::Error },
    #[error("the data directory {} is in use by another Warder", .0.display())]
    InUse(PathBuf),
    #[error("the database was last used by a newer version of Warder: it has the migration {0}")]
    UnknownMigration(String),
    #[error("storage is closed, because the server is stopping")]
    Closed,
}

/// The open data directory. Cloning it gives the same one.
#[derive(Clone)]
pub struct Storage(Arc<Inner>);

struct Inner {
    writer: Writer,
    main: Readers,
}

impl Storage {
    /// Opens the data directory, creates what is missing in it and runs the migrations that are
    /// due. One process at a time can have it open. This blocks.
    pub fn open(data_dir: &Path, clock: &Clock) -> Result<Self, Error> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(data_dir)
            .map_err(file_error(data_dir))?;
        let lock = lock(data_dir)?;

        let path = data_dir.join("warder.sqlite3");
        let mut main = open_writable(&path)?;
        migrations::run(&mut main, migrations::MAIN, clock)?;
        let readers = Readers::open(|| open_read_only(&path))?;
        let writer = Writer::start(Writable { main, _lock: lock }).map_err(file_error(data_dir))?;
        Ok(Self(Arc::new(Inner {
            writer,
            main: readers,
        })))
    }

    /// Runs `work` on the writer, in one transaction on the main database.
    ///
    /// If `work` returns `Ok`, its changes are safely on disk when this returns `Ok`. If it returns
    /// an error or panics, nothing is changed. Once queued, it runs even if the caller goes away.
    /// Everything else that writes waits for it, so anything slow is done before or after.
    pub async fn write<T, E>(
        &self,
        work: impl FnOnce(&Transaction<'_>) -> Result<T, E> + Send + 'static,
    ) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<Error> + Send + 'static,
    {
        self.write_then(work, |_| {}).await
    }

    /// Like [`Storage::write`], and once the changes are on disk, runs `then` with what `work`
    /// returned, before anything else is written.
    ///
    /// This is how something held in memory follows the database: in the same order, and even if
    /// the caller goes away. Everything else that writes waits for `then` too.
    pub async fn write_then<T, E>(
        &self,
        work: impl FnOnce(&Transaction<'_>) -> Result<T, E> + Send + 'static,
        then: impl FnOnce(&T) + Send + 'static,
    ) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<Error> + Send + 'static,
    {
        let in_transaction = |writable: &mut Writable| {
            let transaction = writable.main.transaction().map_err(Error::from)?;
            let value = work(&transaction)?;
            transaction.commit().map_err(Error::from)?;
            then(&value);
            Ok(value)
        };
        self.0.writer.run(in_transaction).await?
    }

    /// Runs `work` on a read-only connection to the main database. All its queries see the
    /// database as it was at the first of them, whatever the writer does meanwhile.
    pub async fn read<T, E>(
        &self,
        work: impl FnOnce(&Transaction<'_>) -> Result<T, E> + Send + 'static,
    ) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<Error> + Send + 'static,
    {
        let in_transaction = |connection: &mut Connection| {
            let transaction = connection.transaction().map_err(Error::from)?;
            work(&transaction)
        };
        self.0.main.run(in_transaction).await?
    }

    /// Finishes the writes already asked for, refuses any more, and closes every database. Then
    /// the data directory can be opened again.
    pub async fn close(&self) {
        // The readers first: the last connection to close tidies up, and must be able to write.
        self.0.main.close();
        self.0.writer.close().await;
    }
}

/// Takes the data directory for this process. The system lets go of it when the process ends,
/// however it ends.
fn lock(data_dir: &Path) -> Result<File, Error> {
    let path = data_dir.join("lock");
    let file = create_private(&path)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(Error::InUse(data_dir.to_owned())),
        Err(TryLockError::Error(source)) => Err(Error::File { path, source }),
    }
}

/// Opens a file that only the user Warder runs as can read, and creates it if it is missing.
fn create_private(path: &Path) -> Result<File, Error> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .map_err(file_error(path))
}

fn open_writable(path: &Path) -> Result<Connection, Error> {
    // SQLite gives the files it adds beside a database the mode of the database.
    if !fs::exists(path).map_err(file_error(path))? {
        create_private(path)?;
    }
    let connection = Connection::open(path)?;
    connection.pragma_update(None, "journal_mode", "WAL")?;
    // Each commit is on disk before it returns.
    connection.pragma_update(None, "synchronous", "FULL")?;
    connection.pragma_update(None, "foreign_keys", true)?;
    Ok(connection)
}

fn open_read_only(path: &Path) -> Result<Connection, Error> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    Ok(Connection::open_with_flags(path, flags)?)
}

fn file_error(path: &Path) -> impl FnOnce(io::Error) -> Error {
    let path = path.to_owned();
    |source| Error::File { path, source }
}

#[cfg(test)]
mod tests;
