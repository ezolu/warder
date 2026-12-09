//! Copies files for a backup or a restore, says what each holds in the manifest, and keeps to the limits: the speed at
//! which the backup may write, and the free-space floor.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use data_encoding::HEXLOWER;
use jiff::Timestamp;
use rusqlite::{Connection, backup::StepResult};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::{runtime::Handle, sync::watch};

use super::Error;
use crate::{Clock, keeping::Disk};

/// The file in a backup that lists all others. It is written last, so a backup without it is not complete.
pub const MANIFEST: &str = "manifest.json";

/// What it says about the backup itself.
const FORMAT: u32 = 1;

/// How many pages of a database are copied at a time.
const PAGES_A_STEP: i32 = 256;

/// How much is copied of a file at a time, in bytes.
const CHUNK: usize = 1024 * 1024;

/// How often the free space is asked for, in bytes written.
const ASK_FOR_SPACE_EVERY: u64 = 16 * 1024 * 1024;

/// What a link to a file costs, counted as if it were written.
const A_LINK: u64 = 4096;

/// Every file in a backup, with what it must hold.
#[derive(Debug, Deserialize, Serialize)]
pub struct Manifest {
    pub format: u32,
    /// The version of Warder that took it.
    pub warder: String,
    /// As RFC 3339 says.
    pub taken_at: String,
    /// By their paths in the backup, with `/` between the parts.
    pub files: BTreeMap<String, Entry>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Entry {
    pub bytes: u64,
    pub sha256: String,
}

impl Manifest {
    pub fn read(backup: &Path) -> Result<Self, Error> {
        let path = backup.join(MANIFEST);
        let text = match fs::read(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(Error::Incomplete("it has no manifest".to_owned()));
            }
            Err(error) => return Err(file_error(&path)(error)),
        };
        let manifest: Self = serde_json::from_slice(&text)
            .map_err(|error| Error::Damaged(format!("its manifest cannot be read: {error}")))?;
        if manifest.format != FORMAT {
            return Err(Error::Incomplete(format!(
                "it was taken by Warder {}, which this version cannot restore",
                manifest.warder
            )));
        }
        Ok(manifest)
    }
}

/// How fast a backup may write, and when it has to stop.
#[derive(Clone)]
pub struct Limits {
    pub clock: Clock,
    /// In bytes a second, if there is a limit.
    pub speed: Option<u64>,
    pub disk: Arc<dyn Disk>,
    /// Less free space than this stops it.
    pub floor: u64,
    /// True once the server stops.
    pub stopping: watch::Receiver<bool>,
}

/// Copies into one directory, and remembers what it copied. Everything here blocks.
pub struct Copier {
    into: PathBuf,
    files: BTreeMap<String, Entry>,
    limits: Limits,
    runtime: Handle,
    /// When what was written so far would be done at the speed that is allowed.
    done_at: Option<Timestamp>,
    /// How much was written since the free space was last asked for.
    since_asked: u64,
    /// The directories that something was put in, which have to be synced once it is.
    touched: BTreeSet<PathBuf>,
}

impl Copier {
    /// Copies into `into`, which must exist. It has to run on a thread where it may block.
    pub fn new(into: PathBuf, limits: Limits) -> Result<Self, Error> {
        let mut copier = Self {
            into,
            files: BTreeMap::new(),
            limits,
            runtime: Handle::current(),
            done_at: None,
            since_asked: 0,
            touched: BTreeSet::new(),
        };
        copier.check_space()?;
        Ok(copier)
    }

    /// How many files it has copied, and how many bytes they hold.
    pub fn copied(&self) -> (usize, u64) {
        let bytes = self.files.values().map(|entry| entry.bytes).sum();
        (self.files.len(), bytes)
    }

