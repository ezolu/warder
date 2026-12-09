//! Puts what was restored from a backup in the place of what the data directory holds.
//!
//! What is restored is first made ready in a directory of its own in the data directory. Only once all of it is there
//! and safely on disk is it marked as ready, and moved into place one entry after the other. If that is cut off, the
//! next one to open the data directory finishes it, so that it never starts on half of each.

use std::{
    fs::{self, DirBuilder, File},
    io::ErrorKind,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

use super::{Error, Lock, file_error, lock, sync_directory};

/// What the data directory holds of Warder's state, which a restore replaces. Backups, the locks and the socket stay.
pub(crate) const STATE: [&str; 10] = [
    "warder.sqlite3",
    "warder.sqlite3-wal",
    "warder.sqlite3-shm",
    "backlog.sqlite3",
    "backlog.sqlite3-wal",
    "backlog.sqlite3-shm",
    "backlog.damaged",
    "backlog.repaired",
    "logs",
    "events",
];

/// Where the restored state is made ready.
const STAGING: &str = "restoring";

/// Says that what is in the staging directory is complete.
const READY: &str = "ready";

/// Says that the state it replaces is gone, so that what is moved into its place stays there.
const EMPTIED: &str = "emptied";

/// What may be in a data directory that has no main database, and so nothing to lose.
const IN_AN_EMPTY_ONE: [&str; 5] = ["backups", "lock", "socket", "turn", STAGING];

/// The data directory, taken for a restore.
pub(crate) struct Restoring {
    data_dir: PathBuf,
    /// Whether it was created for the restore.
    created: bool,
    _lock: Lock,
}

impl Restoring {
    /// Takes the data directory, if no server runs on it, and makes an empty staging directory in it. It is created if
    /// it is missing. One that holds anything else than Warder's is refused.
    pub fn start(data_dir: &Path) -> Result<Self, Error> {
        let created = !fs::exists(data_dir).map_err(file_error(data_dir))?;
        if !created {
            check_is_warders(data_dir)?;
        }
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(data_dir)
            .map_err(file_error(data_dir))?;
        let lock = lock(data_dir)?;
        finish(data_dir)?;
        let staging = data_dir.join(STAGING);
        DirBuilder::new()
            .mode(0o700)
            .create(&staging)
            .map_err(file_error(&staging))?;
        Ok(Self {
            data_dir: data_dir.to_owned(),
            created,
            _lock: lock,
        })
    }

    /// The data directory, which holds what the restored state replaces until it is complete.
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Where the restored state goes, by the same names as in the data directory.
    pub fn staging(&self) -> PathBuf {
        self.data_dir.join(STAGING)
    }

    /// Leaves the data directory as it was.
    pub fn abandon(self) {
        let _ = fs::remove_dir_all(self.staging());
        if self.created {
            let _ = fs::remove_file(self.data_dir.join("lock"));
            let _ = fs::remove_dir(&self.data_dir);
        }
    }

    /// Puts what is in the staging directory in the place of the state of the data directory. All of it must be on disk.
    pub fn complete(self) -> Result<(), Error> {
        let staging = self.staging();
        sync_directory(&staging)?;
        let ready = staging.join(READY);
        File::create(&ready)
            .and_then(|file| file.sync_all())
            .map_err(file_error(&ready))?;
        sync_directory(&staging)?;
        finish(&self.data_dir)
    }
}

/// Refuses a directory that holds something else than Warder's data, which a restore could destroy.
fn check_is_warders(data_dir: &Path) -> Result<(), Error> {
    if fs::exists(data_dir.join(STATE[0])).map_err(file_error(data_dir))? {
        return Ok(());
    }
    let entries = fs::read_dir(data_dir).map_err(file_error(data_dir))?;
    for entry in entries {
        let entry = entry.map_err(file_error(data_dir))?;
        let name = entry.file_name();
        if !IN_AN_EMPTY_ONE.iter().any(|it| name == *it) {
            return Err(Error::NotWarders(data_dir.to_owned()));
        }
    }
    Ok(())
}

/// Finishes a restore that was cut off once it was ready, or drops one that was cut off before. The data directory must
/// be taken.
pub(super) fn finish(data_dir: &Path) -> Result<(), Error> {
    let staging = data_dir.join(STAGING);
    match fs::exists(staging.join(READY)) {
        Ok(true) => {}
        Ok(false) => return remove_all(&staging),
        Err(error) => return Err(file_error(&staging)(error)),
    }
    let emptied = staging.join(EMPTIED);
    if !fs::exists(&emptied).map_err(file_error(&emptied))? {
        for name in STATE {
            remove_all(&data_dir.join(name))?;
        }
        sync_directory(data_dir)?;
        File::create(&emptied)
            .and_then(|file| file.sync_all())
            .map_err(file_error(&emptied))?;
        sync_directory(&staging)?;
    }
    for name in STATE {
        let from = staging.join(name);
        match fs::rename(&from, data_dir.join(name)) {
            Err(error) if error.kind() != ErrorKind::NotFound => {
                return Err(file_error(&from)(error));
            }
            _ => {}
        }
    }
    sync_directory(data_dir)?;
    remove_all(&staging)?;
    sync_directory(data_dir)
}

/// Removes a file, or a directory with all in it, if it is there.
fn remove_all(path: &Path) -> Result<(), Error> {
    let removed = match fs::symlink_metadata(path) {
        Ok(found) if found.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(error) => Err(error),
    };
    match removed {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(file_error(path)(error)),
        _ => Ok(()),
    }
}
