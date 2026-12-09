//! Deletes what is older than its Retention period, and the oldest days of Logs while they are over the Log disk cap.
//!
//! One task, [`Expiring`], does it. It sleeps until the first thing that is stored expires, at the start of a UTC day,
//! and is woken when something is stored that expires sooner, or the settings change. With nothing stored, it has no
//! timer. Rows go in transactions of at most [`BATCH`], between which the writer saves what ingest accepts. The rows of
//! Events go before their payloads, which a page can do without; a file of Logs goes before its counts, as
//! [`hourly::forget`] says. Each step can be done again, so after a crash the next start carries on.
//!
//! What a Project owns either expires with Events or Logs, or stays: a new table with what a Project owns needs a place
//! in [`EXPIRES`] or [`STAYS`], and a test reads the schema to see that it has one.

use std::{collections::BTreeSet, time::Duration};

use jiff::Timestamp;
use rusqlite::Transaction;
use tokio::{sync::oneshot, task::JoinHandle};

use super::{Keeping, Settings, expires, lock};
use crate::{
    cron_monitors, events,
    logs::hourly,
    losses,
    storage::{self, Day, LogFile},
    usage,
};

/// How many rows each transaction deletes at most, so that the writer is never held for long.
const BATCH: usize = 500;

/// How long to wait after expiry failed before it is tried again.
const RETRY: Duration = Duration::from_secs(60);

/// The tables of what a Project owns whose rows expire: with Events, runs, Logs, or the counts of what SDKs dropped, and
/// what was taken by the hour after 35 days.
#[cfg(test)]
pub(super) const EXPIRES: [&str; 11] = [
    "events",
    "event_tags",
    "event_index",
    "event_names",
    "runs",
    "judgements",
    "losses",
    "log_counts",
    "log_names",
    "counted_logs",
    "taken_hours",
];

/// Those whose rows stay, whatever expires. An Issue keeps all that was counted of its Events, and its history.
#[cfg(test)]
pub(super) const STAYS: [&str; 25] = [
    "projects",
    "project_keys",
    "issues",
    "grouping_keys",
    "issue_tags",
    "issue_history",
    "issue_labels",
    "mutes",
    "mute_arrivals",
    "cron_issues",
    "event_hours",
    "regressions",
    "releases",
    "saved_searches",
    "cron_monitors",
    "cron_environments",
    // When Check-ins were refused, which is little, and kept for the judgement of runs.
    "refused_check_ins",
    "recorded_check_ins",
    "channels",
    "alert_rules",
    "alert_rule_channels",
    "alerted_issues",
    "notifications",
    "notified_issues",
    // One row for each Project, with the last envelope that was counted of it.
    "counted_envelopes",
];

/// The one task that expires data.
pub struct Expiring {
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Expiring {
    /// Starts with what was due while Warder did not run.
    pub fn start(keeping: Keeping) -> Self {
        let (stop, stopping) = oneshot::channel();
        let task = tokio::spawn(run(keeping, stopping));
        Self { stop, task }
    }

    /// Stops between two steps. The next start carries on from there.
    pub async fn stop(self) {
        let _ = self.stop.send(());
        let _ = self.task.await;
    }
}

async fn run(keeping: Keeping, mut stopping: oneshot::Receiver<()>) {
    loop {
        let now = keeping.0.clock.now();
        let due = keeping.due();
        if due.is_some_and(|due| due <= now) {
            tokio::select! {
                biased;
                _ = &mut stopping => return,
                () = keeping.expire_due(now) => continue,
            }
        }
        let is_due = async {
            match due {
                Some(due) => keeping.0.clock.sleep_for_upkeep_until(due).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            _ = &mut stopping => return,
            () = keeping.0.sooner.notified() => {}
            () = is_due => {}
        }
    }
}

impl Keeping {
    /// Deletes what is due at `now`, and then sets when the next expiry is due.
    async fn expire_due(&self, now: Timestamp) {
        // Whatever is stored from now on sets it again.
        *lock(&self.0.due) = None;
        let next = match self.expire(now).await {
            // Not at once again, in case that something could not be deleted.
            Ok(next) => next.map(|next| if next <= now { now + RETRY } else { next }),
            Err(error) => {
                tracing::error!(%error, "data could not be expired, and will be tried again");
                Some(now + RETRY)
            }
        };
        if let Some(next) = next {
            self.due_by(next);
        }
    }

    /// Returns when the next expiry is due, if anything that is stored will expire.
    async fn expire(&self, now: Timestamp) -> Result<Option<Timestamp>, storage::Error> {
        let settings = self.settings();
        let today = Day::of(now);
        let first_kept = today.before(settings.event_days.into());
        let before = first_kept.start_in_milliseconds();
        let storage = &self.0.storage;
        let find = move |main: &Transaction<'_>| {
            let mut query = main.prepare_cached(
                "SELECT id FROM projects WHERE purge_from IS NULL OR purge_from > ?1",
            )?;
            let found = query.query_map([now.as_millisecond()], |row| row.get(0))?;
            Ok::<_, storage::Error>(found.collect::<Result<Vec<i64>, _>>()?)
        };
        let before_hours = today.before(usage::DAYS_OF_HOURS.into());
        let before_hours = before_hours.start_in_milliseconds();
        for project in storage.read(find).await? {
            in_batches(self, move |main| {
                events::expire(main, project, before, BATCH)
            })
            .await?;
            storage.expire_payloads(project, first_kept).await?;
            in_batches(self, move |main| {
                usage::expire(main, project, before_hours, BATCH)
            })
            .await?;
        }
        in_batches(self, move |main| events::forget_names(main, before, BATCH)).await?;
        in_batches(self, move |main| {
            cron_monitors::expiry::expire(main, before, BATCH)
        })
        .await?;
        in_batches(self, move |main| {
            losses::expire_dropped(main, before, BATCH)
        })
        .await?;

        let files = self.expire_logs(today, settings).await?;

        let first_log_day = files.iter().map(|(file, _)| file.day).min();
        let now_ms = now.as_millisecond();
        let find = move |main: &Transaction<'_>| {
            let events = events::oldest(main, now_ms)?;
            let runs = cron_monitors::expiry::oldest(main)?;
            let dropped = losses::oldest_dropped(main)?;
            let counted = hourly::first_counted(main)?;
            let oldest = [events, runs, dropped].into_iter().flatten().min();
            let oldest = oldest.map(|at| storage::timestamp(0, at)).transpose()?;
            let taken = usage::oldest(main)?;
            let taken = taken.map(|at| storage::timestamp(0, at)).transpose()?;
            Ok::<_, storage::Error>((oldest.map(Day::of), counted, taken.map(Day::of)))
        };
        let (oldest, counted, taken) = storage.read(find).await?;
        let of_events = oldest.map(|day| expires(day, settings.event_days));
        let first_log_day = first_log_day.into_iter().chain(counted).min();
        let of_logs = first_log_day.map(|day| expires(day, settings.log_days));
        let of_taken = taken.map(|day| expires(day, usage::DAYS_OF_HOURS));
        Ok(of_events.into_iter().chain(of_logs).chain(of_taken).min())
    }

