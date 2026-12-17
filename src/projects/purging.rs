//! The Purge, which removes a deleted Project and everything it owns for good (ADR 0013), once it is due: seven days after
//! it was deleted, or when an Owner deleted it permanently.
//!
//! One task, [`Purging`], does it. It sleeps until the first Purge is due, and is woken when one may be due sooner. Each
//! step can be done again, so after a restart it carries on where it stopped:
//!
//! 1. It waits for the round of processing under way. Processing passes over what the Project sent from then on, and drops
//!    it from the Backlog, so nothing it owns is written any more.
//! 2. It removes its envelopes from the Backlog, those that wait and those that were set aside.
//! 3. It deletes its files without the writer, which only closes the files of Logs that it has open: the directory of
//!    payloads, one day at a time, and its files of Logs.
//! 4. It deletes its rows in the main database in small transactions, between which the writer saves what ingest accepts.
//!    The last one keeps a row in `purged_projects`, and its DSN is unknown from then on.
//!
//! A new table with what a Project owns needs a place in [`PARTS`] or [`OF_ISSUES`], and a test reads the schema to see
//! that it has one.

use std::{collections::HashSet, time::Duration};

use jiff::Timestamp;
use rusqlite::{OptionalExtension, Transaction};
use tokio::{sync::oneshot, task::JoinHandle};

use super::Projects;
use crate::{
    extension::{AfterCommit, Core},
    room::Sender,
    storage,
};

/// How long to wait after a Purge failed before it is tried again.
const RETRY: Duration = Duration::from_secs(10);

/// How many rows each transaction deletes at most, so that the writer is never held for long.
const BATCH: usize = 500;

/// How many Issues at a time lose what refers to them, and are then deleted themselves.
const ISSUES_AT_ONCE: usize = 50;

