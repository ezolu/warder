//! What did not reach a Project: what Warder refused, and what the SDKs say they dropped.
//!
//! Both are counted in memory, and saved together every 10 seconds if anything was counted (ADR 0014).
//! Otherwise a Project that is refused all the time would keep the writer as busy as one that is not.

mod names;

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use jiff::Timestamp;
use rusqlite::Transaction;
use tokio::{
    sync::{Notify, oneshot},
    task::JoinHandle,
};

pub use self::names::{Kind, Reason, SdkReason};
use crate::{
    Clock, extension,
    keeping::{Keeping, Stored},
    projects::Project,
    storage::{self, Day, Storage},
};

/// How long what was counted waits to be saved.
const SAVE_AFTER: Duration = Duration::from_secs(10);

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// For how many days people see what the SDKs dropped, today included.
pub const DAYS_OF_DROPS: u32 = 7;

/// Where each count stops. An SDK can claim any number, and the sum of many must still fit.
const MOST: i64 = 1 << 50;

/// Counts what is lost, and reads it for the pages. Cloning it is cheap, and gives the same one.
#[derive(Clone)]
pub struct Losses {
    storage: Storage,
    clock: Clock,
    keeping: Keeping,
    unsaved: Arc<Unsaved>,
    /// Those of the Extension, by which what it refused is read again.
    reasons: &'static [extension::Reason],
}

#[derive(Default)]
struct Unsaved {
    counts: Mutex<HashMap<Key, i64>>,
    /// Holds a permit once there is something to save.
    counted: Notify,
}

/// Whose doing a loss was.
#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum LostBy {
    Warder,
    Sdk,
}

impl LostBy {
    fn name(self) -> &'static str {
        match self {
            Self::Warder => "warder",
            Self::Sdk => "sdk",
        }
    }

    /// When the period that `time` is in starts, in milliseconds since 1970. Losses are added up for
    /// each period, and shown until all of it is too long ago.
    fn period_at(self, time: Timestamp) -> i64 {
        let length = match self {
            Self::Warder => 10 * 60 * 1000,
            Self::Sdk => 24 * 60 * 60 * 1000,
        };
        let time = time.as_millisecond();
        time - time.rem_euclid(length)
    }
}

/// What is counted together.
#[derive(Clone, Copy, Eq, Hash, PartialEq)]
struct Key {
    organisation_id: i64,
    project_id: i64,
    lost_by: LostBy,
    /// When the period starts, in milliseconds since 1970.
    period_at: i64,
    category: &'static str,
    reason: &'static str,
}

/// So much of one kind that was lost for one reason.
#[derive(Clone, Debug)]
pub struct Loss<R> {
    pub quantity: i64,
    pub kind: Kind,
    pub reason: R,
}

impl Losses {
    pub fn new(
        storage: Storage,
        clock: Clock,
        keeping: Keeping,
        reasons: &'static [extension::Reason],
    ) -> Self {
        Self {
            storage,
            clock,
            keeping,
            unsaved: Arc::default(),
            reasons,
        }
    }

    /// Counts what Warder refused. This is done in memory.
    pub fn refused(&self, organisation: i64, project: i64, loss: Loss<Reason>) {
        let reason = loss.reason.name();
        self.count(LostBy::Warder, organisation, project, &loss, reason);
    }

    /// Counts what an SDK says it dropped. This is done in memory.
    pub fn dropped(&self, organisation: i64, project: i64, loss: Loss<SdkReason>) {
        let reason = loss.reason.name();
        self.count(LostBy::Sdk, organisation, project, &loss, reason);
    }

    fn count<R>(
        &self,
        lost_by: LostBy,
        organisation_id: i64,
        project_id: i64,
        loss: &Loss<R>,
        reason: &'static str,
    ) {
        let key = Key {
            organisation_id,
            project_id,
            lost_by,
            period_at: lost_by.period_at(self.clock.now()),
            category: loss.kind.name(),
            reason,
        };
        self.unsaved.add([(key, loss.quantity)]);
    }

    /// What Warder refused of `project` in the last 24 hours, the most first. What was counted in the
    /// last 10 seconds may be missing, here and below.
    pub async fn refused_lately(
        &self,
        project: &Project,
    ) -> Result<Vec<Loss<Reason>>, storage::Error> {
        let since = self.clock.now() - DAY;
        let reasons = self.reasons;
        let named = move |name: &str| Reason::named_among(name, reasons);
        self.read(LostBy::Warder, project, since, named).await
    }

