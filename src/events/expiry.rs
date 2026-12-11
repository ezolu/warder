//! What goes when Events expire (ADR 0008). The Issue stays, with its title, its counts, its sparkline and its state, so a
//! later Event still joins it and can be a Regression. So do the Tags counted of all its Events, its history, its Mutes
//! and the Dashboard's counts. Its payloads are files, which [`crate::storage::Storage::expire_payloads`] deletes.

use rusqlite::Transaction;

use super::index;

/// The Events of the Project `?1` that arrived before `?2`, at most `?3` of them.
pub(crate) const EXPIRED: &str =
    "SELECT id, issue_id, number FROM events WHERE project_id = ?1 AND received_at < ?2 LIMIT ?3";

/// Deletes up to `most` of the Events of `project` that arrived before `before`, in milliseconds since 1970, with their
/// Tags and their rows in the index. Returns how many it deleted: fewer than `most` once none are left.
pub fn expire(
    main: &Transaction<'_>,
    project: i64,
    before: i64,
    most: usize,
) -> rusqlite::Result<usize> {
    let mut find = main.prepare_cached(EXPIRED)?;
    let found = find.query_map((project, before, most as i64), |row| {
        Ok((row.get::<_, i64>(0)?, row.get(1)?, row.get(2)?))
    })?;
    let events: Vec<(i64, i64, i64)> = found.collect::<Result<_, _>>()?;
    let mut delete_tags = main.prepare_cached("DELETE FROM event_tags WHERE event = ?1")?;
    let mut delete = main.prepare_cached("DELETE FROM events WHERE id = ?1")?;
    for &(event, issue, number) in &events {
        delete_tags.execute([event])?;
        index::remove_event(main, issue, number)?;
        delete.execute([event])?;
    }
    Ok(events.len())
}

/// Deletes up to `most` of the names of Environments of `project` that no Event has brought since before `before`, so
/// that the filters stop offering them. Returns how many it deleted.
pub fn forget_names(
    main: &Transaction<'_>,
    project: i64,
    before: i64,
    most: usize,
) -> rusqlite::Result<usize> {
    let sql = "DELETE FROM event_names WHERE id IN (
        SELECT id FROM event_names WHERE project_id = ?1 AND seen_at < ?2 LIMIT ?3)";
    main.prepare_cached(sql)?
        .execute((project, before, most as i64))
}

/// When the Event of `project` that arrived first of those that are kept arrived, in milliseconds since 1970.
pub fn oldest(main: &Transaction<'_>, project: i64) -> rusqlite::Result<Option<i64>> {
    let sql = "SELECT min(received_at) FROM events WHERE project_id = ?1";
    main.prepare_cached(sql)?
        .query_row([project], |row| row.get(0))
}

/// When the oldest name of an Environment of `project` was last seen, in milliseconds since 1970.
pub fn oldest_name(main: &Transaction<'_>, project: i64) -> rusqlite::Result<Option<i64>> {
    let sql = "SELECT min(seen_at) FROM event_names WHERE project_id = ?1";
    main.prepare_cached(sql)?
        .query_row([project], |row| row.get(0))
}
