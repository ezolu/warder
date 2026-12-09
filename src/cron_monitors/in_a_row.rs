//! How many runs in a row failed or succeeded in an Environment, and what follows for its Issue (ADR 0022).
//!
//! It is runs that count, and not judgements: one that was missed, then started and failed is one failure.

use jiff::Timestamp;
use rusqlite::Transaction;

use super::{
    CronMonitor,
    judging::{Expecting, Judgement},
};
use crate::{
    events::{self, Failure},
    storage::{self, timestamp},
};

/// A row of `judgements` that was just added.
pub struct Judged {
    pub id: i64,
    pub run: i64,
    pub judgement: Judgement,
    pub at: Timestamp,
    /// Its place among the Events, if it is a failure.
    pub place: Option<i64>,
}

/// Counts what was judged, and opens or resolves the Issue of `environment` if there are enough of them.
pub fn count(
    main: &Transaction<'_>,
    environment: &Expecting,
    monitor: &CronMonitor,
    judged: &Judged,
) -> Result<(), storage::Error> {
    let Some(place) = judged.place else {
        let successes: u32 = main
            .prepare_cached(
                "UPDATE cron_environments SET failures = 0, successes = successes + 1
                WHERE id = ?1 RETURNING successes",
            )?
            .query_row([environment.id], |row| row.get(0))?;
        if successes >= monitor.successes_to_resolve {
            events::resolve_recovered(main, environment.id, judged.at)?;
        }
        return Ok(());
    };
    let is_another_run = !is_counted(main, environment, judged)?;
    let (failures, name): (u32, String) = main
        .prepare_cached(
            "UPDATE cron_environments SET failures = failures + ?2, successes = 0
            WHERE id = ?1 RETURNING failures, name",
        )?
        .query_row((environment.id, is_another_run), |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
    let failure = Failure {
        organisation: environment.organisation_id,
        project: environment.project_id,
        environment: (environment.id, &name),
        monitor,
        judgement: judged.judgement,
        at: judged.at,
        place,
        is_another_run,
        are_enough: failures >= monitor.failures_to_open,
    };
    events::store_failure(main, &failure, || in_this_row(main, environment))
}

/// Whether the run was judged before, and no other has succeeded since.
fn is_counted(
    main: &Transaction<'_>,
    environment: &Expecting,
    judged: &Judged,
) -> rusqlite::Result<bool> {
    main.prepare_cached(
        "SELECT 1 FROM judgements AS earlier WHERE run_id = ?1 AND id < ?2 AND NOT EXISTS (
            SELECT 1 FROM judgements
            WHERE cron_environment_id = ?3 AND id > earlier.id AND judgement = 'ok'
        )",
    )?
    .exists((judged.run, judged.id, environment.id))
}

/// When each of the runs failed that have done so since the last success, the first one first.
fn in_this_row(
    main: &Transaction<'_>,
    environment: &Expecting,
) -> rusqlite::Result<Vec<Timestamp>> {
    let mut query = main.prepare_cached(
        "SELECT min(judged_at) FROM judgements WHERE cron_environment_id = ?1 AND id > coalesce((
            SELECT id FROM judgements WHERE cron_environment_id = ?1 AND judgement = 'ok'
            ORDER BY id DESC LIMIT 1
        ), 0)
        GROUP BY run_id ORDER BY 1",
    )?;
    let times = query.query_map([environment.id], |row| timestamp(0, row.get(0)?))?;
    times.collect()
}