    /// What Warder refused of every Project in the last 24 hours, by the Projects' names and then the most first, each with
    /// the id and the name of its Project. For the Operator.
    pub async fn refused_everywhere(
        &self,
    ) -> Result<Vec<(i64, String, Loss<Reason>)>, storage::Error> {
        let since = LostBy::Warder.period_at(self.clock.now() - DAY);
        let reasons = self.reasons;
        let find = move |transaction: &Transaction<'_>| {
            let mut query = transaction.prepare_cached(
                "SELECT losses.project_id, projects.name, category, reason, sum(quantity) AS total
                FROM losses JOIN projects ON projects.id = losses.project_id
                WHERE lost_by = ?1 AND period_at >= ?2
                GROUP BY losses.project_id, category, reason
                ORDER BY projects.name COLLATE NOCASE, losses.project_id, total DESC, category, reason",
            )?;
            let mut rows = query.query((LostBy::Warder.name(), since))?;
            let mut losses = Vec::new();
            while let Some(row) = rows.next()? {
                let kind = Kind::named(&row.get::<_, String>(2)?);
                let reason = Reason::named_among(&row.get::<_, String>(3)?, reasons);
                if let (Some(kind), Some(reason)) = (kind, reason) {
                    let loss = Loss {
                        quantity: row.get(4)?,
                        kind,
                        reason,
                    };
                    losses.push((row.get(0)?, row.get(1)?, loss));
                }
            }
            Ok(losses)
        };
        self.storage.read(find).await
    }

    /// Whether Warder refused anything for one of `reasons` in the last 24 hours.
    pub async fn has_refused_lately(&self, reasons: &[Reason]) -> Result<bool, storage::Error> {
        let since = LostBy::Warder.period_at(self.clock.now() - DAY);
        let reasons: Vec<_> = reasons.iter().map(|reason| reason.name()).collect();
        let find = move |transaction: &Transaction<'_>| {
            let mut query = transaction.prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM losses
                WHERE lost_by = ?1 AND period_at >= ?2 AND reason IN (SELECT value FROM json_each(?3)))",
            )?;
            let reasons = serde_json::to_string(&reasons).unwrap_or_default();
            let found =
                query.query_row((LostBy::Warder.name(), since, reasons), |row| row.get(0))?;
            Ok(found)
        };
        self.storage.read(find).await
    }

    /// What the SDKs of `project` dropped in the last [`DAYS_OF_DROPS`] days: what Warder stores
    /// first, and the most first of each kind.
    pub async fn dropped_lately(
        &self,
        project: &Project,
    ) -> Result<Vec<Loss<SdkReason>>, storage::Error> {
        let since = self.clock.now() - DAY * (DAYS_OF_DROPS - 1);
        let mut losses = self
            .read(LostBy::Sdk, project, since, SdkReason::named)
            .await?;
        losses.sort_by_key(|loss| loss.kind);
        Ok(losses)
    }

    async fn read<R: Send + 'static>(
        &self,
        lost_by: LostBy,
        project: &Project,
        since: Timestamp,
        reason: impl Fn(&str) -> Option<R> + Send + 'static,
    ) -> Result<Vec<Loss<R>>, storage::Error> {
        let project = project.id;
        let find = move |transaction: &Transaction<'_>| {
            let mut query = transaction.prepare_cached(
                "SELECT category, reason, sum(quantity) AS total FROM losses
                WHERE project_id = ?1 AND lost_by = ?2 AND period_at >= ?3
                GROUP BY category, reason ORDER BY total DESC, category, reason",
            )?;
            let mut rows = query.query((project, lost_by.name(), lost_by.period_at(since)))?;
            let mut losses = Vec::new();
            while let Some(row) = rows.next()? {
                let kind = Kind::named(&row.get::<_, String>(0)?);
                let reason = reason(&row.get::<_, String>(1)?);
                if let (Some(kind), Some(reason)) = (kind, reason) {
                    losses.push(Loss {
                        quantity: row.get(2)?,
                        kind,
                        reason,
                    });
                }
            }
            Ok(losses)
        };
        self.storage.read(find).await
    }

    /// Saves everything that is counted and not saved yet. If that fails, it stays counted.
    async fn save(&self) -> Result<(), storage::Error> {
        let counts = self.unsaved.take();
        if counts.is_empty() {
            return Ok(());
        }
        let refusals = LostBy::Warder;
        let over = refusals.period_at(self.clock.now() - DAY);
        let saving = counts.clone();
        let save = move |transaction: &Transaction<'_>| {
            // Nobody is told of these any more.
            let sql = "DELETE FROM losses WHERE lost_by = ?1 AND period_at < ?2";
            transaction.execute(sql, (refusals.name(), over))?;
            for (key, quantity) in saving {
                save_one(transaction, key, quantity)?;
            }
            Ok::<_, storage::Error>(())
        };
        // The first period of each Organisation.
        let mut first: BTreeMap<i64, i64> = BTreeMap::new();
        for key in counts.keys().filter(|key| key.lost_by == LostBy::Sdk) {
            let at = first.entry(key.organisation_id).or_insert(key.period_at);
            *at = (*at).min(key.period_at);
        }
        let saved = self.storage.write(save).await;
        match &saved {
            Err(_) => self.unsaved.add(counts),
            Ok(()) => {
                for (organisation, first) in first {
                    // They follow the Events' Retention period.
                    let first = Timestamp::from_millisecond(first).unwrap_or(Timestamp::MIN);
                    self.keeping
                        .stored(organisation, Stored::Events, Day::of(first));
                }
            }
        }
        saved
    }
}

