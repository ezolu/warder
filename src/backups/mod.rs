//! Backups of the data directory, and restoring one (ADRs 0002, 0003 and 0015).
//!
//! A backup is a directory with a copy of the main database, the Backlog, every file of Logs and the payloads of the
//! Events, all as they were at one moment of the writer (see [`Snapshot`]), and a manifest that says what each file
//! holds. Ingest goes on meanwhile. The databases are copied with SQLite's online backup, at a limited speed, so that
//! the writes of a backup leave the disk to ingest. The payload of an Event never changes once its row is there, so
//! those of the rows in the backup are linked when it is on the same disk, and take no room.
//!
//! The standalone server takes one every day into `backups` in the data directory, and keeps those of the last 30
//! days there. A backup is made in a directory of its own and gets its name only once all of it is on disk, so one
//! that fails, also for want of room, leaves the others as they were. The last outcome is in the main database, for
//! the Operator's Self-health.

mod copying;
mod restore;

use std::{
    fs::{self, DirBuilder},
    io,
    os::unix::fs::DirBuilderExt,
    panic::resume_unwind,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, Transaction};
use tokio::{
    sync::{Mutex as AsyncMutex, watch},
    task::{JoinError, JoinHandle, spawn_blocking},
};

use self::copying::{Copier, Limits, MANIFEST, file_error, sync_directory};
pub use self::restore::{Restore, restore};
use crate::{
    Clock,
    keeping::{Disk, Keeping},
    storage::{self, Storage, timestamp},
};

/// How long the daily backups are kept.
const KEPT_FOR: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// How often the server takes one by itself.
const EVERY: Duration = Duration::from_secs(24 * 60 * 60);

/// How soon after one failed the next is tried.
const AFTER_A_FAILURE: Duration = Duration::from_secs(60 * 60);

/// How long after its first start a server that never took one takes its first.
const FIRST_AFTER: Duration = Duration::from_secs(60 * 60);

/// The directory in the data directory where backups go unless told otherwise.
pub const DIRECTORY: &str = "backups";

/// How the names of backups begin: the time when they were taken.
const NAMED: &str = "%Y-%m-%dT%H-%M-%SZ";

/// What the Operator decides about backups when the server starts.
#[derive(Clone, Copy, Debug)]
pub struct Settings {
    /// Whether the server takes one every day by itself. Where something else takes them, such as ONCE, it does not.
    pub daily: bool,
    /// How many bytes a second a backup may write at most, if there is a limit.
    pub speed: Option<u64>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Storage(#[from] storage::Error),
    #[error("database: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("{}: {source}", path.display())]
    File { path: PathBuf, source: io::Error },
    #[error(
        "there is too little free space: the disk would go below the free-space floor of {} MB",
        floor / 1_000_000
    )]
    NoSpace { floor: u64 },
    #[error("the server stopped before it was finished")]
    Stopped,
    #[error("it is not a complete backup of Warder: {0}")]
    Incomplete(String),
    #[error("the backup is damaged: {0}")]
    Damaged(String),
    #[error(
        "a server runs on the data directory. Stop it first, and start it again once the backup is restored"
    )]
    ServerRuns,
}

/// What a backup is, once it is taken.
#[derive(Debug)]
pub struct Taken {
    pub path: PathBuf,
    pub files: usize,
    pub bytes: u64,
}

/// How the last backups went.
#[derive(Clone, Debug, Default)]
pub struct Status {
    pub succeeded_at: Option<Timestamp>,
    /// When one last failed, and why, if that was after the last that succeeded.
    pub failed: Option<(Timestamp, String)>,
}

/// What Self-health shows.
#[derive(Clone, Debug)]
pub struct Report {
    pub daily: bool,
    pub directory: PathBuf,
    pub status: Status,
}

/// Takes backups. Cloning it gives the same one.
#[derive(Clone)]
pub struct Backups(Arc<Inner>);

struct Inner {
    storage: Storage,
    clock: Clock,
    keeping: Keeping,
    disk: Arc<dyn Disk>,
    settings: Settings,
    status: Mutex<Status>,
    /// Held while one is taken, so that there is one at a time.
    one_at_a_time: AsyncMutex<()>,
    /// True once the server stops.
    stopping: watch::Sender<bool>,
}

