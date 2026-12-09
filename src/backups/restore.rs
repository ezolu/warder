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
    storage::{self, Storage},
};

/// What was restored.
#[derive(Debug)]
pub struct Restored {
    pub taken_at: Timestamp,
    /// After an update, how many envelopes were taken over from the Backlog that was replaced, or why they could not.
    pub taken_over: Option<Result<usize, String>>,
}

/// Why a backup is restored.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Restore {
    /// The Operator restores it, on this server or another, which may then be a copy of the one in use.
    Copy,
    /// An update failed, and goes back to the backup that it took before. It is the same server, which alerts as
    /// before, and it takes over all that was answered after the backup.
    AfterUpdate,
}

/// Restores the backup in the directory `backup` into `data_dir`, in the place of what is there. No server may run on
/// it. A backup that is damaged or incomplete is refused, and then nothing has changed.
pub async fn restore(
    backup: &Path,
    data_dir: &Path,
    clock: &Clock,
    why: Restore,
) -> Result<Restored, Error> {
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
    let restoring = storage::Restoring::start(data_dir).map_err(|error| match error {
        storage::Error::InUse(_) => Error::ServerRuns,
        error => error.into(),
    })?;
    let taken_at = manifest
        .taken_at
        .parse()
        .map_err(|error| Error::Damaged(format!("its manifest has no time: {error}")))?;
    match stage(backup, manifest, &restoring, clock, why).await {
        Ok(taken_over) => {
            restoring.complete()?;
            Ok(Restored {
                taken_at,
                taken_over,
            })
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
    restoring: &storage::Restoring,
    clock: &Clock,
    why: Restore,
) -> Result<Option<Result<usize, String>>, Error> {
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

    let taken_over = match why {
        Restore::Copy => None,
        Restore::AfterUpdate => {
            let (into, from) = (staging.clone(), restoring.data_dir().to_owned());
            let taking = spawn_blocking(move || take_over(&into, &from));
            let taken = finished(taking.await)?;
            if let Err(error) = &taken {
                tracing::error!(%error, "what arrived after the backup could not be taken over");
            }
            Some(taken.map_err(|error| error.to_string()))
        }
    };

    // Brings it up to this version of Warder.
    let opening = {
        let (staging, clock) = (staging.clone(), clock.clone());
        spawn_blocking(move || Storage::open(&staging, &clock))
    };
    let storage = finished(opening.await)??;
    let now = clock.now().as_millisecond();
    let quiet = move |main: &Transaction<'_>| {
        if why == Restore::AfterUpdate {
            return Ok(());
        }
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
    Ok(taken_over)
}

/// Takes the envelopes that arrived after the backup in `staging` over from the Backlog in `data_dir`: those that wait
/// there, and those that left it while the update was under way, which it kept. Their ids are above all in the backup,
/// as the ids of envelopes only go up, and they keep them, and so their order. Returns how many there were.
fn take_over(staging: &Path, data_dir: &Path) -> Result<usize, Error> {
    let from = data_dir.join("backlog.sqlite3");
    if !fs::exists(&from).map_err(super::copying::file_error(&from))? {
        return Ok(0);
    }
    let mut into = Connection::open(staging.join("backlog.sqlite3"))?;
    into.execute("ATTACH DATABASE ?1 AS replaced", [from.to_string_lossy()])?;
    let transaction = into.transaction()?;
    let last_id = |database: &str| {
        let sql = format!(
            "SELECT coalesce((SELECT seq FROM {database}.sqlite_sequence WHERE name = 'envelopes'), 0)"
        );
        transaction.query_row(&sql, [], |row| row.get::<_, i64>(0))
    };
    let (since, last) = (last_id("main")?, last_id("replaced")?);
    // A version before them has no count of the bytes of Logs, and one that does not know it leaves it out.
    let has_log_bytes = |database: &str| {
        let sql = format!(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info('envelopes', '{database}') WHERE name = 'log_bytes')"
        );
        transaction.query_row(&sql, [], |row| row.get::<_, bool>(0))
    };
    let columns = match has_log_bytes("main")? && has_log_bytes("replaced")? {
        true => {
            "id, organisation_id, project_id, received_at, event_id, items, is_check_in, log_bytes"
        }
        false => "id, organisation_id, project_id, received_at, event_id, items, is_check_in",
    };
    let mut sql = format!(
        "INSERT OR IGNORE INTO main.envelopes ({columns})
        SELECT {columns} FROM replaced.envelopes WHERE id > ?1"
    );
    let has_kept =
        "SELECT EXISTS (SELECT 1 FROM replaced.sqlite_master WHERE name = 'kept_while_updating')";
    if transaction.query_row(has_kept, [], |row| row.get(0))? {
        sql +=
            &format!(" UNION ALL SELECT {columns} FROM replaced.kept_while_updating WHERE id > ?1");
    }
    let taken = transaction.execute(&sql, [since])?;
    // Ids are never given twice, also those of envelopes that are gone.
    transaction.execute(
        "UPDATE main.sqlite_sequence SET seq = max(seq, ?1) WHERE name = 'envelopes'",
        [last],
    )?;
    transaction.commit()?;
    into.execute("DETACH DATABASE replaced", [])?;
    Ok(taken)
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