/// Deletes the counts of what SDKs dropped for the Project `?1` from before `?2`, at most `?3` of them.
pub(crate) const EXPIRED_DROPPED: &str =
    "DELETE FROM losses WHERE (project_id, lost_by, period_at, category, reason) IN (
        SELECT project_id, lost_by, period_at, category, reason FROM losses
        WHERE project_id = ?1 AND lost_by = 'sdk' AND period_at < ?2 LIMIT ?3)";

/// Deletes up to `most` of the counts of what SDKs dropped for `project` from before `before`, in milliseconds since
/// 1970. They follow the Events' Retention period (ADR 0008). Returns how many it deleted: fewer than `most` once none
/// are left.
pub fn expire_dropped(
    main: &Transaction<'_>,
    project: i64,
    before: i64,
    most: usize,
) -> rusqlite::Result<usize> {
    main.prepare_cached(EXPIRED_DROPPED)?
        .execute((project, before, most as i64))
}

/// When the first period began of which the SDKs' drops are counted for `project`, in milliseconds since 1970.
pub fn oldest_dropped(main: &Transaction<'_>, project: i64) -> rusqlite::Result<Option<i64>> {
    let sql = "SELECT min(period_at) FROM losses WHERE project_id = ?1 AND lost_by = ?2";
    main.prepare_cached(sql)?
        .query_row((project, LostBy::Sdk.name()), |row| row.get(0))
}

impl Unsaved {
    fn add(&self, more: impl IntoIterator<Item = (Key, i64)>) {
        let mut counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        // Whatever is added to it before it is saved needs no other wait.
        if counts.is_empty() {
            self.counted.notify_one();
        }
        for (key, quantity) in more {
            let count = counts.entry(key).or_default();
            *count = count.saturating_add(quantity).min(MOST);
        }
    }

    fn take(&self) -> HashMap<Key, i64> {
        let mut counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut counts)
    }
}

fn save_one(transaction: &Transaction<'_>, key: Key, quantity: i64) -> rusqlite::Result<()> {
    // Not for a Project that was purged since.
    let sql = "INSERT INTO losses
            (organisation_id, project_id, lost_by, period_at, category, reason, quantity)
        SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7 WHERE EXISTS (SELECT 1 FROM projects WHERE id = ?2)
        ON CONFLICT DO UPDATE SET quantity = min(quantity + excluded.quantity, ?8)";
    transaction.prepare_cached(sql)?.execute((
        key.organisation_id,
        key.project_id,
        key.lost_by.name(),
        key.period_at,
        key.category,
        key.reason,
        quantity,
        MOST,
    ))?;
    Ok(())
}

/// The one task that saves. It sleeps until something was counted.
pub struct Saving {
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Saving {
    pub fn start(losses: Losses) -> Self {
        let (stop, stopping) = oneshot::channel();
        let task = tokio::spawn(run(losses, stopping));
        Self { stop, task }
    }

    /// Saves what was counted so far. Nothing may be counted after that.
    pub async fn stop(self) {
        let _ = self.stop.send(());
        let _ = self.task.await;
    }
}

async fn run(losses: Losses, mut stopping: oneshot::Receiver<()>) {
    let mut is_stopping = false;
    while !is_stopping {
        let something_is_due = async {
            losses.unsaved.counted.notified().await;
            let due = losses.clock.now() + SAVE_AFTER;
            losses.clock.sleep_until(due).await;
        };
        tokio::select! {
            biased;
            _ = &mut stopping => is_stopping = true,
            () = something_is_due => {}
        }
        if let Err(error) = losses.save().await {
            tracing::error!(%error, "what was refused or dropped could not be counted on disk");
        }
    }
}
