//! The payload of each Event, in a gzip file under its Project's own directory (ADR 0007).

use std::{
    collections::BTreeSet,
    fs::{DirBuilder, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Arc,
};

use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use jiff::Timestamp;

use super::{Error, file_error};

/// Cloning it gives the same one. Everything here blocks.
#[derive(Clone)]
pub(crate) struct Payloads(Arc<Path>);

impl Payloads {
    pub(super) fn new(data_dir: &Path) -> Self {
        Self(data_dir.into())
    }

    /// Where the payload of an Event goes, from the data directory. Each day has a directory of its
    /// own, so that none grows forever. `event` must need no escaping.
    pub fn path(project: i64, received_at: Timestamp, event: &str) -> String {
        let day = received_at.strftime("%Y-%m-%d");
        format!("events/p{project}/{day}/{event}.json.gz")
    }

    /// Starts to write files. They are safely on disk once [`Saving::finish`] returns. One that is there already is replaced, as one can be that was
    /// left unfinished.
    pub fn save(&self) -> Saving<'_> {
        Saving {
            data_dir: &self.0,
            changed: BTreeSet::new(),
        }
    }

    pub fn read(&self, path: &str) -> Result<Vec<u8>, Error> {
        let path = self.0.join(path);
        let mut payload = Vec::new();
        File::open(&path)
            .and_then(|file| GzDecoder::new(file).read_to_end(&mut payload))
            .map_err(file_error(&path))?;
        Ok(payload)
    }
}

pub(crate) struct Saving<'a> {
    data_dir: &'a Path,
    /// The directories with something new in them, which is not safe until they are synced too.
    changed: BTreeSet<PathBuf>,
}

impl Saving<'_> {
    pub fn add(&mut self, path: &str, payload: &[u8]) -> Result<(), Error> {
        let path = self.data_dir.join(path);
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
            File::open(&directory)
                .and_then(|opened| opened.sync_all())
                .map_err(file_error(&directory))?;
        }
        Ok(())
    }

    /// Creates `directory` and those above it, as far as they are missing.
    fn create(&mut self, directory: &Path) -> Result<(), Error> {
        if directory.is_dir() {
            return Ok(());
        }
        let parent = directory.parent().expect("it is in the data directory");
        self.create(parent)?;
        self.changed.insert(parent.to_owned());
        DirBuilder::new()
            .mode(0o700)
            .create(directory)
            .map_err(file_error(directory))
    }
}