    /// Copies the database that `source` holds, as it sees it, to `path` in the directory. The copy is one file, which
    /// SQLite checks before it is counted.
    pub fn database(&mut self, source: &Connection, path: &str) -> Result<(), Error> {
        let to = self.place(path)?;
        create(&to).map_err(file_error(&to))?;
        let mut copy = Connection::open(&to)?;
        // It is synced as a whole at the end.
        copy.pragma_update(None, "synchronous", "OFF")?;
        let page_size: i64 = source.pragma_query_value(None, "page_size", |row| row.get(0))?;
        let page_size = page_size.unsigned_abs();
        {
            let backup = rusqlite::backup::Backup::new(source, &mut copy)?;
            // Pages so far.
            let mut copied = 0;
            loop {
                let step = backup.step(PAGES_A_STEP)?;
                let progress = backup.progress();
                let now_copied =
                    u64::from((progress.pagecount - progress.remaining).unsigned_abs());
                self.wrote(page_size * now_copied.saturating_sub(copied))?;
                copied = now_copied;
                match step {
                    StepResult::Done => break,
                    StepResult::More => {}
                    // Nothing else writes to the copy, and the source is held in a read transaction.
                    _ => {
                        return Err(rusqlite::Error::SqliteFailure(
                            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                            Some(format!("{path} is locked")),
                        )
                        .into());
                    }
                }
            }
        }
        // One file, without a log beside it.
        copy.pragma_update(None, "journal_mode", "DELETE")?;
        check_database(&copy, path)?;
        copy.close().map_err(|(_, error)| error)?;
        File::open(&to)
            .and_then(|file| file.sync_all())
            .map_err(file_error(&to))?;
        let entry = hash(&to)?;
        self.files.insert(path.to_owned(), entry);
        Ok(())
    }

    /// Copies the file at `from` to `path` in the directory, or links it there if `link` and it is on the same disk.
    /// Only a file that never changes may be linked. If `expected` is given, the file must hold that, and it is damaged
    /// otherwise.
    pub fn file(
        &mut self,
        from: &Path,
        path: &str,
        link: bool,
        expected: Option<&Entry>,
    ) -> Result<(), Error> {
        let to = self.place(path)?;
        let linked = link && fs::hard_link(from, &to).is_ok();
        let entry = if linked {
            self.wrote(A_LINK)?;
            hash(&to)?
        } else {
            self.copy(from, &to)?
        };
        if let Some(expected) = expected
            && (expected.bytes != entry.bytes || expected.sha256 != entry.sha256)
        {
            return Err(Error::Damaged(format!("{path} does not hold what it did")));
        }
        self.files.insert(path.to_owned(), entry);
        Ok(())
    }

    /// Syncs what was copied, and writes the manifest. Returns how many files there are, and their bytes.
    pub fn finish(mut self, taken_at: Timestamp) -> Result<(usize, u64), Error> {
        self.sync_directories()?;
        let copied = self.copied();
        let manifest = Manifest {
            format: FORMAT,
            warder: env!("CARGO_PKG_VERSION").to_owned(),
            taken_at: taken_at.to_string(),
            files: self.files,
        };
        let path = self.into.join(MANIFEST);
        let json = serde_json::to_vec_pretty(&manifest).expect("it can be JSON");
        create(&path)
            .and_then(|mut file| {
                file.write_all(&json)?;
                file.sync_all()
            })
            .map_err(file_error(&path))?;
        sync_directory(&self.into)?;
        Ok(copied)
    }

    /// Syncs the directories that were created, so that what is in them stays after a power cut.
    pub fn sync_directories(&mut self) -> Result<(), Error> {
        for directory in std::mem::take(&mut self.touched) {
            sync_directory(&directory)?;
        }
        Ok(())
    }

    /// Where `path` goes, with the directories above it created.
    fn place(&mut self, path: &str) -> Result<PathBuf, Error> {
        let to = self.into.join(path);
        let parent = to.parent().expect("it is in the directory").to_owned();
        if self.touched.contains(&parent) {
            return Ok(to);
        }
        let mut missing = Vec::new();
        let mut directory = parent.as_path();
        while !directory.is_dir() {
            missing.push(directory.to_owned());
            directory = directory.parent().expect("the directory is there");
        }
        for directory in missing.into_iter().rev() {
            DirBuilder::new()
                .mode(0o700)
                .create(&directory)
                .map_err(file_error(&directory))?;
            let above = directory.parent().expect("it is in the directory");
            self.touched.insert(above.to_owned());
        }
        self.touched.insert(parent);
        Ok(to)
    }