impl Backups {
    /// Reads how the last ones went.
    pub async fn load(
        storage: Storage,
        clock: Clock,
        keeping: Keeping,
        disk: Arc<dyn Disk>,
        settings: Settings,
    ) -> Result<Self, storage::Error> {
        let read = |main: &Transaction<'_>| {
            let sql = "SELECT succeeded_at, failed_at, failure FROM backups";
            let found = main
                .query_row(sql, [], |row| {
                    let succeeded_at = row.get::<_, Option<i64>>(0)?;
                    let succeeded_at = succeeded_at.map(|at| timestamp(0, at)).transpose()?;
                    let failed_at = row.get::<_, Option<i64>>(1)?;
                    let failed_at = failed_at.map(|at| timestamp(1, at)).transpose()?;
                    let failure: Option<String> = row.get(2)?;
                    Ok(Status {
                        succeeded_at,
                        failed: failed_at.zip(failure),
                    })
                })
                .optional()?;
            Ok::<_, storage::Error>(found.unwrap_or_default())
        };
        let status = storage.read(read).await?;
        Ok(Self(Arc::new(Inner {
            storage,
            clock,
            keeping,
            disk,
            settings,
            status: Mutex::new(status),
            one_at_a_time: AsyncMutex::new(()),
            stopping: watch::Sender::new(false),
        })))
    }

    /// Where backups go unless told otherwise.
    pub fn directory(&self) -> PathBuf {
        self.0.storage.data_dir().join(DIRECTORY)
    }

    /// What Self-health shows. This reads nothing.
    pub fn report(&self) -> Report {
        Report {
            daily: self.0.settings.daily,
            directory: self.directory(),
            status: self.status(),
        }
    }

    fn status(&self) -> Status {
        self.0
            .status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Takes a backup into a new directory in `into`, or in the data directory's own if there is none, while the server
    /// goes on. Those in the data directory's own that are older than 30 days go then. One that fails leaves nothing
    /// behind, and both are told to the Operator.
    pub async fn take(&self, into: Option<PathBuf>) -> Result<Taken, Error> {
        let _one = self.0.one_at_a_time.lock().await;
        let is_own = into.is_none();
        let into = into.unwrap_or_else(|| self.directory());
        let result = self.take_into(&into).await;
        let now = self.0.clock.now();
        match &result {
            Ok(taken) => {
                tracing::info!(path = %taken.path.display(), files = taken.files, bytes = taken.bytes, "took a backup");
                if is_own && let Err(error) = self.prune(into.clone(), now).await {
                    tracing::error!(%error, "old backups could not be deleted");
                }
            }
            Err(error) => tracing::error!(%error, "a backup failed"),
        }
        let failure = result.as_ref().err().map(ToString::to_string);
        if let Err(error) = self.record(now, failure).await {
            tracing::error!(%error, "how the backup went could not be saved");
        }
        result
    }

    async fn take_into(&self, into: &Path) -> Result<Taken, Error> {
        let created = DirBuilder::new().recursive(true).mode(0o700).create(into);
        created.map_err(file_error(into))?;
        let taken_at = self.0.clock.now();
        let name = free_name(into, taken_at)?;
        let partial = into.join(format!(".{name}.partial"));
        let limits = Limits {
            clock: self.0.clock.clone(),
            speed: self.0.settings.speed,
            disk: self.0.disk.clone(),
            floor: self.0.keeping.settings().free_space_floor,
            stopping: self.0.stopping.subscribe(),
        };
        let path = into.join(&name);
        let snapshot = self.0.storage.snapshot().await?;
        let data_dir = self.0.storage.data_dir().to_owned();
        let (into, final_path) = (into.to_owned(), path.clone());
        let copying = spawn_blocking(move || {
            // One that was cut off by a crash, or by a server that was killed.
            remove_partial(&into)?;
            DirBuilder::new()
                .mode(0o700)
                .create(&partial)
                .map_err(file_error(&partial))?;
            let copied = (|| -> Result<_, Error> {
                let mut copier = Copier::new(partial.clone(), limits)?;
                copier.database(&snapshot.backlog, "backlog.sqlite3")?;
                copier.database(&snapshot.main, "warder.sqlite3")?;
                while let Some((file, connection)) = snapshot.next_log_file()? {
                    let path = format!("logs/p{}-d{}.sqlite3", file.project_id, file.day);
                    copier.database(&connection, &path)?;
                }
                copy_payloads(&mut copier, &snapshot.main, &data_dir)?;
                drop(snapshot);
                let copied = copier.finish(taken_at)?;
                fs::rename(&partial, &final_path).map_err(file_error(&final_path))?;
                sync_directory(&into)?;
                Ok(copied)
            })();
            if copied.is_err() {
                let _ = fs::remove_dir_all(&partial);
            }
            copied
        });
        let (files, bytes) = finished(copying.await)??;
        Ok(Taken { path, files, bytes })
    }

    /// Saves how the backup at `now` went.
    async fn record(&self, now: Timestamp, failure: Option<String>) -> Result<(), storage::Error> {
        let at = now.as_millisecond();
        let saved = failure.clone();
        let save = move |main: &Transaction<'_>| {
            match &saved {
                None => main.execute(
                    "INSERT INTO backups (id, succeeded_at) VALUES (1, ?1)
                    ON CONFLICT DO UPDATE SET succeeded_at = excluded.succeeded_at, failed_at = NULL, failure = NULL",
                    [at],
                )?,
                Some(failure) => main.execute(
                    "INSERT INTO backups (id, failed_at, failure) VALUES (1, ?1, ?2)
                    ON CONFLICT DO UPDATE SET failed_at = excluded.failed_at, failure = excluded.failure",
                    (at, failure),
                )?,
            };
            Ok::<_, storage::Error>(())
        };
        let status = self.0.clone();
        let follow = move |(): &()| {
            let mut status = status.status.lock().unwrap_or_else(PoisonError::into_inner);
            match failure {
                None => {
                    status.succeeded_at = Some(now);
                    status.failed = None;
                }
                Some(failure) => status.failed = Some((now, failure)),
            }
        };
        self.0.storage.write_then(save, follow).await
    }

    /// Deletes the backups in `directory` that were taken more than 30 days before `now`.
    async fn prune(&self, directory: PathBuf, now: Timestamp) -> Result<(), Error> {
        let pruning = spawn_blocking(move || {
            let entries = fs::read_dir(&directory).map_err(file_error(&directory))?;
            for entry in entries {
                let entry = entry.map_err(file_error(&directory))?;
                let name = entry.file_name();
                let Some(taken_at) = name.to_str().and_then(taken_at) else {
                    continue;
                };
                let path = entry.path();
                if now <= taken_at + KEPT_FOR || !path.join(MANIFEST).is_file() {
                    continue;
                }
                fs::remove_dir_all(&path).map_err(file_error(&path))?;
                tracing::info!(path = %path.display(), "deleted a backup older than 30 days");
            }
            Ok(())
        });
        finished(pruning.await)?
    }

    /// Takes one every day, until the server stops.
    pub fn start_daily(&self) -> Option<Daily> {
        if !self.0.settings.daily {
            return None;
        }
        let backups = self.clone();
        let first = self.0.clock.now() + FIRST_AFTER;
        let task = tokio::spawn(async move {
            let mut stopping = backups.0.stopping.subscribe();
            loop {
                let due = backups.status().next_due().unwrap_or(first);
                tokio::select! {
                    biased;
                    _ = stopping.wait_for(|is| *is) => return,
                    () = backups.0.clock.sleep_for_upkeep_until(due) => {}
                }
                // Its outcome is logged and saved.
                let _ = backups.take(None).await;
            }
        });
        Some(Daily(task))
    }

    /// Ends the backup under way, which leaves nothing behind, and takes no more. Returns once it has ended.
    pub async fn stop(&self) {
        self.0.stopping.send_replace(true);
        drop(self.0.one_at_a_time.lock().await);
    }
}

