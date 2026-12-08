//! The payload of each Event, in a gzip file under its Project's own directory (ADR 0007).

use std::{
    collections::{BTreeSet, HashSet},
    fs::{DirBuilder, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use jiff::Timestamp;

use super::{Error, file_error, sync_directory};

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
