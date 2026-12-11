//! Logs, in one database for each Project and UTC day (ADR 0009). There can be thousands of these files,
//! so only a few are open at a time.

use std::{
    collections::{BTreeMap, VecDeque},
    fmt,
    fs::{self, DirBuilder, File},
    io,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    str::FromStr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use jiff::{SignedDuration, Timestamp, civil::Date, tz::Offset};
use rusqlite::{Connection, ErrorCode, OpenFlags, Transaction};

use super::{Error, MAIN, file_error, migrations, open_read_only, open_writable, snapshot::Pins};
use crate::Clock;

/// How many files the writer keeps open, each with up to [`WRITER_CACHE`] in memory. Opening one and
/// closing it again takes a few syncs to disk.
const OPEN_FILES: usize = 16;

/// How much of each file SQLite keeps in memory, in KB. The system keeps more, which costs the process
/// nothing.
const WRITER_CACHE: i64 = 256;
const READER_CACHE: i64 = 512;

/// How many steps of a query SQLite takes before it asks again whether the time is up. They take well under
/// a millisecond.
const STEPS_BETWEEN_CHECKS: i32 = 1000;

const SECONDS_A_DAY: i64 = 24 * 60 * 60;

/// A UTC day, as the number of days since 1970. It is written as `2030-01-31`.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) struct Day(i64);

impl Day {
    pub fn of(time: Timestamp) -> Self {
        Self(time.as_second().div_euclid(SECONDS_A_DAY))
    }

    /// When it starts, in microseconds since 1970.
    pub fn start(self) -> i64 {
        self.0 * SECONDS_A_DAY * 1_000_000
    }

    /// The day so many days before.
    pub fn before(self, days: i64) -> Self {
        Self(self.0 - days)
    }

    /// When it starts, in milliseconds since 1970, as the main database has times.
    pub fn start_in_milliseconds(self) -> i64 {
        self.0 * SECONDS_A_DAY * 1000
    }

    /// When it starts.
    pub fn starts_at(self) -> Timestamp {
        Timestamp::from_second(self.0 * SECONDS_A_DAY).unwrap_or(Timestamp::MAX)
    }
}

impl fmt::Display for Day {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let start = Timestamp::from_second(self.0 * SECONDS_A_DAY).map_err(|_| fmt::Error)?;
        write!(formatter, "{}", start.strftime("%Y-%m-%d"))
    }
}

impl FromStr for Day {
    type Err = jiff::Error;

    fn from_str(text: &str) -> Result<Self, jiff::Error> {
        let date: Date = text.parse()?;
        let start = Offset::UTC.to_timestamp(date.at(0, 0, 0, 0))?;
        Ok(Self::of(start))
    }
}

/// Names the file with one day of a Project's Logs.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) struct LogFile {
    pub project_id: i64,
    pub day: Day,
}

/// Finds and reads the files. Cloning it gives the same one. Everything here blocks.
#[derive(Clone)]
pub(crate) struct LogFiles(Arc<Path>);

impl LogFiles {
    pub(super) fn new(data_dir: &Path) -> Self {
        Self(data_dir.join("logs").into())
    }

    fn data_dir(&self) -> &Path {
        self.0.parent().expect("it is in the data directory")
    }

    /// Creates the directory that they are in, if it is missing.
    fn create_directory(&self) -> Result<(), Error> {
        if self.0.is_dir() {
            return Ok(());
        }
        let data_dir = self.data_dir();
        let create = || {
            DirBuilder::new().mode(0o700).create(&self.0)?;
            File::open(data_dir)?.sync_all()
        };
        create().map_err(file_error(&self.0))
    }

    pub(super) fn path(&self, LogFile { project_id, day }: LogFile) -> PathBuf {
        self.0.join(format!("p{project_id}-d{day}.sqlite3"))
    }

