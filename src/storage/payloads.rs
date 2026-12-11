//! The payload of each Event, in a gzip file under its Project's own directory (ADR 0007).

use std::{
    collections::{BTreeSet, HashSet},
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use jiff::Timestamp;

use super::{Day, Error, file_error, sync_directory};

/// Cloning it gives the same one. Everything here blocks.
#[derive(Clone)]
pub(crate) struct Payloads(Arc<Directories>);

struct Directories {
    data_dir: PathBuf,
    /// Those that are known to survive a power cut. One that is there may not be, if Warder was killed
    /// right after creating it.
    safe: Mutex<HashSet<PathBuf>>,
}

/// How many directories to remember. Each Project has a new one every day.
const REMEMBERED: usize = 1000;

impl Payloads {
    pub(super) fn new(data_dir: &Path) -> Self {
        Self(Arc::new(Directories {
            data_dir: data_dir.to_owned(),
            safe: Mutex::default(),
        }))
    }

    /// Where the payload of an Event goes, from the data directory. Each day has a directory of its
    /// own, so that none grows forever. `event` must need no escaping.
    pub fn path(project: i64, received_at: Timestamp, event: &str) -> String {
        let day = received_at.strftime("%Y-%m-%d");
        format!("events/p{project}/{day}/{event}.json.gz")
    }

    /// Starts to write files. They are safely on disk once [`Saving::finish`] returns. One that is there
    /// already is replaced, as it can be one that was left unfinished.
    pub fn save(&self) -> Saving<'_> {
        Saving {
            directories: &self.0,
            changed: BTreeSet::new(),
            used: BTreeSet::new(),
        }
    }

    pub fn read(&self, path: &str) -> Result<Vec<u8>, Error> {
        let path = self.0.data_dir.join(path);
        let mut payload = Vec::new();
        File::open(&path)
            .and_then(|file| GzDecoder::new(file).read_to_end(&mut payload))
            .map_err(file_error(&path))?;
        Ok(payload)
    }
}

impl Payloads {
    /// Deletes the payloads of `project`, a directory of a day at a time, and then its own directory.
    pub(super) fn delete_project(&self, project: i64) -> Result<(), Error> {
        let events = self.0.data_dir.join("events");
        let directory = events.join(format!("p{project}"));
        let days = match fs::read_dir(&directory) {
            Ok(days) => days,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(file_error(&directory)(error)),
        };
        for day in days {
            let day = day.map_err(file_error(&directory))?.path();
            let removed = match fs::symlink_metadata(&day) {
                Ok(found) if found.is_dir() => fs::remove_dir_all(&day),
                Ok(_) => fs::remove_file(&day),
                Err(error) => Err(error),
            };
            match removed {
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    return Err(file_error(&day)(error));
                }
                _ => {}
            }
        }
        fs::remove_dir(&directory).map_err(file_error(&directory))?;
        // So that it does not come back after a power cut, once nothing in the database leads to it any more.
        sync_directory(&events)?;
        self.0.safe().retain(|safe| !safe.starts_with(&directory));
        Ok(())
    }
}

impl Payloads {
    /// Deletes the payloads of `project` that arrived before `day`, a directory of a day at a time.
    pub(super) fn delete_days_before(&self, project: i64, day: Day) -> Result<(), Error> {
        let directory = self.0.data_dir.join("events").join(format!("p{project}"));
        let days = match fs::read_dir(&directory) {
            Ok(days) => days,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(file_error(&directory)(error)),
        };
        let mut deleted = Vec::new();
        for found in days {
            let found = found.map_err(file_error(&directory))?;
            let name = found.file_name();
            let Some(of) = name.to_str().and_then(|name| name.parse::<Day>().ok()) else {
                continue;
            };
            if of >= day {
                continue;
            }
            let path = found.path();
            match fs::remove_dir_all(&path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    return Err(file_error(&path)(error));
                }
                _ => deleted.push(path),
            }
        }
        if deleted.is_empty() {
            return Ok(());
        }
        sync_directory(&directory)?;
        self.0
            .safe()
            .retain(|safe| !deleted.iter().any(|it| safe.starts_with(it)));
        Ok(())
    }
}

pub(crate) struct Saving<'a> {
    directories: &'a Directories,
    /// The directories with something new in them, which is not safe until they are synced too.
    changed: BTreeSet<PathBuf>,
    /// Those that are safe after that.
    used: BTreeSet<PathBuf>,
}

impl Saving<'_> {
    pub fn add(&mut self, path: &str, payload: &[u8]) -> Result<(), Error> {
        let path = self.directories.data_dir.join(path);
        let directory = path.parent().expect("a payload is in a directory");
        self.create(directory)?;
        self.changed.insert(directory.to_owned());
        let write = || -> io::Result<()> {
            let file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&path)?;
            let mut encoder = GzEncoder::new(file, Compression::default());
            encoder.write_all(payload)?;
            encoder.finish()?.sync_all()
        };
        write().map_err(file_error(&path))
    }

    pub fn finish(self) -> Result<(), Error> {
        for directory in self.changed {
            sync_directory(&directory)?;
        }
        let mut safe = self.directories.safe();
        if safe.len() > REMEMBERED {
            safe.clear();
        }
        safe.extend(self.used);
        Ok(())
    }

    /// Creates `directory` and those above it, as far as they are missing.
    fn create(&mut self, directory: &Path) -> Result<(), Error> {
        let exists = directory.is_dir();
        let is_done = self.used.contains(directory)
            || directory == self.directories.data_dir
            || self.directories.safe().contains(directory);
        if exists && is_done {
            return Ok(());
        }
        let parent = directory.parent().expect("it is in the data directory");
        self.create(parent)?;
        self.changed.insert(parent.to_owned());
        self.used.insert(directory.to_owned());
        if exists {
            return Ok(());
        }
        DirBuilder::new()
            .mode(0o700)
            .create(directory)
            .map_err(file_error(directory))
    }
}

impl Directories {
    fn safe(&self) -> MutexGuard<'_, HashSet<PathBuf>> {
        self.safe.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