/// What is deleted of a Project after its Events and before its Issues, each with the SQL that deletes at most `?2` rows
/// of the Project with the id `?1`. Those that refer to others come first.
const PARTS: &[(&str, &str)] = &[
    (
        "grouping_keys",
        "DELETE FROM grouping_keys WHERE (project_id, version, hash) IN (
            SELECT project_id, version, hash FROM grouping_keys WHERE project_id = ?1 LIMIT ?2)",
    ),
    (
        "regressions",
        "DELETE FROM regressions WHERE (project_id, arrived_at, issue_id) IN (
            SELECT project_id, arrived_at, issue_id FROM regressions WHERE project_id = ?1 LIMIT ?2)",
    ),
    (
        "event_hours",
        "DELETE FROM event_hours WHERE (project_id, hour_at) IN (
            SELECT project_id, hour_at FROM event_hours WHERE project_id = ?1 LIMIT ?2)",
    ),
    (
        "event_names",
        "DELETE FROM event_names WHERE id IN (SELECT id FROM event_names WHERE project_id = ?1 LIMIT ?2)",
    ),
    (
        "releases",
        "DELETE FROM releases WHERE id IN (SELECT id FROM releases WHERE project_id = ?1 LIMIT ?2)",
    ),
    (
        "log_counts",
        "DELETE FROM log_counts WHERE (project_id, hour_at, kind, name, severity) IN (
            SELECT project_id, hour_at, kind, name, severity FROM log_counts WHERE project_id = ?1 LIMIT ?2)",
    ),
    (
        "log_names",
        "DELETE FROM log_names WHERE id IN (SELECT id FROM log_names WHERE project_id = ?1 LIMIT ?2)",
    ),
    (
        "counted_logs",
        "DELETE FROM counted_logs WHERE (project_id, day_at) IN (
            SELECT project_id, day_at FROM counted_logs WHERE project_id = ?1 LIMIT ?2)",
    ),
    (
        "taken_hours",
        "DELETE FROM taken_hours WHERE (project_id, hour_at) IN (
            SELECT project_id, hour_at FROM taken_hours WHERE project_id = ?1 LIMIT ?2)",
    ),
    (
        "counted_envelopes",
        "DELETE FROM counted_envelopes WHERE project_id IN (
            SELECT project_id FROM counted_envelopes WHERE project_id = ?1 LIMIT ?2)",
    ),
    (
        "losses",
        "DELETE FROM losses WHERE (project_id, lost_by, period_at, category, reason) IN (
            SELECT project_id, lost_by, period_at, category, reason FROM losses WHERE project_id = ?1 LIMIT ?2)",
    ),
    (
        "saved_searches",
        "DELETE FROM saved_searches WHERE id IN (SELECT id FROM saved_searches WHERE project_id = ?1 LIMIT ?2)",
    ),
    (
        "refused_check_ins",
        "DELETE FROM refused_check_ins WHERE id IN (
            SELECT id FROM refused_check_ins WHERE project_id = ?1 LIMIT ?2)",
    ),
    (
        "recorded_check_ins",
        "DELETE FROM recorded_check_ins WHERE project_id IN (
            SELECT project_id FROM recorded_check_ins WHERE project_id = ?1 LIMIT ?2)",
    ),
    (
        "notified_issues",
        "DELETE FROM notified_issues WHERE (notification_id, issue_id) IN (
            SELECT notified_issues.notification_id, notified_issues.issue_id
            FROM notifications JOIN notified_issues ON notified_issues.notification_id = notifications.id
            WHERE notifications.project_id = ?1 LIMIT ?2)",
    ),
    (
        "notifications",
        "DELETE FROM notifications WHERE id IN (SELECT id FROM notifications WHERE project_id = ?1 LIMIT ?2)",
    ),
    (
        "alerted_issues",
        "DELETE FROM alerted_issues WHERE (rule_id, issue_id) IN (
            SELECT alerted_issues.rule_id, alerted_issues.issue_id
            FROM alert_rules JOIN alerted_issues ON alerted_issues.rule_id = alert_rules.id
            WHERE alert_rules.project_id = ?1 LIMIT ?2)",
    ),
    (
        "alert_rule_channels",
        "DELETE FROM alert_rule_channels WHERE (rule_id, channel_id) IN (
            SELECT alert_rule_channels.rule_id, alert_rule_channels.channel_id
            FROM alert_rules JOIN alert_rule_channels ON alert_rule_channels.rule_id = alert_rules.id
            WHERE alert_rules.project_id = ?1 LIMIT ?2)",
    ),
    (
        "alert_rules",
        "DELETE FROM alert_rules WHERE id IN (SELECT id FROM alert_rules WHERE project_id = ?1 LIMIT ?2)",
    ),
    (
        "channels",
        "DELETE FROM channels WHERE id IN (SELECT id FROM channels WHERE project_id = ?1 LIMIT ?2)",
    ),
    (
        "judgements",
        "DELETE FROM judgements WHERE id IN (
            SELECT judgements.id FROM cron_monitors
            JOIN cron_environments ON cron_environments.cron_monitor_id = cron_monitors.id
            JOIN judgements ON judgements.cron_environment_id = cron_environments.id
            WHERE cron_monitors.project_id = ?1 LIMIT ?2)",
    ),
    (
        "runs",
        "DELETE FROM runs WHERE id IN (
            SELECT runs.id FROM cron_monitors
            JOIN cron_environments ON cron_environments.cron_monitor_id = cron_monitors.id
            JOIN runs ON runs.cron_environment_id = cron_environments.id
            WHERE cron_monitors.project_id = ?1 LIMIT ?2)",
    ),
    (
        "cron_environments",
        "DELETE FROM cron_environments WHERE id IN (
            SELECT cron_environments.id FROM cron_monitors
            JOIN cron_environments ON cron_environments.cron_monitor_id = cron_monitors.id
            WHERE cron_monitors.project_id = ?1 LIMIT ?2)",
    ),
    (
        "cron_monitors",
        "DELETE FROM cron_monitors WHERE id IN (SELECT id FROM cron_monitors WHERE project_id = ?1 LIMIT ?2)",
    ),
];