    fn copy(&mut self, from: &Path, to: &Path) -> Result<Entry, Error> {
        let mut source = File::open(from).map_err(file_error(from))?;
        let mut copy = create(to).map_err(file_error(to))?;
        let mut hash = Sha256::new();
        let mut buffer = vec![0; CHUNK];
        let mut bytes = 0;
        loop {
            let read = source.read(&mut buffer).map_err(file_error(from))?;
            if read == 0 {
                break;
            }
            hash.update(&buffer[..read]);
            copy.write_all(&buffer[..read]).map_err(file_error(to))?;
            bytes += read as u64;
            self.wrote(read as u64)?;
        }
        copy.sync_all().map_err(file_error(to))?;
        Ok(Entry {
            bytes,
            sha256: HEXLOWER.encode(&hash.finalize()),
        })
    }

    /// Counts what was written, stops if the server stops or the disk gets too full, and waits if it writes too fast.
    fn wrote(&mut self, bytes: u64) -> Result<(), Error> {
        if *self.limits.stopping.borrow() {
            return Err(Error::Stopped);
        }
        self.since_asked += bytes;
        if self.since_asked >= ASK_FOR_SPACE_EVERY {
            self.check_space()?;
        }
        let Some(speed) = self.limits.speed else {
            return Ok(());
        };
        // When all that was written could have been at that speed. It may be up to a second ahead.
        let now = self.limits.clock.now();
        let takes = Duration::from_secs_f64(bytes as f64 / speed as f64);
        let done_at = self.done_at.map_or(now, |at| at.max(now)) + takes;
        self.done_at = Some(done_at);
        let wait_until = done_at - Duration::from_secs(1);
        if wait_until <= now {
            return Ok(());
        }
        let clock = self.limits.clock.clone();
        let mut stopping = self.limits.stopping.clone();
        self.runtime.block_on(async move {
            tokio::select! {
                () = clock.sleep_until(wait_until) => {}
                _ = stopping.wait_for(|is| *is) => {}
            }
        });
        match *self.limits.stopping.borrow() {
            true => Err(Error::Stopped),
            false => Ok(()),
        }
    }

    fn check_space(&mut self) -> Result<(), Error> {
        self.since_asked = 0;
        let available = self.limits.disk.available(&self.into);
        let available = available.map_err(file_error(&self.into))?;
        if available < self.limits.floor {
            return Err(Error::NoSpace {
                floor: self.limits.floor,
            });
        }
        Ok(())
    }
}

/// Fails unless SQLite finds the database whole.
pub fn check_database(database: &Connection, path: &str) -> Result<(), Error> {
    let found: String = database.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
    if found != "ok" {
        return Err(Error::Damaged(format!("{path} is damaged: {found}")));
    }
    Ok(())
}

/// What the file at `path` holds.
pub fn hash(path: &Path) -> Result<Entry, Error> {
    let mut file = File::open(path).map_err(file_error(path))?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; CHUNK];
    let mut bytes = 0;
    loop {
        let read = file.read(&mut buffer).map_err(file_error(path))?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
        bytes += read as u64;
    }
    Ok(Entry {
        bytes,
        sha256: HEXLOWER.encode(&hash.finalize()),
    })
}

/// Creates a file that only the user Warder runs as can read.
fn create(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

pub fn sync_directory(directory: &Path) -> Result<(), Error> {
    File::open(directory)
        .and_then(|opened| opened.sync_all())
        .map_err(file_error(directory))
}

pub fn file_error(path: &Path) -> impl FnOnce(io::Error) -> Error {
    let path = path.to_owned();
    |source| Error::File { path, source }
}