    /// Deletes the days of Logs that are older than their Retention period, and then the oldest days before today while
    /// they are over the Log disk cap. Returns the files that are left, with their sizes.
    async fn expire_logs(
        &self,
        today: Day,
        settings: Settings,
    ) -> Result<Vec<(LogFile, u64)>, storage::Error> {
        let storage = &self.0.storage;
        let first_kept = today.before(settings.log_days.into());
        let mut files = storage.log_files_on_disk().await?;
        let find = move |main: &Transaction<'_>| hourly::counted_before(main, first_kept);
        let counted = storage.read(find).await?;
        let mut old: BTreeSet<LogFile> = counted.into_iter().collect();
        old.extend(
            files
                .iter()
                .map(|(file, _)| *file)
                .filter(|file| file.day < first_kept),
        );
        files.retain(|(file, _)| !old.contains(file));
        for file in old {
            self.forget_logs(file).await?;
        }
        let Some(cap) = settings.log_disk_cap else {
            return Ok(files);
        };
        *lock(&self.0.cap_checked_at) = Some(self.0.clock.now());
        let mut total: u64 = files.iter().map(|(_, size)| size).sum();
        // The oldest first, and of a day, the Projects in the order in which they were created.
        files.sort_by_key(|(file, _)| (file.day, file.project_id));
        let mut kept = Vec::new();
        let mut is_reached = false;
        for (file, size) in files {
            if total > cap && file.day < today {
                tracing::warn!(project = file.project_id, day = %file.day, "deleted a day of Logs over the Log disk cap");
                self.forget_logs(file).await?;
                total -= size;
                is_reached = true;
            } else {
                kept.push((file, size));
            }
        }
        if is_reached {
            self.cap_reached().await?;
        }
        Ok(kept)
    }

    /// Notes that the Log disk cap made days of Logs go, for the Operator.
    async fn cap_reached(&self) -> Result<(), storage::Error> {
        let now = self.0.clock.now();
        let note = move |main: &Transaction<'_>| {
            main.execute(
                "INSERT INTO log_disk_cap_reached (id, reached_at) VALUES (1, ?1)
                ON CONFLICT DO UPDATE SET reached_at = excluded.reached_at",
                [now.as_millisecond()],
            )?;
            Ok::<_, storage::Error>(())
        };
        let keeping = self.clone();
        let follow = move |(): &()| *lock(&keeping.0.cap_reached_at) = Some(now);
        self.0.storage.write_then(note, follow).await
    }

    /// Deletes a day of a Project's Logs: its file first, and then what the main database counted of it.
    async fn forget_logs(&self, file: LogFile) -> Result<(), storage::Error> {
        self.0.storage.delete_log_file(file).await?;
        in_batches(self, move |main| hourly::forget(main, file, BATCH)).await
    }
}

/// Runs `step` on the writer again and again, each time in a transaction of its own, until it deletes fewer than
/// [`BATCH`] rows.
async fn in_batches<E>(
    keeping: &Keeping,
    step: impl Fn(&Transaction<'_>) -> Result<usize, E> + Clone + Send + 'static,
) -> Result<(), storage::Error>
where
    storage::Error: From<E>,
{
    loop {
        let step = step.clone();
        let deleted = keeping
            .0
            .storage
            .write(move |main| Ok::<_, storage::Error>(step(main)?))
            .await?;
        if deleted < BATCH {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests;
