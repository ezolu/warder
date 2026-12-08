//! Mutes: how long an Issue stays muted, the count for those until a volume, and the one timer for those until a time.
//!
//! [`lifecycle`] starts and ends them, as it does with all that becomes of an Issue.

use std::time::Duration;

use jiff::Timestamp;
use rusqlite::{OptionalExtension, Row, Transaction};
use tokio::{sync::oneshot, task::JoinHandle};

use super::{Issues, lifecycle};
use crate::storage::{self, timestamp};

/// The most Events that a Mute can wait for. The time of each is kept, and all of them go at once when it ends.
pub const MOST_EVENTS: i64 = 1_000_000;

/// How long to wait before trying again if the Mutes that are over could not be ended.
const RETRY: Duration = Duration::from_secs(10);

/// How many Mutes end in one transaction, so that other work gets its turn.
const ENDED_TOGETHER: usize = 100;

/// How long an Issue stays muted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mute {
    Forever,
    Until(Timestamp),
    UntilVolume(Volume),
}

/// So many Events within so long.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Volume {
    pub events: i64,
    pub seconds: i64,
}

/// A Mute in three columns: `until_at`, `events` and `window_seconds`.
pub(super) type Columns = (Option<i64>, Option<i64>, Option<i64>);

impl Mute {
    pub(super) fn columns(self) -> Columns {
        match self {
            Self::Forever => (None, None, None),
            Self::Until(time) => (Some(time.as_millisecond()), None, None),
            Self::UntilVolume(Volume { events, seconds }) => (None, Some(events), Some(seconds)),
        }
    }

    /// Reads the three columns from `first` on.
    pub(super) fn stored(row: &Row<'_>, first: usize) -> rusqlite::Result<Self> {
        Ok(
            match (row.get(first)?, row.get(first + 1)?, row.get(first + 2)?) {
                (Some(until), ..) => Self::Until(timestamp(first, until)?),
                (None, Some(events), Some(seconds)) => {
                    Self::UntilVolume(Volume { events, seconds })
                }
                _ => Self::Forever,
            },
        )
    }
}

/// The moment from which on Events count. Both have to be true of one: it was received at `now` or later, and its
/// envelope was not yet in the Backlog, where `last_envelope` was the last.
#[derive(Clone, Copy, Debug)]
pub struct Moment {
    pub now: Timestamp,
    pub last_envelope: i64,
}

/// Mutes `issue` from `moment` on. It must not be muted.
pub(super) fn start(
    main: &Transaction<'_>,
    issue: i64,
    mute: Mute,
    moment: Moment,
) -> rusqlite::Result<()> {
    let (until, events, seconds) = mute.columns();
    main.prepare_cached(
        "INSERT INTO mutes (issue_id, organisation_id, until_at, events, window_seconds, started_at,
            after_envelope)
        SELECT id, organisation_id, ?2, ?3, ?4, ?5, ?6 FROM issues WHERE id = ?1",
    )?
    .execute((
        issue,
        until,
        events,
        seconds,
        moment.now.as_millisecond(),
        moment.last_envelope,
    ))?;
    Ok(())
}

/// Removes the Mute of `issue` and what was counted for it, and returns it if there was one.
pub(super) fn remove(main: &Transaction<'_>, issue: i64) -> rusqlite::Result<Option<Mute>> {
    let removed = main
        .prepare_cached(
            "DELETE FROM mutes WHERE issue_id = ?1 RETURNING until_at, events, window_seconds",
        )?
        .query_row([issue], |row| Mute::stored(row, 0))
        .optional()?;
    if let Some(Mute::UntilVolume(_)) = removed {
        main.prepare_cached("DELETE FROM mute_arrivals WHERE issue_id = ?1")?
            .execute([issue])?;
    }
    Ok(removed)
}

