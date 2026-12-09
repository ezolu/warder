//! What goes when runs expire: they follow the Events' Retention period (ADR 0008), with their judgements, which
//! `ON DELETE CASCADE` takes. The Cron Monitors, their Environments and their Issues stay.

use rusqlite::Transaction;

/// Deletes the runs of the Environment `?1` that started before `?2`, at most `?3` of them.
pub(crate) const EXPIRED: &str = "DELETE FROM runs WHERE id IN (
    SELECT id FROM runs WHERE cron_environment_id = ?1 AND started_at < ?2 LIMIT ?3)";

/// Deletes up to `most` runs that started before `before`, in milliseconds since 1970, with their judgements, an
/// Environment after the other. Returns how many it deleted: fewer than `most` once none are left.
pub fn expire(main: &Transaction<'_>, before: i64, most: usize) -> rusqlite::Result<usize> {
    let mut environments = main.prepare_cached("SELECT id FROM cron_environments")?;
    let environments = environments.query_map([], |row| row.get::<_, i64>(0))?;
    let environments: Vec<i64> = environments.collect::<Result<_, _>>()?;
    let mut delete = main.prepare_cached(EXPIRED)?;
    let mut deleted = 0;
    for environment in environments {
        if deleted == most {
            break;
        }
        deleted += delete.execute((environment, before, (most - deleted) as i64))?;
    }
    Ok(deleted)
}

/// When the run that started first began, in milliseconds since 1970.
pub fn oldest(main: &Transaction<'_>) -> rusqlite::Result<Option<i64>> {
    main.prepare_cached(
        "SELECT min((SELECT min(started_at) FROM runs WHERE cron_environment_id = cron_environments.id))
        FROM cron_environments",
    )?
    .query_row([], |row| row.get(0))
}
