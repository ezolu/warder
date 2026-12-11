//! When Warder may not have heard a Check-in: while it did not run, and while it refused those of a Project. No job is
//! blamed for such a time (ADR 0001).
//!
//! An idle server writes nothing, so nobody can tell when it crashed. But whatever becomes due is judged and stored at
//! that moment, with the time. So nothing became due between the last such time and the crash, and it makes no difference
//! when in between that was. A stop needs nothing else either.

use std::time::Duration;

use jiff::Timestamp;
use rusqlite::{OptionalExtension, Transaction};

use crate::{
    listening::{Listening, Period},
    storage::{self, timestamp},
};

/// How long these are kept. A run may start late or take up to a year.
const KEPT: Duration = Duration::from_secs(400 * 24 * 60 * 60);

/// Warder takes Check-ins again from `now` on.
pub fn start(main: &Transaction<'_>, now: Timestamp) -> Result<(), storage::Error> {
    let sql = "SELECT until_at FROM listening";
    let until: Option<i64> = main.query_row(sql, [], |row| row.get(0)).optional()?;
    let (now_at, too_old) = (now.as_millisecond(), (now - KEPT).as_millisecond());
    main.execute("DELETE FROM downtimes WHERE until_at < ?1", [too_old])?;
    if let Some(until) = until.filter(|until| *until < now_at) {
        // If it never got to do anything, it is one downtime.
        let sql = "UPDATE downtimes SET until_at = ?2 WHERE until_at = ?1";
        if main.execute(sql, [until, now_at])? == 0 {
            let sql = "INSERT INTO downtimes (from_at, until_at) VALUES (?1, ?2)";
            main.execute(sql, [until, now_at])?;
        }
    }
    set_heard_until(main, now)
}

/// Stores what `listening` knows and a crash would lose. Returns what it can forget once that is committed.
pub fn store(
    main: &Transaction<'_>,
    listening: &Listening,
) -> Result<Vec<(i64, Period)>, storage::Error> {
    // In this order: whatever is refused in between is after that time, or still under way.
    let heard_until = listening.heard_until();
    let refused = listening.refused();
    for (project, period) in &refused {
        let too_old = (period.until - KEPT).as_millisecond();
        main.prepare_cached(
            "DELETE FROM refused_check_ins WHERE project_id = ?1 AND until_at < ?2",
        )?
        .execute((project, too_old))?;
        // A Project without Cron Monitors needs none.
        main.prepare_cached(
            "INSERT INTO refused_check_ins (organisation_id, project_id, from_at, until_at)
            SELECT organisation_id, id, ?2, ?3 FROM projects
            WHERE id = ?1 AND EXISTS (SELECT 1 FROM cron_monitors WHERE project_id = ?1)",
        )?
        .execute((
            project,
            period.from.as_millisecond(),
            period.until.as_millisecond(),
        ))?;
    }
    set_heard_until(main, heard_until)?;
    Ok(refused)
}

fn set_heard_until(main: &Transaction<'_>, time: Timestamp) -> Result<(), storage::Error> {
    main.prepare_cached(
        "INSERT INTO listening (id, until_at) VALUES (1, ?1)
        ON CONFLICT DO UPDATE SET until_at = excluded.until_at",
    )?
    .execute([time.as_millisecond()])?;
    Ok(())
}

/// The last time from `from` on and before `before` at which Warder may not have heard a Check-in of `project`, or a
/// later one if that went on. `None` if it would have heard all.
pub fn last_not_heard(
    main: &Transaction<'_>,
    project: i64,
    from: Timestamp,
    before: Timestamp,
) -> Result<Option<Timestamp>, storage::Error> {
    let mut find = main.prepare_cached(
        "SELECT max(until_at) FROM (
            SELECT until_at FROM downtimes WHERE from_at < ?3 AND until_at >= ?2
            UNION ALL
            SELECT until_at FROM refused_check_ins WHERE project_id = ?1 AND from_at < ?3 AND until_at >= ?2
        )",
    )?;
    let key = (project, from.as_millisecond(), before.as_millisecond());
    let last: Option<i64> = find.query_row(key, |row| row.get(0))?;
    Ok(last.map(|last| timestamp(0, last)).transpose()?)
}
