//! Everything Warder keeps, in SQLite files in one data directory.
//!
//! One thread, the writer, owns the only writable connection to each database and runs one piece
//! of work at a time. Readers have read-only connections of their own, so they neither wait for
//! the writer nor hold it up. Nothing here runs unless it is asked to.
//!
//! There is the main database, and the Backlog, where accepted data waits until it is processed. Logs
//! are in databases of their own, one for each Project and day. None of them commit together. The
//! payloads of Events are files beside them.
//!
//! In every table, a time is a whole number of milliseconds since 1970 in a column whose name ends
//! in `_at`, and comes from the [`Clock`]: SQL never asks SQLite for the time.

mod backlog;
mod log_files;
mod migrations;
mod payloads;
mod progress;
mod readers;
mod repair;
mod restoring;
mod snapshot;
mod writer;

use std::{
    collections::BTreeSet,
    fs::{self, DirBuilder, File, OpenOptions, TryLockError},
    io,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    panic::resume_unwind,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use jiff::{SignedDuration, Timestamp};
use rusqlite::{
    Connection, ErrorCode, OpenFlags, Transaction, TransactionBehavior, hooks::Action, types::Type,
};
use tokio::{
    sync::{
        Notify, OwnedRwLockReadGuard, OwnedRwLockWriteGuard, OwnedSemaphorePermit, RwLock,
        Semaphore,
    },
    task::{JoinError, spawn_blocking},
};

pub(crate) use self::{
    backlog::{Envelope, Failed, Queue, SetAside, Waiting},
    log_files::{Day, LogFile, LogFiles, TimeLimit},
    payloads::Payloads,
    progress::Oldest,
    restoring::Restoring,
    snapshot::Snapshot,
    writer::EnvelopeRoom,
};
use self::{
    backlog::{Rooms, Turns, Updating},
    log_files::OpenLogFiles,
    progress::Progress,
    readers::Readers,
    snapshot::Pins,
    writer::{Writable, Writer},
};
use crate::{
    Clock,
    extension::tables as extension,
    listening::Listening,
    room::{Room, Sender, Sharing},
    usage::{self, Counts},
};

/// How long a write waits while another connection writes.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// How many reads of Logs run at the same time. The page of a search can need two.
const LOG_READS: usize = 4;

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
    #[error("Logs cannot be compressed or decompressed: {0}")]
    Compression(io::Error),
    #[error("the envelope in the Backlog is damaged: {0}")]
    DamagedEnvelope(rusqlite::Error),
    #[error("the Backlog could not be written, and the log says why")]
    NotSaved,
    #[error("storage is closed, because the server is stopping")]
    Closed,
    #[error(
        "{} holds other files than Warder's data. Give an empty directory or one that Warder has used",
        .0.display()
    )]
    NotWarders(PathBuf),
}

impl Error {
    /// Whether a file was read, but makes no sense. This stays so.
    pub(crate) fn is_damage(&self) -> bool {
        match self {
            Self::Sqlite(error) => matches!(
                error.sqlite_error_code(),
                None | Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
            ),
            Self::DamagedEnvelope(_) | Self::Compression(_) => true,
            _ => false,
        }
    }

    /// Whether it comes from what was to be stored, and would come again on a disk without fault. If not,
    /// it comes from the disk, or from a file there that cannot be used.
    pub(crate) fn is_of_the_data(&self) -> bool {
        match self {
            Self::Sqlite(error) => !matches!(
                error.sqlite_error_code(),
                Some(
                    ErrorCode::CannotOpen
                        | ErrorCode::DatabaseBusy
                        | ErrorCode::DatabaseCorrupt
                        | ErrorCode::DatabaseLocked
                        | ErrorCode::DiskFull
                        | ErrorCode::FileLockingProtocolFailed
                        | ErrorCode::NoLargeFileSupport
                        | ErrorCode::NotADatabase
                        | ErrorCode::OutOfMemory
                        | ErrorCode::PermissionDenied
                        | ErrorCode::ReadOnly
                        | ErrorCode::SystemIoFailure
                )
            ),
            Self::DamagedEnvelope(_) | Self::Compression(_) => true,
            Self::File { .. }
            | Self::InUse(_)
            | Self::UnknownMigration(_)
            | Self::NotSaved
            | Self::Closed
            | Self::NotWarders(_) => false,
        }
    }
}