impl Status {
    /// When the next daily one is due, if one was ever tried.
    fn next_due(&self) -> Option<Timestamp> {
        let after_success = self.succeeded_at.map(|at| at + EVERY);
        let after_failure = self.failed.as_ref().map(|(at, _)| *at + AFTER_A_FAILURE);
        after_failure.or(after_success)
    }
}

/// The task that takes the daily backups.
pub struct Daily(JoinHandle<()>);

impl Daily {
    /// Waits until it has ended, once [`Backups::stop`] was called.
    pub async fn stopped(self) {
        let _ = self.0.await;
    }
}

/// When a backup with this name was taken, if it is the name of one.
fn taken_at(name: &str) -> Option<Timestamp> {
    let (time, zone) = (name.get(..19)?, name.get(19..20)?);
    let time = jiff::fmt::strtime::parse("%Y-%m-%dT%H-%M-%S", time).ok()?;
    let time = jiff::tz::Offset::UTC
        .to_timestamp(time.to_datetime().ok()?)
        .ok()?;
    (zone == "Z").then_some(time)
}

/// A name for a backup taken at `time` that no other in `into` has.
fn free_name(into: &Path, time: Timestamp) -> Result<String, Error> {
    let name = time.strftime(NAMED).to_string();
    for number in 1.. {
        let free = match number {
            1 => name.clone(),
            _ => format!("{name}-{number}"),
        };
        let path = into.join(&free);
        if !fs::exists(&path).map_err(file_error(&path))? {
            return Ok(free);
        }
    }
    unreachable!()
}

/// Removes what backups that were cut off left in `into`.
fn remove_partial(into: &Path) -> Result<(), Error> {
    for entry in fs::read_dir(into).map_err(file_error(into))? {
        let entry = entry.map_err(file_error(into))?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') && name.ends_with(".partial") {
            let path = entry.path();
            fs::remove_dir_all(&path).map_err(file_error(&path))?;
        }
    }
    Ok(())
}

/// Links or copies the payloads of the Events that `main` holds. Each was written before its row, and is never written
/// again once that is there, so it does not change while the backup reads it, or later in the backup.
fn copy_payloads(copier: &mut Copier, main: &Connection, data_dir: &Path) -> Result<(), Error> {
    let mut query = main.prepare("SELECT payload FROM events")?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let path: String = row.get(0)?;
        let from = data_dir.join(&path);
        // Like a page, a backup can do without one that a disk lost.
        if !fs::exists(&from).map_err(file_error(&from))? {
            tracing::warn!(
                path,
                "the payload of an Event is missing, and is not in the backup"
            );
            continue;
        }
        copier.file(&from, &path, true, None)?;
    }
    copier.sync_directories()
}

/// What came of work on another thread. A panic there goes on here.
fn finished<T>(work: Result<T, JoinError>) -> Result<T, Error> {
    match work {
        Ok(value) => Ok(value),
        Err(error) if error.is_panic() => resume_unwind(error.into_panic()),
        // The runtime is shutting down.
        Err(_) => Err(Error::Stopped),
    }
}