    /// Runs `work` on a read-only connection to `file`, with the dictionary that is kept there. Returns
    /// `None` if there is no such file.
    pub fn read<T>(
        &self,
        file: LogFile,
        work: impl FnOnce(&Transaction<'_>, &[u8]) -> Result<T, Error>,
    ) -> Result<Option<T>, Error> {
        let Some(mut connection) = self.connect(file)? else {
            return Ok(None);
        };
        let transaction = connection.transaction()?;
        let dictionary = dictionary(&transaction)?;
        work(&transaction, &dictionary).map(Some)
    }

    /// A read-only connection to `file`, with the dictionary that is kept there, or `None` if there is no
    /// such file. Once `time` is up, every query on it fails, and [`TimeLimit::unless_up`] tells that from
    /// other errors.
    pub fn open(
        &self,
        file: LogFile,
        time: &TimeLimit,
    ) -> Result<Option<(Connection, Vec<u8>)>, Error> {
        let Some(mut connection) = self.connect(file)? else {
            return Ok(None);
        };
        time.limit(&mut connection)?;
        let dictionary = dictionary(&connection)?;
        Ok(Some((connection, dictionary)))
    }

    /// A read-only connection to the main database, for the counts that are kept there. Like
    /// [`LogFiles::open`], it ends with `time`. It is none of those that the pages and processing share, as
    /// many counts can take long.
    pub fn open_main(&self, time: &TimeLimit) -> Result<Connection, Error> {
        let mut connection = open_read_only(&self.data_dir().join(MAIN))?;
        connection.pragma_update(None, "cache_size", -READER_CACHE)?;
        time.limit(&mut connection)?;
        Ok(connection)
    }

    /// Deletes every file of `project`'s Logs, with what SQLite keeps beside each. Nothing may write to them any more.
    pub(super) fn delete_project(&self, project: i64) -> Result<(), Error> {
        let files = match fs::read_dir(&self.0) {
            Ok(files) => files,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(file_error(&self.0)(error)),
        };
        // `p1-d` is not the start of the files of Project 12.
        let start = format!("p{project}-d");
        for file in files {
            let file = file.map_err(file_error(&self.0))?;
            if !file.file_name().to_string_lossy().starts_with(&start) {
                continue;
            }
            let path = file.path();
            match fs::remove_file(&path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    return Err(file_error(&path)(error));
                }
                _ => {}
            }
        }
        // So that they do not come back after a power cut.
        File::open(&self.0)
            .and_then(|directory| directory.sync_all())
            .map_err(file_error(&self.0))
    }

    /// Every file of Logs that is on disk, with its size and that of what SQLite keeps beside it, in bytes.
    pub(super) fn on_disk(&self) -> Result<Vec<(LogFile, u64)>, Error> {
        let files = match fs::read_dir(&self.0) {
            Ok(files) => files,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(file_error(&self.0)(error)),
        };
        let mut found = BTreeMap::new();
        for file in files {
            let file = file.map_err(file_error(&self.0))?;
            let name = file.file_name();
            let Some(log_file) = name.to_str().and_then(named) else {
                continue;
            };
            let size = match file.metadata() {
                Ok(metadata) => metadata.len(),
                // It was deleted meanwhile.
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(file_error(&file.path())(error)),
            };
            *found.entry(log_file).or_default() += size;
        }
        Ok(found.into_iter().collect())
    }

    /// Deletes `file`, with what SQLite keeps beside it: the database first, so that what is left is never read as one.
    /// Nothing may have it open to write.
    pub(super) fn delete(&self, file: LogFile) -> Result<(), Error> {
        let path = self.path(file);
        for suffix in ["", "-wal", "-shm"] {
            let mut beside = path.clone().into_os_string();
            beside.push(suffix);
            let beside = PathBuf::from(beside);
            match fs::remove_file(&beside) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    return Err(file_error(&beside)(error));
                }
                _ => {}
            }
        }
        // So that it does not come back after a power cut.
        File::open(&self.0)
            .and_then(|directory| directory.sync_all())
            .map_err(file_error(&self.0))
    }

    /// Rolls back each file that Warder stopped writing to halfway, with SQLite's journal still beside it. That is
    /// left when it stops while it turns a new file to WAL. Until the file is rolled back, a read-only connection
    /// cannot read it, and processing, which reads its dictionary before the writer opens it, would fail on it
    /// every time. Nothing may have them open yet. This blocks.
    pub(super) fn roll_back_unfinished(&self) -> Result<(), Error> {
        let files = match fs::read_dir(&self.0) {
            Ok(files) => files,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(file_error(&self.0)(error)),
        };
        for file in files {
            let file = file.map_err(file_error(&self.0))?;
            let name = file.file_name();
            let Some(database) = name.to_str().and_then(|name| name.strip_suffix("-journal"))
            else {
                continue;
            };
            let path = self.0.join(database);
            if named(database).is_none() || !fs::exists(&path).map_err(file_error(&path))? {
                continue;
            }
            // The first read rolls it back, and takes the journal away.
            let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
            let rolled_back = Connection::open_with_flags(&path, flags)
                .and_then(|connection| version(&connection));
            if let Err(error) = rolled_back {
                // The rest of the Logs can do without it.
                tracing::error!(%error, file = %path.display(), "a day of Logs could not be rolled back");
            }
        }
        Ok(())
    }

    fn connect(&self, file: LogFile) -> Result<Option<Connection>, Error> {
        let path = self.path(file);
        if !fs::exists(&path).map_err(file_error(&path))? {
            return Ok(None);
        }
        let connection = open_read_only(&path)?;
        connection.pragma_update(None, "cache_size", -READER_CACHE)?;
        // Without a version, the writer is just creating it.
        Ok((version(&connection)? > 0).then_some(connection))
    }
}

/// The file that a name in the directory belongs to: `p1-d2030-01-31.sqlite3`, or what SQLite keeps beside it.
fn named(name: &str) -> Option<LogFile> {
    let rest = name.strip_prefix('p')?;
    let (project, rest) = rest.split_once("-d")?;
    let (day, suffix) = rest.split_once(".sqlite3")?;
    if !matches!(suffix, "" | "-wal" | "-shm") || !project.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    Some(LogFile {
        project_id: project.parse().ok()?,
        day: day.parse().ok()?,
    })
}