/// The open data directory. Cloning it gives the same one.
#[derive(Clone)]
pub struct Storage(Arc<Inner>);

struct Inner {
    writer: Writer,
    main: Readers,
    backlog: Readers,
    payloads: Payloads,
    log_files: LogFiles,
    /// One permit for each read of Logs that may start.
    log_reads: Arc<Semaphore>,
    /// One permit, for the count of Log patterns that may run (ADR 0021).
    pattern_counts: Arc<Semaphore>,
    /// Holds a permit if something was saved in the Backlog since anyone last waited for it.
    arrived: Arc<Notify>,
    /// The same for an entry in the history of an Issue.
    history_written: Arc<Notify>,
    backlog_rooms: Rooms,
    listening: Listening,
    check_in_turns: Arc<Mutex<Turns>>,
    turns: Arc<Mutex<Turns>>,
    /// Read for each round of processing, from what it reads in the Backlog to what it stores.
    rounds: Arc<RwLock<()>>,
    progress: Progress,
    /// What was answered `200` for, which follows the Backlog.
    counts: Counts,
    /// What a backup under way still has to see of the files of Logs as they were.
    pins: Pins,
    /// Read while files are deleted, and written while a backup reads them.
    deleting: Arc<RwLock<()>>,
    data_dir: PathBuf,
}

/// The main database, in the data directory.
const MAIN: &str = "warder.sqlite3";

/// The Backlog, beside it.
const BACKLOG: &str = "backlog.sqlite3";

impl Storage {
    /// Whether `data_dir` is one that Warder has used.
    pub(crate) fn exists(data_dir: &Path) -> Result<bool, Error> {
        let path = data_dir.join(MAIN);
        fs::exists(&path).map_err(file_error(&path))
    }

    /// Opens the data directory, creates what is missing in it and runs the migrations that are
    /// due. One process at a time can have it open. This blocks.
    pub fn open(data_dir: &Path, clock: &Clock) -> Result<Self, Error> {
        Self::open_shared(data_dir, clock, Sharing::Projects)
    }

    /// The same, with the room of the Backlog shared by `sharing` (ADR 0014).
    pub(crate) fn open_shared(
        data_dir: &Path,
        clock: &Clock,
        sharing: Sharing,
    ) -> Result<Self, Error> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(data_dir)
            .map_err(file_error(data_dir))?;
        let lock = lock(data_dir)?;
        restoring::finish(data_dir)?;
        let log_files = LogFiles::new(data_dir);
        log_files.roll_back_unfinished()?;

