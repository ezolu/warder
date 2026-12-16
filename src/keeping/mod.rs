//! How long data is kept, and the limits that protect the server's disk (ADRs 0008, 0014 and 0018). The Operator sets
//! both, and an Extension can set other Retention periods for each Organisation (ADR 0017).
//!
//! Events are kept for their Retention period, and so are runs and the counts of what SDKs dropped. Logs are kept for
//! theirs, in whole days. One task, [`Expiring`], deletes what is older, in small steps between which the writer saves
//! what ingest accepts. Below the free-space floor, ingest refuses Events and Logs and nothing is deleted early; Check-ins
//! are still taken. Over the Log disk cap, the oldest whole days of Logs go first.

mod disk;
mod expiring;

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use jiff::Timestamp;
use rusqlite::{OptionalExtension, Transaction};
use tokio::sync::{Notify, watch};

pub use self::{
    disk::{Disk, SystemDisk},
    expiring::Expiring,
};
use crate::{
    Clock,
    extension::{Extension, Limits},
    storage::{self, Day, Storage},
    usage,
};

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;

/// How long a sample of the free space is used, so that a flood of requests asks the system once a second.
const SAMPLE_FOR: Duration = Duration::from_secs(1);

/// How soon after Logs were stored the Log disk cap is checked again at the earliest.
const CAP_CHECKED_EVERY: Duration = Duration::from_secs(60);

/// The Retention periods and the limits that protect the disk.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    /// For Events, and the runs and the counts of what SDKs dropped that follow them.
    pub event_days: u32,
    pub log_days: u32,
    /// Below so many bytes of free space, Events and Logs are refused.
    pub free_space_floor: u64,
    /// How many bytes the files of Logs may take, if there is a limit.
    pub log_disk_cap: Option<u64>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            event_days: 90,
            log_days: 30,
            free_space_floor: 512 * MIB,
            log_disk_cap: Some(5 * GIB),
        }
    }
}

impl Settings {
    /// The most days that data may be kept.
    pub const MOST_DAYS: u32 = 3650;

    /// The Retention periods of an Organisation that an Extension gave `limits`, or the installation's.
    fn periods(&self, limits: Option<Limits>) -> Periods {
        let limits = limits.unwrap_or_default();
        Periods {
            event_days: limits.event_days.unwrap_or(self.event_days),
            log_days: limits.log_days.unwrap_or(self.log_days),
        }
    }
}

/// How many whole days the data of one Organisation is kept.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Periods {
    event_days: u32,
    log_days: u32,
}

/// When a limit was found reached.
#[derive(Clone, Copy, Debug, Default)]
pub struct Reached {
    /// Since when it is, if it still was when last asked.
    pub since: Option<Timestamp>,
    /// When it last was.
    pub last: Option<Timestamp>,
}

/// What was stored, whose Retention period it follows.
#[derive(Clone, Copy)]
pub enum Stored {
    /// Events, runs or the counts of what SDKs dropped.
    Events,
    Logs,
    /// What was taken of a Project in an hour, for an Extension. It is kept for 35 days, whatever the Retention periods.
    Taken,
}

/// Cloning it is cheap, and gives the same one.
#[derive(Clone)]
pub struct Keeping(Arc<Inner>);

struct Inner {
    storage: Storage,
    clock: Clock,
    settings: watch::Sender<Settings>,
    disk: Arc<dyn Disk>,
    data_dir: PathBuf,
    /// When the free space was last asked for, and the answer, if there was one.
    sampled: Mutex<Option<(Timestamp, Option<u64>)>>,
    /// When the free space was found below the floor, since Warder started.
    floor: Mutex<Reached>,
    /// When the Log disk cap last made days of Logs go, if it ever did.
    cap_reached_at: Mutex<Option<Timestamp>>,
    /// When the next expiry is due, if anything is stored that will expire.
    due: Mutex<Option<Timestamp>>,
    /// When the Log disk cap was last checked.
    cap_checked_at: Mutex<Option<Timestamp>>,
    /// Holds a permit once the next expiry may be due sooner.
    sooner: Notify,
    extension: Arc<dyn Extension>,
    /// What the Extension last said of the limits of each Organisation that it was asked about, or `None` if they could
    /// not be read. Expiry asks again each time it runs; this only says when it is due.
    limits: Mutex<HashMap<i64, Option<Limits>>>,
    /// When expiry last ran, or is to run, to ask again at an answer's `valid_until`.
    asked_again_at: Mutex<Option<Timestamp>>,
}

