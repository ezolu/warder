//! Opens the Backlog even if the disk has damaged some of it (ADR 0015).

use std::{collections::BTreeSet, fs, io::ErrorKind, path::Path};

use rusqlite::{Connection, ErrorCode, params_from_iter, types::Value};

use super::{Error, backlog::start_ids, file_error, migrations, open_writable, sync_directory};
use crate::Clock;

/// A table to rescue. Counts of tries are not worth it: they start again.
struct Table {
    /// Each finds the ids on a way of its own, as far as that is not damaged.
    ids: &'static [&'static str],
    read: &'static str,
    add: &'static str,
}

const TABLES: [Table; 2] = [
    Table {
        ids: &[
            "SELECT id FROM envelopes INDEXED BY envelopes_by_project",
            "SELECT id FROM envelopes NOT INDEXED ORDER BY id",
            "SELECT id FROM envelopes NOT INDEXED ORDER BY id DESC",
        ],
        read: "SELECT id, organisation_id, project_id, received_at, event_id, items, is_check_in, log_bytes
            FROM envelopes WHERE id = ?1",
        add: "INSERT INTO envelopes
            (id, organisation_id, project_id, received_at, event_id, items, is_check_in, log_bytes)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    },
    Table {
        ids: &[
            "SELECT id FROM set_aside ORDER BY id",
            "SELECT id FROM set_aside ORDER BY id DESC",
        ],
        read: "SELECT id, organisation_id, project_id, received_at, event_id, items, set_aside_at, reason
            FROM set_aside WHERE id = ?1",
        add: "INSERT INTO set_aside
            (id, organisation_id, project_id, received_at, event_id, items, set_aside_at, reason)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    },
];

/// The name of the damaged file that is kept beside the Backlog.
pub(super) const DAMAGED: &str = "backlog.damaged";

/// Opens the Backlog at `path` and runs its migrations. If it is damaged, whatever can still be read goes
/// into a new file, which takes its place. Only a file that SQLite does not know at all is an error.
///
/// The damaged file is kept beside it. A page of it can lead to many others, which SQLite's own tools may
/// still find.
pub(super) fn open(path: &Path, clock: &Clock) -> Result<Connection, Error> {
    let mut backlog = open_writable(path)?;
    let damage = match migrations::run(&mut backlog, migrations::BACKLOG, clock) {
        Ok(()) => find_damage(&backlog)?,
        Err(Error::Sqlite(error)) if is_damage(&error) => Some(error.to_string()),
        Err(error) => return Err(error),
    };
    let Some(damage) = damage else {
        start_ids(&backlog, clock.now())?;
        return Ok(backlog);
    };
    let (kept, lost) = replace(backlog, path, clock)?;
    tracing::error!(
        damage,
        kept,
        lost,
        damaged_file = %path.with_file_name(DAMAGED).display(),
        "the Backlog was damaged, and what could be read was kept"
    );
    open_writable(path)
}

/// Reads all of the file. There is little in it, unless Warder is far behind.
fn find_damage(backlog: &Connection) -> Result<Option<String>, Error> {
    let found = backlog.query_row("PRAGMA integrity_check(1)", [], |row| row.get(0));
    match found {
        Ok(found) => Ok(Some(found).filter(|found: &String| found != "ok")),
        Err(error) if is_damage(&error) => Ok(Some(error.to_string())),
        Err(error) => Err(error.into()),
    }
}

/// Whether what was read makes no sense. If the disk could not be read at all, that can pass.
fn is_damage(error: &rusqlite::Error) -> bool {
    // Without a code, there was a value that cannot be, or none.
    let code = error.sqlite_error_code();
    code.is_none_or(|code| code == ErrorCode::DatabaseCorrupt)
}

/// Puts a new Backlog in the place of `damaged`, and returns how many rows it has and how many are known to
/// be lost. Until the last step, which happens at once or not at all, the old one stays as it is.
fn replace(damaged: Connection, path: &Path, clock: &Clock) -> Result<(usize, usize), Error> {
    let new_path = path.with_extension("repaired");
    // A try that did not finish may have left one.
    remove_with_log(&new_path)?;
    let mut new = open_writable(&new_path)?;
    migrations::run(&mut new, migrations::BACKLOG, clock)?;
    start_ids(&new, clock.now())?;
    let (mut kept, mut lost) = (0, 0);
    let transaction = new.transaction()?;
    for table in &TABLES {
        for id in find_ids(&damaged, table)? {
            if copy(&damaged, &transaction, table, id)? {
                kept += 1;
            } else {
                lost += 1;
            }
        }
    }
    transaction.commit()?;
    // All of it has to be in the one file that is renamed, and nothing of the old one may be left beside it.
    for database in [&new, &damaged] {
        database.pragma_update(None, "journal_mode", "DELETE")?;
    }
    close(new)?;
    close(damaged)?;
    let damaged_path = path.with_file_name(DAMAGED);
    remove_with_log(&damaged_path)?;
    if let Err(error) = fs::hard_link(path, &damaged_path) {
        tracing::error!(%error, "the damaged Backlog could not be kept");
    }
    fs::rename(&new_path, path).map_err(file_error(path))?;
    sync_directory(path.parent().expect("it is in the data directory"))?;
    Ok((kept, lost))
}

fn find_ids(damaged: &Connection, table: &Table) -> Result<BTreeSet<i64>, Error> {
    let mut ids = BTreeSet::new();
    for sql in table.ids {
        let mut find = || {
            let mut query = damaged.prepare(sql)?;
            let mut rows = query.query([])?;
            while let Some(row) = rows.next()? {
                ids.insert(row.get(0)?);
            }
            Ok(())
        };
        match find() {
            Err(error) if !is_damage(&error) => return Err(error.into()),
            _ => {}
        }
    }
    Ok(ids)
}

/// Returns whether the row could be read and is one that Warder can have written.
fn copy(damaged: &Connection, new: &Connection, table: &Table, id: i64) -> Result<bool, Error> {
    let mut read = damaged.prepare_cached(table.read)?;
    let columns = read.column_count();
    let row = read.query_row([id], |row| {
        let columns = (0..columns).map(|column| row.get(column));
        columns.collect::<Result<Vec<Value>, _>>()
    });
    let row = match row {
        Ok(row) => row,
        Err(error) if is_damage(&error) => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    match new
        .prepare_cached(table.add)?
        .execute(params_from_iter(row))
    {
        Ok(_) => Ok(true),
        Err(error) if error.sqlite_error_code() == Some(ErrorCode::ConstraintViolation) => {
            Ok(false)
        }
        Err(error) => Err(error.into()),
    }
}

fn close(database: Connection) -> Result<(), Error> {
    database.close().map_err(|(_, error)| error.into())
}

/// Removes a database and the files that SQLite keeps beside it.
fn remove_with_log(path: &Path) -> Result<(), Error> {
    for beside in ["", "-wal", "-shm", "-journal"] {
        let mut path = path.as_os_str().to_owned();
        path.push(beside);
        match fs::remove_file(&path) {
            Err(error) if error.kind() != ErrorKind::NotFound => {
                return Err(file_error(path.as_ref())(error));
            }
            _ => {}
        }
    }
    Ok(())
}