        let path = data_dir.join(MAIN);
        let mut main = open_writable(&path)?;
        migrations::run(&mut main, migrations::MAIN, clock)?;
        extension::guard(&mut main)?;
        let history_written = Arc::new(Notify::new());
        tell_about_history(&mut main, history_written.clone())?;
        let main_readers = Readers::open(4, || {
            let mut reader = open_read_only(&path)?;
            extension::guard(&mut reader)?;
            Ok(reader)
        })?;
        let path = data_dir.join(BACKLOG);
        let backlog = repair::open(&path, clock)?;
        // Processing reads it one batch at a time, and the Operator's page reads what was set aside.
        let backlog_readers = Readers::open(2, || open_read_only(&path))?;
        let backlog_rooms = Rooms::new(sharing);
        let listening = Listening::new(clock.clone());
        backlog::count(&backlog, &backlog_rooms, &listening)?;
        let progress = Progress::new(&backlog, clock)?;
        let counts = Counts::load(&main, &backlog, clock.now())?;
        let updating = Updating::open(data_dir, &backlog)?;
        let pins = Pins::default();
        let writable = Writable {
            main,
            backlog,
            updating,
            logs: OpenLogFiles::new(log_files.clone(), pins.clone()),
            _lock: lock,
        };
        let arrived = Arc::new(Notify::new());
        let writer = Writer::start(writable, arrived.clone(), progress.clone(), counts.clone())
            .map_err(file_error(data_dir))?;
        Ok(Self(Arc::new(Inner {
            writer,
            main: main_readers,
            backlog: backlog_readers,
            payloads: Payloads::new(data_dir),
            log_files,
            log_reads: Arc::new(Semaphore::new(LOG_READS)),
            pattern_counts: Arc::new(Semaphore::new(1)),
            arrived,
            history_written,
            backlog_rooms,
            listening,
            check_in_turns: Arc::default(),
            turns: Arc::default(),
            rounds: Arc::default(),
            progress,
            counts,
            pins,
            deleting: Arc::default(),
            data_dir: data_dir.to_owned(),
        })))
    }

    /// The name of every table, index, trigger and view that the core has in the main database. This blocks.
    pub(crate) fn names_of_the_core(clock: &Clock) -> Result<Vec<String>, Error> {
        let mut database = Connection::open_in_memory()?;
        migrations::run(&mut database, migrations::MAIN, clock)?;
        let mut query = database.prepare("SELECT name FROM sqlite_schema")?;
        let names = query.query_map([], |row| row.get(0))?;
        Ok(names.collect::<Result<_, _>>()?)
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
        let in_transaction = |writable: &mut Writable| change(&mut writable.main, work, then);
        self.0.writer.run(in_transaction).await?
    }

    /// Like [`Storage::write_then`], and also gives `work` the id of the envelope that was saved last in the Backlog,
    /// whether it was processed since or not. Whatever arrives after `work` gets a higher one.
    pub(crate) async fn write_among_arrivals<T, E>(
        &self,
        work: impl FnOnce(&Transaction<'_>, i64) -> Result<T, E> + Send + 'static,
        then: impl FnOnce(&T) + Send + 'static,
    ) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<Error> + Send + 'static,
    {
        let in_transaction = |writable: &mut Writable| {
            let last = backlog::last(&writable.backlog)?;
            change(&mut writable.main, |main| work(main, last), then)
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

    /// Saves an envelope in the Backlog. Once this returns `Ok`, it is safely on disk.
    ///
    /// Everything that waits to be saved is saved in one transaction, with one sync. Once queued, it
    /// is saved even if the caller goes away. `room` is taken from [`Storage::backlog_room`] before.
    pub(crate) async fn accept(&self, envelope: Envelope, room: EnvelopeRoom) -> Result<(), Error> {
        self.0.writer.accept(envelope, room).await
    }

    /// The room for envelopes in a queue of the Backlog. What waits there since before a restart is counted.
    pub(crate) fn backlog_room(&self, queue: Queue) -> &Room {
        self.0.backlog_rooms.of(queue)
    }

    /// What may hold a Check-in and is not recorded yet, with what waits in the Backlog since before a restart.
    pub(crate) fn listening(&self) -> &Listening {
        &self.0.listening
    }

    /// Returns once something was saved in the Backlog; at once if that happened since the last
    /// call. Only processing may wait here, as only one is woken.
    pub(crate) async fn arrived(&self) {
        self.0.arrived.notified().await;
    }

    /// Returns once an entry was added to the history of an Issue, in whatever way; at once if that happened since the last
    /// call. Only one may wait here, as only one is woken. It is woken as the entry is committed, so what it then writes
    /// comes after that.
    pub(crate) async fn history_written(&self) {
        self.0.history_written.notified().await;
    }

    /// The envelopes in a queue of the Backlog to process next. Organisations take turns, and so do the Projects
    /// of each; those of one Project come in order. Those in `paused` are left out. They stay there until
    /// [`Storage::write_processed`], or until they are set aside.
    pub(crate) async fn waiting(
        &self,
        queue: Queue,
        paused: BTreeSet<Sender>,
    ) -> Result<Vec<Waiting>, Error> {
        let turns = match queue {
            Queue::CheckIns => self.0.check_in_turns.clone(),
            Queue::EventsAndLogs => self.0.turns.clone(),
        };
        let next = move |backlog: &mut Connection| {
            let mut turns = turns.lock().unwrap_or_else(PoisonError::into_inner);
            backlog::next(&backlog.transaction()?, queue, &mut turns, &paused)
        };
        self.0.backlog.run(next).await?
    }

    /// Like [`Storage::write_then`], for what came of processing the envelopes with the ids `processed`.
    /// Once the changes are on disk and `then` is done, the envelopes leave the Backlog and give back their room.
    ///
    /// If Warder stops in between, they are handed out again although `work` was done, so it must
    /// be safe to repeat.
    pub(crate) async fn write_processed<T, E>(
        &self,
        processed: Vec<i64>,
        work: impl FnOnce(&Transaction<'_>) -> Result<T, E> + Send + 'static,
        then: impl FnOnce(&T) + Send + 'static,
    ) -> Result<(), E>
    where
        T: 'static,
        E: From<Error> + Send + 'static,
    {
        let (rooms, listening) = (self.0.backlog_rooms.clone(), self.0.listening.clone());
        let (progress, counts) = (self.0.progress.clone(), self.0.counts.clone());
        let in_transactions = move |writable: &mut Writable| {
            let leaving = usage::leaving_of(&writable.backlog, &processed).map_err(Error::from)?;
            // Counted in the same transaction, so that it is counted once however often it is processed.
            let work = move |main: &Transaction<'_>| {
                let counted = usage::count(main, &leaving).map_err(Error::from)?;
                Ok::<_, E>((work(main)?, counted))
            };
            let then = move |(value, counted): &(T, Vec<usage::Leaving>)| {
                counts.counted(counted);
                then(value);
            };
            change(&mut writable.main, work, then)?;
            let backlog = &mut writable.backlog;
            let updating = &mut writable.updating;
            backlog::remove(backlog, &processed, (&rooms, &listening), updating)?;
            progress.left(backlog, &processed);
            Ok(())
        };
        self.0.writer.run(in_transactions).await?
    }

    /// The envelope that has waited longest in the Backlog, if any waits. This reads nothing.
    pub(crate) fn oldest_waiting(&self) -> Option<Oldest> {
        self.0.progress.oldest()
    }

    /// Since when processing has failed to store what waits because of the disk, if it does. This reads nothing.
    pub(crate) fn disk_fails_since(&self) -> Option<Timestamp> {
        self.0.progress.disk_fails_since()
    }

    /// How much the Backlog holds, and how much it may, in bytes: of Check-ins, and of the rest. This reads nothing.
    pub(crate) fn backlog_held(&self) -> [(usize, usize); 2] {
        [Queue::CheckIns, Queue::EventsAndLogs].map(|queue| self.backlog_room(queue).held())
    }

    /// What was set aside, and is still kept.
    pub(crate) async fn set_aside(&self) -> Result<SetAside, Error> {
        self.0
            .backlog
            .run(|backlog| backlog::set_aside(backlog))
            .await?
    }

    /// Whether anything was set aside, and is still kept.
    pub(crate) async fn has_set_aside(&self) -> Result<bool, Error> {
        self.0
            .backlog
            .run(|backlog| backlog::has_set_aside(backlog))
            .await?
    }

    /// Whether the Backlog was found damaged and replaced, and the damaged file is still kept beside it.
    pub(crate) async fn has_damaged_backlog(&self) -> Result<bool, Error> {
        let path = self.0.data_dir.join(repair::DAMAGED);
        finished(spawn_blocking(move || fs::exists(&path).map_err(file_error(&path))).await)
    }

    /// Processing says that storing failed because of the disk, or that it worked.
    pub(crate) fn disk_failed(&self, fails: bool) {
        self.0.progress.disk_failed(fails);
    }

    /// Processing holds this from the moment it reads envelopes in the Backlog until it has stored what was in them.
    pub(crate) async fn processing_round(&self) -> OwnedRwLockReadGuard<()> {
        self.0.rounds.clone().read_owned().await
    }

    /// Returns once the rounds of processing that are under way have ended. Those that start meanwhile wait for it.
    pub(crate) async fn after_processing_rounds(&self) {
        drop(self.0.rounds.write().await);
    }

    /// Deletes up to `most` of what `sender` sent from the Backlog, the envelopes that wait and those that were set aside,
    /// and gives back their room. Returns how many there were: fewer than `most` once none are left.
    pub(crate) async fn purge_backlog(&self, sender: Sender, most: usize) -> Result<usize, Error> {
        let (rooms, listening) = (self.0.backlog_rooms.clone(), self.0.listening.clone());
        let (progress, counts) = (self.0.progress.clone(), self.0.counts.clone());
        let purge = move |writable: &mut Writable| {
            // What was answered still counts for the Organisation.
            let backlog = &writable.backlog;
            let count = |main: &Transaction<'_>| usage::count_all_of(main, backlog, sender);
            change(
                &mut writable.main,
                |main| Ok::<_, Error>(count(main)?),
                |()| {},
            )?;
            counts.forget(sender.project_id);
            let (backlog, updating) = (&mut writable.backlog, &mut writable.updating);
            let purged = backlog::purge(backlog, sender, most, (&rooms, &listening), updating)?;
            progress.some_left(&writable.backlog);
            Ok(purged)
        };
        self.0.writer.run(purge).await?
    }

    /// Deletes the files of `project`: the payloads of its Events and its Logs. The writer only closes those that it has
    /// open, and the rest is done beside it. Nothing may write to them any more.
    pub(crate) async fn purge_files(&self, project: i64) -> Result<(), Error> {
        let _deleting = self.deleting().await;
        self.0
            .writer
            .run(move |writable: &mut Writable| writable.logs.close(project))
            .await?;
        let (payloads, log_files) = (self.0.payloads.clone(), self.0.log_files.clone());
        let deleting = spawn_blocking(move || {
            payloads.delete_project(project)?;
            log_files.delete_project(project)
        });
        finished(deleting.await)
    }

    /// Deletes the payloads of `project` that arrived before `day`, a directory of a day at a time. Those of an Event that
    /// was set aside, and has no row, go with them.
    pub(crate) async fn expire_payloads(&self, project: i64, day: Day) -> Result<(), Error> {
        let _deleting = self.deleting().await;
        let payloads = self.0.payloads.clone();
        let deleting = spawn_blocking(move || payloads.delete_days_before(project, day));
        finished(deleting.await)
    }

    /// Every file of Logs on disk, with its size in bytes and that of what SQLite keeps beside it.
    pub(crate) async fn log_files_on_disk(&self) -> Result<Vec<(LogFile, u64)>, Error> {
        let log_files = self.0.log_files.clone();
        finished(spawn_blocking(move || log_files.on_disk()).await)
    }

    /// Deletes `file`, with what SQLite keeps beside it. The writer does it, so that nothing is written to it meanwhile,
    /// and a batch of Logs for its day that comes later starts a new one.
    pub(crate) async fn delete_log_file(&self, file: LogFile) -> Result<(), Error> {
        let _deleting = self.deleting().await;
        let log_files = self.0.log_files.clone();
        let delete = move |writable: &mut Writable| {
            writable.logs.close_file(file);
            log_files.delete(file)
        };
        self.0.writer.run(delete).await?
    }

    /// Counts a try to process `envelope` that failed at `now`, for `reason`. After the third it is set
    /// aside, and gives back its room. A failure of the disk is no try.
    pub(crate) async fn count_failure(
        &self,
        envelope: i64,
        sender: Sender,
        reason: String,
        now: Timestamp,
    ) -> Result<Failed, Error> {
        let (rooms, listening) = (self.0.backlog_rooms.clone(), self.0.listening.clone());
        let (progress, counts) = (self.0.progress.clone(), self.0.counts.clone());
        let count = move |writable: &mut Writable| {
            let (main, backlog) = (&mut writable.main, &mut writable.backlog);
            // What was answered still counts once it is set aside. It is counted first, so that a crash in between
            // leaves it counted and waiting, which is processed later without being counted again.
            let count_it = |backlog: &Transaction<'_>| {
                let leaving = usage::leaving_of(backlog, &[envelope])?;
                let count = |main: &Transaction<'_>| Ok::<_, Error>(usage::count(main, &leaving)?);
                change(main, count, |counted| counts.counted(counted))?;
                Ok(())
            };
            let failed = (envelope, sender);
            let (rooms, updating) = ((&rooms, &listening), &mut writable.updating);
            let failed = (failed, count_it);
            let failed = backlog::count_failure(backlog, failed, (&reason, now), rooms, updating)?;
            if let Failed::SetAside(_) = failed {
                progress.left(backlog, &[envelope]);
            }
            Ok(failed)
        };
        self.0.writer.run(count).await?
    }

    /// Deletes the envelopes that were set aside 7 days before `now` or earlier. Returns when the next one
    /// is due, if there is any.
    pub(crate) async fn expire_set_aside(
        &self,
        now: Timestamp,
    ) -> Result<Option<Timestamp>, Error> {
        let expire = move |writable: &mut Writable| backlog::expire(&mut writable.backlog, now);
        self.0.writer.run(expire).await?
    }

    /// Runs `work` on the writer, in one transaction on `file`. If there is no such file, it is created
    /// and keeps `dictionary`.
    ///
    /// This comes before [`Storage::write_processed`], and does not commit together with it, so it must
    /// be safe to repeat.
    pub(crate) async fn write_logs<T: Send + 'static>(
        &self,
        file: LogFile,
        dictionary: Arc<[u8]>,
        work: impl FnOnce(&Transaction<'_>) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        let in_transaction = move |writable: &mut Writable| {
            let file = writable.logs.connect(file, &dictionary)?;
            let transaction = file.transaction()?;
            let value = work(&transaction)?;
            transaction.commit()?;
            Ok(value)
        };
        self.0.writer.run(in_transaction).await?
    }

    /// Runs `work`, which reads Logs for a person, on a thread where it may block. It never waits for the
    /// writer.
    pub(crate) async fn read_logs<T: Send + 'static>(
        &self,
        work: impl FnOnce(&LogFiles) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        let turn = self.log_turn().await?;
        let files = self.0.log_files.clone();
        let reading = spawn_blocking(move || {
            let _turn = turn;
            work(&files)
        });
        finished(reading.await)
    }

    /// Like [`Storage::read_logs`], for `work` that could go on for long. It must return what it has once its
    /// time is up, which is `length` after this is called, or when the caller goes away. Only then can someone
    /// else have the turn.
    pub(crate) async fn read_logs_for<T: Send + 'static>(
        &self,
        turn: LogTurn,
        length: SignedDuration,
        clock: &Clock,
        work: impl FnOnce(&LogFiles, &TimeLimit) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        struct EndWhenDropped(TimeLimit);
        impl Drop for EndWhenDropped {
            fn drop(&mut self) {
                self.0.end();
            }
        }

        let files = self.0.log_files.clone();
        let time = TimeLimit::start(clock, length);
        let _ended = EndWhenDropped(time.clone());
        let of_work = time.clone();
        let mut reading = spawn_blocking(move || {
            let _turn = turn;
            work(&files, &of_work)
        });
        tokio::select! {
            result = &mut reading => finished(result),
            () = time.passed() => {
                time.end();
                finished(reading.await)
            }
        }
    }

    /// Waits for a turn to read Logs. Whoever stops waiting leaves the queue.
    pub(crate) async fn log_turn(&self) -> Result<LogTurn, Error> {
        Ok(LogTurn {
            _read: permit(&self.0.log_reads).await?,
            _count: None,
        })
    }

    /// The same for a count of Log patterns, of which one runs at a time. While it waits for that, it is in
    /// nobody else's way.
    pub(crate) async fn pattern_count_turn(&self) -> Result<LogTurn, Error> {
        let count = permit(&self.0.pattern_counts).await?;
        Ok(LogTurn {
            _count: Some(count),
            ..self.log_turn().await?
        })
    }

    /// What was answered `200` for, in memory.
    pub(crate) fn counts(&self) -> &Counts {
        &self.0.counts
    }

    /// For processing, which reads the dictionaries.
    pub(crate) fn log_files(&self) -> &LogFiles {
        &self.0.log_files
    }

    pub(crate) fn payloads(&self) -> &Payloads {
        &self.0.payloads
    }

    /// Waits while a backup reads the files, and lets none start until the guard is dropped.
    async fn deleting(&self) -> OwnedRwLockReadGuard<()> {
        self.0.deleting.clone().read_owned().await
    }

    /// Holds every database as it is now, for a backup, and lets no file be deleted until the snapshot is dropped. The
    /// writer only starts the read transactions, and goes on at once.
    pub(crate) async fn snapshot(&self) -> Result<Snapshot, Error> {
        let no_deleting: OwnedRwLockWriteGuard<()> = self.0.deleting.clone().write_owned().await;
        let (data_dir, pins, log_files) = (
            self.0.data_dir.clone(),
            self.0.pins.clone(),
            self.0.log_files.clone(),
        );
        let hold = move |_: &mut Writable| {
            let main = open_read_only(&data_dir.join(MAIN))?;
            snapshot::hold_database(&main)?;
            let backlog = open_read_only(&data_dir.join(BACKLOG))?;
            snapshot::hold_database(&backlog)?;
            let files = log_files.on_disk()?.into_iter().map(|(file, _)| file);
            pins.start(log_files, files.collect());
            Ok::<_, Error>((main, backlog))
        };
        let (main, backlog) = self.0.writer.run(hold).await??;
        Ok(Snapshot::new(
            main,
            backlog,
            self.0.pins.clone(),
            no_deleting,
        ))
    }

    /// The directory that it is in.
    pub(crate) fn data_dir(&self) -> &Path {
        &self.0.data_dir
    }

    /// Finishes the writes already asked for, refuses any more, and closes every database. Then
    /// the data directory can be opened again.
    pub async fn close(&self) {
        // The readers first: the last connection to close tidies up, and must be able to write.
        self.0.main.close();
        self.0.backlog.close();
        self.0.pattern_counts.close();
        self.0.log_reads.close();
        self.0.writer.close().await;
    }
}

