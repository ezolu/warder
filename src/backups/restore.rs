//! Restores a backup into a data directory on which no server runs, on the same server or another.
//!
//! Every file is checked against the manifest as it is copied, and every database by SQLite, before anything of the
//! data directory changes. The restored server starts with all Notifications muted, so that a copy alerts nobody.

use std::{
    fs,
    path::{Component, Path},
    sync::Arc,
};

use jiff::Timestamp;
use rusqlite::{Connection, OpenFlags, Transaction};
use tokio::{sync::watch, task::spawn_blocking};

use super::{
    Error,
    copying::{Copier, Limits, Manifest, check_database},
    finished,
};
use crate::{
    Clock,
    keeping::SystemDisk,
    storage::{self, Restoring, Storage},
};

/// What was restored.
#[derive(Debug)]
pub struct Restored {
    pub taken_at: Timestamp,
}

/// Restores the backup in the directory `backup` into `data_dir`, in the place of what is there. No server may run on
/// it. A backup that is damaged or incomplete is refused, and then nothing has changed.
pub async fn restore(backup: &Path, data_dir: &Path, clock: &Clock) -> Result<Restored, Error> {
    let manifest = Manifest::read(backup)?;
    for path in manifest.files.keys() {
        if !may_be_in_a_backup(path) {
            return Err(Error::Damaged(format!(
                "its manifest names a file that no backup has: {path}"
            )));
        }
    }
    for needed in ["warder.sqlite3", "backlog.sqlite3"] {
        if !manifest.files.contains_key(needed) {
            return Err(Error::Incomplete(format!("it has no {needed}")));
        }
    }
    let restoring = Restoring::start(data_dir).map_err(|error| match error {
        storage::Error::InUse(_) => Error::ServerRuns,
        error => error.into(),
    })?;
    let taken_at = manifest
        .taken_at
        .parse()
        .map_err(|error| Error::Damaged(format!("its manifest has no time: {error}")))?;
    match stage(backup, manifest, &restoring, clock).await {
        Ok(()) => {
            restoring.complete()?;
            Ok(Restored { taken_at })
        }
        Err(error) => {
            restoring.abandon();
            Err(error)
        }
    }
}

/// Copies the backup into the staging directory, checks it, and makes it ready to start.
async fn stage(
    backup: &Path,
    manifest: Manifest,
    restoring: &Restoring,
    clock: &Clock,
) -> Result<(), Error> {
    let staging = restoring.staging();
    let (backup, into) = (backup.to_owned(), staging.clone());
    let (_never, stopping) = watch::channel(false);
    let limits = Limits {
        clock: clock.clone(),
        speed: None,
        disk: Arc::new(SystemDisk),
        floor: 0,
        stopping,
    };
    let copying = spawn_blocking(move || {
        let mut copier = Copier::new(into.clone(), limits)?;
        for (path, entry) in &manifest.files {
            let from = backup.join(path);
            match fs::symlink_metadata(&from) {
                Ok(found) if found.is_file() => {}
                Ok(_) => return Err(Error::Damaged(format!("{path} is not a file"))),
                Err(_) => return Err(Error::Incomplete(format!("{path} is missing"))),
            }
            copier.file(&from, path, path.starts_with("events/"), Some(entry))?;
            if path.ends_with(".sqlite3") {
                let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
                let database = Connection::open_with_flags(into.join(path), flags)?;
                check_database(&database, path)?;
            }
        }
        copier.sync_directories()
    });
    finished(copying.await)??;

    // Brings it up to this version of Warder.
    let opening = {
        let (staging, clock) = (staging.clone(), clock.clone());
        spawn_blocking(move || Storage::open(&staging, &clock))
    };
    let storage = finished(opening.await)??;
    let now = clock.now().as_millisecond();
    let quiet = move |main: &Transaction<'_>| {
        main.execute(
            "UPDATE notifying SET muted_at = coalesce(muted_at, ?1)",
            [now],
        )?;
        // Those were of the server that it came from.
        main.execute("DELETE FROM backups", [])?;
        Ok::<_, storage::Error>(())
    };
    let written = storage.write(quiet).await;
    storage.close().await;
    written?;
    let lock = staging.join("lock");
    fs::remove_file(&lock).map_err(super::copying::file_error(&lock))?;
    Ok(())
}

/// Whether a backup can have a file at `path`, which comes from its manifest: the databases, files of Logs and
/// payloads, and nothing outside it.
fn may_be_in_a_backup(path: &str) -> bool {
    let parts: Vec<_> = Path::new(path).components().collect();
    if !parts
        .iter()
        .all(|part| matches!(part, Component::Normal(_)))
    {
        return false;
    }
    match path.split_once('/') {
        None => matches!(path, "warder.sqlite3" | "backlog.sqlite3"),
        Some(("logs", name)) => !name.contains('/') && name.ends_with(".sqlite3"),
        Some(("events", rest)) => rest.ends_with(".json.gz"),
        Some(_) => false,
    }
}