/// How long someone may read. Cloning it gives the same one.
#[derive(Clone)]
pub(crate) struct TimeLimit {
    clock: Clock,
    ends_at: Timestamp,
    /// Set when the time is up, and also when nobody waits for the result any more.
    is_up: Arc<AtomicBool>,
}

impl TimeLimit {
    /// It starts now, and somebody has to call [`TimeLimit::end`].
    pub(super) fn start(clock: &Clock, length: SignedDuration) -> Self {
        Self {
            clock: clock.clone(),
            ends_at: clock.now() + length,
            is_up: Arc::default(),
        }
    }

    pub(super) fn end(&self) {
        self.is_up.store(true, Ordering::Relaxed);
    }

    /// Makes every query on `connection` fail once the time is up.
    fn limit(&self, connection: &mut Connection) -> rusqlite::Result<()> {
        let is_up = self.is_up.clone();
        let is_up = move || is_up.load(Ordering::Relaxed);
        connection.progress_handler(STEPS_BETWEEN_CHECKS, Some(is_up))
    }

    pub(super) async fn passed(&self) {
        self.clock.sleep_until(self.ends_at).await;
    }

    pub fn is_up(&self) -> bool {
        self.is_up.load(Ordering::Relaxed)
    }

    /// How much is left.
    pub fn left(&self) -> SignedDuration {
        self.ends_at.duration_since(self.clock.now())
    }

    /// The result of a query, or `None` if it ended because the time is up.
    pub fn unless_up<T>(&self, result: Result<T, Error>) -> Result<Option<T>, Error> {
        match result {
            Err(Error::Sqlite(error))
                if self.is_up()
                    && error.sqlite_error_code() == Some(ErrorCode::OperationInterrupted) =>
            {
                Ok(None)
            }
            result => result.map(Some),
        }
    }
}

fn dictionary(file: &Connection) -> rusqlite::Result<Vec<u8>> {
    file.query_row("SELECT dictionary FROM dictionary", [], |row| row.get(0))
}

/// The writer's connections to the files it wrote to last.
pub(super) struct OpenLogFiles {
    files: LogFiles,
    /// The latest at the end.
    open: VecDeque<(LogFile, Connection)>,
    /// What a backup under way needs to see as it was before the writer writes to it.
    pins: Pins,
}

impl OpenLogFiles {
    pub fn new(files: LogFiles, pins: Pins) -> Self {
        let open = VecDeque::new();
        Self { files, open, pins }
    }

    /// Closes the connections to the files of `project`.
    pub fn close(&mut self, project: i64) {
        self.open.retain(|(file, _)| file.project_id != project);
    }

    /// Closes the connection to `file`, if there is one.
    pub fn close_file(&mut self, file: LogFile) {
        self.open.retain(|(open, _)| *open != file);
    }

    /// The connection to `file`. If there is no such file, it is created and keeps `dictionary`.
    pub fn connect(&mut self, file: LogFile, dictionary: &[u8]) -> Result<&mut Connection, Error> {
        self.pins.before_writing(file);
        let found = self.open.iter().position(|(open, _)| *open == file);
        let connection = match found.and_then(|position| self.open.remove(position)) {
            Some((_, connection)) => connection,
            None => {
                // Closed first, so that there are never more.
                while self.open.len() >= OPEN_FILES {
                    self.open.pop_front();
                }
                self.files.create_directory()?;
                let mut connection = open_writable(&self.files.path(file))?;
                connection.pragma_update(None, "cache_size", -WRITER_CACHE)?;
                prepare(&mut connection, dictionary)?;
                connection
            }
        };
        self.open.push_back((file, connection));
        let (_, connection) = self.open.back_mut().expect("it was just added");
        Ok(connection)
    }
}

/// How many migrations the file has.
fn version(file: &Connection) -> rusqlite::Result<u32> {
    file.pragma_query_value(None, "user_version", |row| row.get(0))
}

/// Brings a file up to this version of Warder, all at once, so that nobody ever reads half of it. How many
/// migrations it has is in its header: a table for them would take more room than the Logs of a quiet day.
fn prepare(file: &mut Connection, dictionary: &[u8]) -> Result<(), Error> {
    let version = version(file)?;
    let Some(missing) = migrations::LOGS.get(version as usize..) else {
        return Err(Error::UnknownMigration(format!(
            "{version} of a day of Logs"
        )));
    };
    if missing.is_empty() {
        return Ok(());
    }
    let transaction = file.transaction()?;
    for migration in missing {
        transaction.execute_batch(migration.sql)?;
    }
    if version == 0 {
        let sql = "INSERT INTO dictionary (dictionary) VALUES (?1)";
        transaction.execute(sql, [dictionary])?;
    }
    transaction.pragma_update(None, "user_version", migrations::LOGS.len() as u32)?;
    Ok(transaction.commit()?)
}