/// What refers to the Issues in the JSON array `?1`, each with the SQL that deletes at most `?2` rows of it. Once all of
/// it is gone, the Issues go too. `labels` belong to the Organisation, and stay.
const OF_ISSUES: &[(&str, &str)] = &[
    (
        "issue_tags",
        "DELETE FROM issue_tags WHERE (issue_id, key, value) IN (
            SELECT issue_id, key, value FROM issue_tags WHERE issue_id IN (SELECT value FROM json_each(?1)) LIMIT ?2)",
    ),
    (
        "issue_history",
        "DELETE FROM issue_history WHERE id IN (
            SELECT id FROM issue_history WHERE issue_id IN (SELECT value FROM json_each(?1)) LIMIT ?2)",
    ),
    (
        "issue_labels",
        "DELETE FROM issue_labels WHERE (issue_id, label_id) IN (
            SELECT issue_id, label_id FROM issue_labels WHERE issue_id IN (SELECT value FROM json_each(?1)) LIMIT ?2)",
    ),
    (
        "mutes",
        "DELETE FROM mutes WHERE issue_id IN (
            SELECT issue_id FROM mutes WHERE issue_id IN (SELECT value FROM json_each(?1)) LIMIT ?2)",
    ),
    (
        "mute_arrivals",
        "DELETE FROM mute_arrivals WHERE (issue_id, arrived_at) IN (
            SELECT issue_id, arrived_at FROM mute_arrivals WHERE issue_id IN (SELECT value FROM json_each(?1)) LIMIT ?2)",
    ),
    (
        "cron_issues",
        "DELETE FROM cron_issues WHERE issue_id IN (
            SELECT issue_id FROM cron_issues WHERE issue_id IN (SELECT value FROM json_each(?1)) LIMIT ?2)",
    ),
    (
        "alerted_issues",
        "DELETE FROM alerted_issues WHERE (rule_id, issue_id) IN (
            SELECT rule_id, issue_id FROM alerted_issues WHERE issue_id IN (SELECT value FROM json_each(?1)) LIMIT ?2)",
    ),
    (
        "notified_issues",
        "DELETE FROM notified_issues WHERE (notification_id, issue_id) IN (
            SELECT notification_id, issue_id FROM notified_issues
            WHERE issue_id IN (SELECT value FROM json_each(?1)) LIMIT ?2)",
    ),
    // The Events of an Issue and its title have the rows from the id of the Issue times 2^32 on, up to the next Issue's.
    (
        "event_index",
        "DELETE FROM event_index WHERE rowid IN (
            SELECT event_index.rowid FROM json_each(?1) AS issue
            JOIN event_index ON event_index.rowid >= issue.value << 32 AND event_index.rowid < (issue.value + 1) << 32
            LIMIT ?2)",
    ),
];

/// The other tables whose rows the Purge deletes, besides those in [`PARTS`] and [`OF_ISSUES`].
#[cfg(test)]
const ALSO_PURGED: [&str; 5] = ["events", "event_tags", "issues", "project_keys", "projects"];