/// Runs `work` in one transaction, and then `then` with what it returned.
fn change<T, E: From<Error>>(
    main: &mut Connection,
    work: impl FnOnce(&Transaction<'_>) -> Result<T, E>,
    then: impl FnOnce(&T),
) -> Result<T, E> {
    let transaction = main.transaction().map_err(Error::from)?;
    let value = work(&transaction)?;
    transaction.commit().map_err(Error::from)?;
    then(&value);
    Ok(value)
}

/// Notifies `written` whenever a transaction on `main` that added to `issue_history` commits.
fn tell_about_history(main: &mut Connection, written: Arc<Notify>) -> Result<(), Error> {
    let has_added = Arc::new(AtomicBool::new(false));
    let adds = has_added.clone();
    main.update_hook(Some(move |action, _: &str, table: &str, _| {
        if action == Action::SQLITE_INSERT && table == "issue_history" {
            adds.store(true, Ordering::Relaxed);
        }
    }))?;
    let commits = has_added.clone();
    main.commit_hook(Some(move || {
        if commits.swap(false, Ordering::Relaxed) {
            written.notify_one();
        }
        // Lets it commit.
        false
    }))?;
    main.rollback_hook(Some(move || has_added.store(false, Ordering::Relaxed)))?;
    Ok(())
}

/// Lets its holder read Logs. Dropping it lets the next one in.
pub(crate) struct LogTurn {
    _read: OwnedSemaphorePermit,
    _count: Option<OwnedSemaphorePermit>,
}

async fn permit(semaphore: &Arc<Semaphore>) -> Result<OwnedSemaphorePermit, Error> {
    let permit = Arc::clone(semaphore).acquire_owned().await;
    permit.map_err(|_| Error::Closed)
}

/// What came of work on another thread. A panic there goes on here.
fn finished<T>(work: Result<Result<T, Error>, JoinError>) -> Result<T, Error> {
    match work {
        Ok(result) => result,
        Err(error) if error.is_panic() => resume_unwind(error.into_panic()),
        // The runtime is shutting down.
        Err(_) => Err(Error::Closed),
    }
}

/// The data directory, taken for this process until this is dropped.
struct Lock(File);

impl Drop for Lock {
    fn drop(&mut self) {
        // Closing the file is not enough: a process that is being started at this moment has a copy
        // of it, which would hold the lock until that process runs its program.
        let _ = self.0.unlock();
    }
}

/// Takes the data directory for this process. The system lets go of it when the process ends,
/// however it ends.
fn lock(data_dir: &Path) -> Result<Lock, Error> {
    let path = data_dir.join("lock");
    let file = create_private(&path)?;
    match file.try_lock() {
        Ok(()) => Ok(Lock(file)),
        Err(TryLockError::WouldBlock) => Err(Error::InUse(data_dir.to_owned())),
        Err(TryLockError::Error(source)) => Err(Error::File { path, source }),
    }
}

/// Waits until no process has the data directory, and leaves it to be taken. This blocks the thread.
pub fn wait_until_free(data_dir: &Path) -> Result<(), Error> {
    let path = data_dir.join("lock");
    let file = create_private(&path)?;
    file.lock().map_err(file_error(&path))?;
    file.unlock().map_err(file_error(&path))
}

/// The turn to take the data directory next, while one server hands it over to another (see `TURN`). The system lets
/// go of it when this is dropped or the process ends, however it ends.
pub struct Turn {
    _lock: Lock,
}

/// Who has the turn is the next to take the data directory. Without it, a server that handed the data directory over
/// could take it back before the server that it was handed to.
const TURN: &str = "turn";

impl Turn {
    /// Waits until it is this process's turn, and takes it. This blocks the thread.
    pub fn take(data_dir: &Path) -> Result<Self, Error> {
        let path = data_dir.join(TURN);
        let file = create_private(&path)?;
        file.lock().map_err(file_error(&path))?;
        Ok(Self { _lock: Lock(file) })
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
    let mut connection = Connection::open(path)?;
    // Another connection may write for a moment: a checkpoint, a backup, or someone with the sqlite3
    // shell. A transaction waits for it if it takes the lock as it begins. One that reads first and
    // then wants to write fails at once instead, whatever the timeout.
    connection.busy_timeout(BUSY_TIMEOUT)?;
    connection.set_transaction_behavior(TransactionBehavior::Immediate);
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

/// Reads a time that is stored in the column with the number `column`.
pub(crate) fn timestamp(column: usize, stored: i64) -> rusqlite::Result<Timestamp> {
    Timestamp::from_millisecond(stored).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(column, Type::Integer, error.into())
    })
}

/// Makes sure that what was created in `directory`, or renamed, is still there after a power cut.
fn sync_directory(directory: &Path) -> Result<(), Error> {
    File::open(directory)
        .and_then(|opened| opened.sync_all())
        .map_err(file_error(directory))
}

fn file_error(path: &Path) -> impl FnOnce(io::Error) -> Error {
    let path = path.to_owned();
    |source| Error::File { path, source }
}

#[cfg(test)]
mod tests;