impl Keeping {
    /// Reads the settings. The first expiry is due at once, for what was due while Warder did not run.
    pub async fn load(
        storage: Storage,
        clock: Clock,
        disk: Arc<dyn Disk>,
        data_dir: PathBuf,
        extension: Arc<dyn Extension>,
    ) -> Result<Self, storage::Error> {
        let starting = Settings {
            log_disk_cap: match extension.starts_with_log_disk_cap() {
                true => Settings::default().log_disk_cap,
                false => None,
            },
            ..Settings::default()
        };
        let read = move |main: &Transaction<'_>| {
            let reached = main
                .query_row("SELECT reached_at FROM log_disk_cap_reached", [], |row| {
                    storage::timestamp(0, row.get(0)?)
                })
                .optional()?;
            Ok::<_, storage::Error>((read_settings(main, starting)?, reached))
        };
        let (settings, cap_reached_at) = storage.read(read).await?;
        let now = clock.now();
        Ok(Self(Arc::new(Inner {
            storage,
            clock,
            settings: watch::Sender::new(settings),
            disk,
            data_dir,
            sampled: Mutex::default(),
            floor: Mutex::default(),
            cap_reached_at: Mutex::new(cap_reached_at),
            due: Mutex::new(Some(now)),
            cap_checked_at: Mutex::default(),
            sooner: Notify::new(),
            extension,
            limits: Mutex::default(),
            asked_again_at: Mutex::default(),
        })))
    }

    pub fn settings(&self) -> Settings {
        *self.0.settings.borrow()
    }

    /// Changes the settings. What is now older than its Retention period, or over the Log disk cap, goes at once.
    pub async fn change(&self, settings: Settings) -> Result<(), storage::Error> {
        let save = move |main: &Transaction<'_>| {
            main.execute(
                "INSERT INTO keeping (id, event_days, log_days, free_space_floor, log_disk_cap)
                VALUES (1, ?1, ?2, ?3, ?4)
                ON CONFLICT DO UPDATE SET event_days = excluded.event_days, log_days = excluded.log_days,
                    free_space_floor = excluded.free_space_floor, log_disk_cap = excluded.log_disk_cap",
                (
                    settings.event_days,
                    settings.log_days,
                    settings.free_space_floor as i64,
                    settings.log_disk_cap.map(|cap| cap as i64),
                ),
            )?;
            Ok::<_, storage::Error>(())
        };
        let keeping = self.clone();
        let follow = move |(): &()| {
            keeping.0.settings.send_replace(settings);
            // The floor may have changed, so the next request asks again.
            *lock(&keeping.0.sampled) = None;
        };
        self.0.storage.write_then(save, follow).await?;
        tracing::info!(
            ?settings,
            "changed the Retention periods or the limits that protect the disk"
        );
        self.due_by(self.0.clock.now());
        Ok(())
    }

    /// Whether there is less free space than the floor, so that Events and Logs are refused. It is asked of the system at
    /// most once a second. If the system cannot say, nothing is refused for that.
    pub fn is_disk_low(&self) -> bool {
        let available = self.free_space();
        available.is_some_and(|available| available < self.settings().free_space_floor)
    }

    /// How many bytes Warder may still write to the disk, if the system can say. It is asked at most once a second.
    pub fn free_space(&self) -> Option<u64> {
        let now = self.0.clock.now();
        let mut sampled = lock(&self.0.sampled);
        if let Some((at, available)) = *sampled
            && now < at + SAMPLE_FOR
        {
            return available;
        }
        let available = match self.0.disk.available(&self.0.data_dir) {
            Ok(available) => Some(available),
            Err(error) => {
                tracing::warn!(%error, "the free space on the disk could not be read");
                None
            }
        };
        *sampled = Some((now, available));
        let is_low =
            available.is_some_and(|available| available < self.settings().free_space_floor);
        let mut floor = lock(&self.0.floor);
        match is_low {
            true => {
                floor.since = floor.since.or(Some(now));
                floor.last = Some(now);
            }
            false => floor.since = None,
        }
        available
    }

    /// When the free space was found below the floor, since Warder started.
    pub fn floor_reached(&self) -> Reached {
        *lock(&self.0.floor)
    }

    /// When the Log disk cap last made days of Logs go, if it ever did.
    pub fn cap_reached_at(&self) -> Option<Timestamp> {
        *lock(&self.0.cap_reached_at)
    }

    /// Something of `organisation` was stored whose day is `day`. It expires once its Retention period is over, and Logs
    /// can be over the Log disk cap sooner.
    pub fn stored(&self, organisation: i64, what: Stored, day: Day) {
        let settings = self.settings();
        let periods = settings.periods(self.last_limits(organisation));
        let days = match what {
            Stored::Events => periods.event_days,
            Stored::Logs => periods.log_days,
            Stored::Taken => usage::DAYS_OF_HOURS,
        };
        let mut due = expires(day, days);
        if let (Stored::Logs, Some(_)) = (what, settings.log_disk_cap) {
            let now = self.0.clock.now();
            let checked_at = *lock(&self.0.cap_checked_at);
            let cap_due = checked_at.map_or(now, |at| now.max(at + CAP_CHECKED_EVERY));
            due = due.min(cap_due);
        }
        self.due_by(due);
    }

    /// What the Extension last said of the limits of `organisation`. If it was never asked, it is asked now, and if it
    /// cannot answer at once, expiry is due now to ask it.
    fn last_limits(&self, organisation: i64) -> Option<Limits> {
        if let Some(limits) = lock(&self.0.limits).get(&organisation) {
            return *limits;
        }
        let now = self.0.clock.now();
        let limits = match self.0.extension.limits(organisation).at_once() {
            Ok(limits) => limits.ok(),
            Err(_later) => {
                self.due_by(now);
                None
            }
        };
        // Asked again when they change.
        let changes = limits.and_then(|limits| limits.valid_until);
        if let Some(changes) = changes.filter(|at| *at > now) {
            self.due_by(changes);
        }
        lock(&self.0.limits).insert(organisation, limits);
        limits
    }

    /// The Extension now answers otherwise of the limits of `organisation`: what it said last is forgotten, and expiry is
    /// due now, to ask again, delete what is older than the new answer's periods and run again at its `valid_until`.
    pub fn limits_changed(&self, organisation: i64) {
        lock(&self.0.limits).remove(&organisation);
        self.due_by(self.0.clock.now());
    }

    /// The next expiry is due by `time` at the latest.
    fn due_by(&self, time: Timestamp) {
        let mut due = lock(&self.0.due);
        if due.is_none_or(|due| time < due) {
            *due = Some(time);
            self.0.sooner.notify_one();
        }
    }

    fn due(&self) -> Option<Timestamp> {
        *lock(&self.0.due)
    }
}

/// When what is of `day` expires, if it is kept for `days` days: at the start of the day after the last of them.
fn expires(day: Day, days: u32) -> Timestamp {
    day.before(-(i64::from(days) + 1)).starts_at()
}

/// The settings that an Operator saved, or `starting` if none were ever saved.
fn read_settings(main: &Transaction<'_>, starting: Settings) -> rusqlite::Result<Settings> {
    let sql = "SELECT event_days, log_days, free_space_floor, log_disk_cap FROM keeping";
    let found = main
        .query_row(sql, [], |row| {
            Ok(Settings {
                event_days: row.get(0)?,
                log_days: row.get(1)?,
                free_space_floor: row.get::<_, i64>(2)? as u64,
                log_disk_cap: row.get::<_, Option<i64>>(3)?.map(|cap| cap as u64),
            })
        })
        .optional()?;
    Ok(found.unwrap_or(starting))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