/// Counts an Event of `issue`, which is muted until `volume`. It was received at `received_at`, in the envelope with the
/// id `envelope`. Returns whether the volume is reached.
pub(super) fn count(
    main: &Transaction<'_>,
    issue: i64,
    volume: Volume,
    (envelope, received_at): (i64, Timestamp),
) -> rusqlite::Result<bool> {
    let received_at = received_at.as_millisecond();
    let counts = "SELECT 1 FROM mutes
        WHERE issue_id = ?1 AND after_envelope < ?2 AND started_at <= ?3";
    let mut counts = main.prepare_cached(counts)?;
    if !counts.exists((issue, envelope, received_at))? {
        return Ok(false);
    }
    main.prepare_cached(
        "INSERT INTO mute_arrivals (issue_id, arrived_at, organisation_id, count)
        SELECT id, ?2, organisation_id, 1 FROM issues WHERE id = ?1
        ON CONFLICT DO UPDATE SET count = count + 1",
    )?
    .execute((issue, received_at))?;
    // It may not be the one that was just counted, as the Backlog has them in the order in which they were complete.
    let latest: i64 = main
        .prepare_cached("SELECT max(arrived_at) FROM mute_arrivals WHERE issue_id = ?1")?
        .query_row([issue], |row| row.get(0))?;
    let mut remove = main.prepare_cached(
        "DELETE FROM mute_arrivals WHERE issue_id = ?1 AND arrived_at <= ?2 RETURNING count",
    )?;
    let too_old = remove.query_map((issue, latest - volume.seconds * 1000), |row| {
        row.get::<_, i64>(0)
    })?;
    let too_old: i64 = too_old.sum::<rusqlite::Result<_>>()?;
    let counted: i64 = main
        .prepare_cached(
            "UPDATE mutes SET counted = counted + 1 - ?2 WHERE issue_id = ?1 RETURNING counted",
        )?
        .query_row((issue, too_old), |row| row.get(0))?;
    Ok(counted >= volume.events)
}

pub(super) const FIRST_END: &str =
    "SELECT until_at FROM mutes WHERE until_at IS NOT NULL ORDER BY until_at LIMIT 1";

/// When the next Mute until a time ends, if there is any.
pub(super) fn first_end(main: &Transaction<'_>) -> rusqlite::Result<Option<Timestamp>> {
    let mut query = main.prepare_cached(FIRST_END)?;
    let first = query.query_row([], |row| timestamp(0, row.get(0)?));
    first.optional()
}

pub(super) const OVER: &str =
    "SELECT issue_id, until_at FROM mutes WHERE until_at <= ?1 ORDER BY until_at LIMIT ?2";

/// The first Issues whose Mute is over at `now`, each with when it was.
fn over(main: &Transaction<'_>, now: Timestamp) -> rusqlite::Result<Vec<(i64, Timestamp)>> {
    let mut query = main.prepare_cached(OVER)?;
    let key = (now.as_millisecond(), ENDED_TOGETHER as i64);
    let over = query.query_map(key, |row| Ok((row.get(0)?, timestamp(1, row.get(1)?)?)))?;
    over.collect()
}

impl Issues {
    /// Ends the first Mutes whose time has come.
    async fn end_mutes(&self) -> Result<(), storage::Error> {
        let now = self.clock.now();
        let end = move |main: &Transaction<'_>| {
            for (issue, at) in over(main, now)? {
                lifecycle::end_mute(main, issue, at)?;
            }
            Ok(first_end(main)?)
        };
        let next_end = self.next_end.clone();
        let then = move |first: &Option<Timestamp>| {
            next_end.send_replace(*first);
        };
        self.storage.write_then(end, then).await.map(drop)
    }
}

/// The one task that ends Mutes when their time has come. It sleeps until then, and has no timer if there is none.
pub struct EndingMutes {
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl EndingMutes {
    /// Starts with those whose time came while Warder did not run.
    pub fn start(issues: Issues) -> Self {
        let (stop, stopping) = oneshot::channel();
        let task = tokio::spawn(run(issues, stopping));
        Self { stop, task }
    }

    pub async fn stop(self) {
        let _ = self.stop.send(());
        let _ = self.task.await;
    }
}

async fn run(issues: Issues, mut stopping: oneshot::Receiver<()>) {
    let mut next_end = issues.next_end.subscribe();
    let mut due = Some(issues.clock.now());
    loop {
        let is_due = async {
            match due {
                Some(due) => issues.clock.sleep_until(due).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            _ = &mut stopping => return,
            // Cannot fail: `issues` holds the sender.
            _ = next_end.changed() => due = *next_end.borrow_and_update(),
            () = is_due => {
                due = match issues.end_mutes().await {
                    Ok(()) => *next_end.borrow_and_update(),
                    Err(error) => {
                        tracing::error!(%error, "Mutes that are over could not be ended, and will be tried again");
                        Some(issues.clock.now() + RETRY)
                    }
                };
            }
        }
    }
}
