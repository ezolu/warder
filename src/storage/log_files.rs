//! Logs, in one database for each Project and UTC day (ADR 0009). There can be thousands of these files,
//! so only a few are open at a time.

use std::{
    collections::VecDeque,
    fmt,
    fs::{self, DirBuilder, File},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    str::FromStr,
    sync::Arc,
};

use jiff::{Timestamp, civil::Date, tz::Offset};
use rusqlite::{Connection, Transaction};

use super::{Error, file_error, migrations, open_read_only, open_writable};

/// How many files the writer keeps open, each with up to [`WRITER_CACHE`] in memory. Opening one and
/// closing it again takes a few syncs to disk.
const OPEN_FILES: usize = 16;

/// How much of each file SQLite keeps in memory, in KB. The system keeps more, which costs the process
/// nothing.
const WRITER_CACHE: i64 = 256;
const READER_CACHE: i64 = 512;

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

    /// Creates the directory that they are in, if it is missing.
    fn create_directory(&self) -> Result<(), Error> {
        if self.0.is_dir() {
            return Ok(());
        }
        let data_dir = self.0.parent().expect("it is in the data directory");
        let create = || {
            DirBuilder::new().mode(0o700).create(&self.0)?;
            File::open(data_dir)?.sync_all()
        };
        create().map_err(file_error(&self.0))
    }

    fn path(&self, LogFile { project_id, day }: LogFile) -> PathBuf {
        self.0.join(format!("p{project_id}-d{day}.sqlite3"))
    }

    /// Runs `work` on a read-only connection to `file`, with the dictionary that is kept there. Returns
    /// `None` if there is no such file.
    pub fn read<T>(
        &self,
        file: LogFile,
        work: impl FnOnce(&Transaction<'_>, &[u8]) -> Result<T, Error>,
    ) -> Result<Option<T>, Error> {
        let path = self.path(file);
        if !fs::exists(&path).map_err(file_error(&path))? {
            return Ok(None);
        }
        let mut connection = open_read_only(&path)?;
        connection.pragma_update(None, "cache_size", -READER_CACHE)?;
        let transaction = connection.transaction()?;
        if version(&transaction)? == 0 {
            // The writer is just creating it.
            return Ok(None);
        }
        let sql = "SELECT dictionary FROM dictionary";
        let dictionary: Vec<u8> = transaction.query_row(sql, [], |row| row.get(0))?;
        work(&transaction, &dictionary).map(Some)
    }
}

/// The writer's connections to the files it wrote to last.
pub(super) struct OpenLogFiles {
    files: LogFiles,
    /// The latest at the end.
    open: VecDeque<(LogFile, Connection)>,
}

impl OpenLogFiles {
    pub fn new(files: LogFiles) -> Self {
        let open = VecDeque::new();
        Self { files, open }
    }

    /// The connection to `file`. If there is no such file, it is created and keeps `dictionary`.
    pub fn connect(&mut self, file: LogFile, dictionary: &[u8]) -> Result<&mut Connection, Error> {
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