/// The one task that purges. It sleeps until the first Purge is due, and is woken if one may be due sooner.
pub struct Purging {
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Purging {
    /// Starts with those that were due while Warder did not run, or whose Purge it did not finish.
    pub fn start(projects: Projects, core: Core) -> Self {
        let (stop, stopping) = oneshot::channel();
        let task = tokio::spawn(run(projects, core, stopping));
        Self { stop, task }
    }

    /// Stops between two steps of a Purge. The next start carries on from there.
    pub async fn stop(self) {
        let _ = self.stop.send(());
        let _ = self.task.await;
    }
}

async fn run(projects: Projects, core: Core, mut stopping: oneshot::Receiver<()>) {
    loop {
        let next = tokio::select! {
            biased;
            _ = &mut stopping => return,
            next = projects.purge_due(&core) => match next {
                Ok(next) => next,
                Err(error) => {
                    tracing::error!(%error, "a Project could not be purged, and will be tried again");
                    Some(projects.clock.now() + RETRY)
                }
            },
        };
        let is_due = async {
            match next {
                Some(due) => projects.clock.sleep_until(due).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            _ = &mut stopping => return,
            () = projects.purges.notified() => {}
            () = is_due => {}
        }
    }
}

/// A Project whose Purge is due.
struct Due {
    id: i64,
    organisation_id: i64,
}

impl Projects {
    /// Purges every Project that is due, one after the other. Returns when the next one is due, if any is pending deletion.
    async fn purge_due(&self, core: &Core) -> Result<Option<Timestamp>, storage::Error> {
        loop {
            let now = self.clock.now().as_millisecond();
            let find = move |main: &Transaction<'_>| {
                let due = main
                    .query_row(
                        "SELECT id, organisation_id FROM projects
                        WHERE purge_from <= ?1 ORDER BY purge_from LIMIT 1",
                        [now],
                        |row| {
                            Ok(Due {
                                id: row.get(0)?,
                                organisation_id: row.get(1)?,
                            })
                        },
                    )
                    .optional()?;
                let sql = "SELECT min(purge_from) FROM projects WHERE purge_from IS NOT NULL";
                let next: Option<i64> = main.query_row(sql, [], |row| row.get(0))?;
                let next = next.map(|next| storage::timestamp(0, next)).transpose()?;
                Ok::<_, storage::Error>((due, next))
            };
            match self.storage.read(find).await? {
                (Some(due), _) => self.purge(due, core).await?,
                (None, next) => return Ok(next),
            }
        }
    }

    async fn purge(&self, project: Due, core: &Core) -> Result<(), storage::Error> {
        let Due {
            id,
            organisation_id,
        } = project;
        tracing::info!(project = id, "purging a Project");
        // From now on, what it sent is not stored any more.
        self.storage.after_processing_rounds().await;
        let sender = Sender {
            organisation_id,
            project_id: id,
        };
        while self.storage.purge_backlog(sender, BATCH).await? == BATCH {}
        self.storage.purge_files(id).await?;
        loop {
            let now = self.clock.now();
            let (active_keys, rate_limits, closed) = (
                self.active_keys.clone(),
                self.rate_limits.clone(),
                self.closed.clone(),
            );
            let (core, of_step) = (core.clone(), core.clone());
            let forget = move |purged: &Option<AfterCommit>| {
                if let Some(after) = purged {
                    active_keys.set(id, None);
                    rate_limits.set(id, None);
                    closed.forget(id);
                    core.follow(after);
                }
            };
            let step = move |main: &Transaction<'_>| step(main, id, now, &of_step);
            if self.storage.write_then(step, forget).await?.is_some() {
                break;
            }
        }
        tracing::info!(project = id, "purged a Project");
        Ok(())
    }
}

/// Deletes up to [`BATCH`] rows of `project`, in order. If fewer were left, it also has the Extension delete what it keeps
/// about it, deletes the Project itself, keeps the row that says that it was purged, and returns what the Extension did that
/// is to be followed once that commits.
fn step(
    main: &Transaction<'_>,
    project: i64,
    now: Timestamp,
    core: &Core,
) -> Result<Option<AfterCommit>, storage::Error> {
    let mut left = BATCH;
    left -= events(main, project, left)?;
    for (_, sql) in PARTS {
        if left == 0 {
            return Ok(None);
        }
        left -= main.prepare_cached(sql)?.execute((project, left as i64))?;
    }
    while left > 0 {
        let mut find =
            main.prepare_cached("SELECT id FROM issues WHERE project_id = ?1 LIMIT ?2")?;
        let found = find.query_map((project, ISSUES_AT_ONCE as i64), |row| row.get(0))?;
        let issues: Vec<i64> = found.collect::<Result<_, _>>()?;
        if issues.is_empty() {
            break;
        }
        let issues = serde_json::to_string(&issues).expect("numbers are JSON");
        for (_, sql) in OF_ISSUES {
            left -= main.prepare_cached(sql)?.execute((&issues, left as i64))?;
            if left == 0 {
                return Ok(None);
            }
        }
        let sql = "DELETE FROM issues WHERE id IN (SELECT value FROM json_each(?1))";
        let deleted = main.prepare_cached(sql)?.execute([&issues])?;
        left = left.saturating_sub(deleted);
    }
    if left == 0 {
        return Ok(None);
    }
    let after = core.purge(main, project, now)?;
    main.execute("DELETE FROM project_keys WHERE project_id = ?1", [project])?;
    main.execute(
        "INSERT INTO purged_projects (id, organisation_id, deleted_at, deleted_by, deleted_by_name, purged_at)
        SELECT id, organisation_id, deleted_at, deleted_by, deleted_by_name, ?2 FROM projects WHERE id = ?1",
        (project, now.as_millisecond()),
    )?;
    main.execute("DELETE FROM projects WHERE id = ?1", [project])?;
    Ok(Some(after))
}

/// Deletes Events of `project` with their Tags, about `most` rows. Their rows in the index go with their Issues. Returns how
/// many rows it deleted, at most `most`.
fn events(main: &Transaction<'_>, project: i64, most: usize) -> rusqlite::Result<usize> {
    let mut find = main.prepare_cached("SELECT id FROM events WHERE project_id = ?1 LIMIT ?2")?;
    let found = find.query_map((project, most as i64), |row| row.get(0))?;
    let events: Vec<i64> = found.collect::<Result<_, _>>()?;
    let mut deleted = 0;
    for event in events {
        if deleted >= most {
            break;
        }
        deleted += main
            .prepare_cached("DELETE FROM event_tags WHERE event = ?1")?
            .execute([event])?;
        deleted += main
            .prepare_cached("DELETE FROM events WHERE id = ?1")?
            .execute([event])?;
    }
    Ok(deleted.min(most))
}

/// Of the Projects with the ids `projects`, those whose data is still stored at `now`: they are neither purged nor being
/// purged. Processing drops what the others sent.
pub(crate) fn still_stored(
    main: &Transaction<'_>,
    projects: &HashSet<i64>,
    now: Timestamp,
) -> rusqlite::Result<HashSet<i64>> {
    let projects = serde_json::to_string(projects).expect("numbers are JSON");
    let mut find = main.prepare_cached(
        "SELECT id FROM projects
        WHERE id IN (SELECT value FROM json_each(?1)) AND (purge_from IS NULL OR purge_from > ?2)",
    )?;
    let found = find.query_map((projects, now.as_millisecond()), |row| row.get(0))?;
    found.collect()
}

#[cfg(test)]
pub(crate) mod tests;
