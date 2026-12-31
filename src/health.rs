//! Whether Warder itself is well, for the Operator (ADRs 0014, 0015 and 0018), and for an outside check through `/up`.
//!
//! Nothing here is measured while nobody looks and nothing arrives: what changes as data arrives is counted in memory as
//! it arrives, and the rest is read when someone asks. Nothing has a timer.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use jiff::Timestamp;
use rusqlite::{OptionalExtension, Transaction};

use crate::{
    Clock,
    backups::{self, Backups},
    keeping::{Keeping, Reached},
    losses::{Loss, Losses, Reason},
    mailer::{Mailer, Trouble},
    notifications::{Channels, ServerHeldBack},
    storage::{self, Storage},
};

/// How long the oldest envelope in the Backlog may stay the oldest before processing counts as stuck.
///
/// Processing hands out the oldest envelope of each Project in turns, so while it gets on, the oldest of all leaves
/// within a few rounds: stored, set aside after three tries a second apart, or purged. A long Purge or expiry gives the
/// writer back between small steps (ADRs 0008 and 0013), so processing gets on meanwhile, and what waited while Warder
/// did not run counts from its start. What stops it is processing that no longer runs, or a disk that fails: that is
/// tried again every 10 seconds, and what waits stays in the Backlog for as long as it lasts (ADR 0015), so the Operator
/// has to know.
const STUCK_AFTER: Duration = Duration::from_secs(60);

/// How many seconds what was taken is counted for.
const MINUTE: i64 = 60;

/// Refusals that say that the server could not take data, rather than what its senders did.
const OF_THE_SERVER: [Reason; 3] = [Reason::NoRoom, Reason::LowDisk, Reason::NotSaved];

/// For how long the Log disk cap needs attention once it made Logs go.
const CAP_NEEDS_ATTENTION: Duration = Duration::from_secs(24 * 60 * 60);

/// Cloning it is cheap, and gives the same one.
#[derive(Clone)]
pub struct Health {
    storage: Storage,
    clock: Clock,
    keeping: Keeping,
    losses: Losses,
    channels: Channels,
    mailer: Mailer,
    backups: Backups,
    taken: Taken,
}

/// How much was taken in each of the last 60 seconds: Events, Logs and Check-ins. Cloning it gives the same one.
#[derive(Clone)]
pub struct Taken(Arc<Mutex<[Second; MINUTE as usize]>>);

/// A second, as a number since 1970, and how many Events, Logs and Check-ins were taken in it.
type Second = (i64, [i64; 3]);

impl Default for Taken {
    fn default() -> Self {
        Self(Arc::new(Mutex::new([(0, [0; 3]); MINUTE as usize])))
    }
}

/// What Warder took in the last minute.
#[derive(Clone, Copy, Debug, Default)]
pub struct TakenLately {
    pub events: i64,
    pub logs: i64,
    pub check_ins: i64,
}

impl Taken {
    /// Counts what was answered `200` at `now`.
    pub fn add(&self, now: Timestamp, events: i64, logs: i64, check_ins: i64) {
        let second = now.as_second();
        let mut seconds = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (at, counts) = &mut seconds[second.rem_euclid(MINUTE) as usize];
        if *at != second {
            *at = second;
            *counts = [0; 3];
        }
        for (count, more) in counts.iter_mut().zip([events, logs, check_ins]) {
            *count = count.saturating_add(more);
        }
    }

    /// What was taken in the minute up to `now`.
    fn lately(&self, now: Timestamp) -> TakenLately {
        let second = now.as_second();
        let seconds = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut sum = [0_i64; 3];
        let minute = second - MINUTE + 1..=second;
        for (_, counts) in seconds.iter().filter(|(at, _)| minute.contains(at)) {
            for (sum, count) in sum.iter_mut().zip(counts) {
                *sum = sum.saturating_add(*count);
            }
        }
        let [events, logs, check_ins] = sum;
        TakenLately {
            events,
            logs,
            check_ins,
        }
    }
}

/// How processing gets on.
#[derive(Clone, Copy, Debug)]
pub enum State {
    /// Nothing waits.
    UpToDate,
    /// Something waits, and processing gets on with it.
    Working,
    /// Nothing has left the Backlog since then, as storing fails because of the disk.
    WaitsForTheDisk { since: Timestamp },
    /// Nothing has left the Backlog since then, for no reason that Warder knows.
    Stuck { since: Timestamp },
}

impl State {
    pub fn is_stuck(self) -> bool {
        matches!(self, Self::WaitsForTheDisk { .. } | Self::Stuck { .. })
    }
}

/// All that the Operator's page shows.
pub struct Report {
    pub state: State,
    /// What the Backlog holds and may hold, in bytes: of Check-ins, and of the rest.
    pub backlog: [(usize, usize); 2],
    /// When the envelope that has waited longest arrived.
    pub oldest: Option<Timestamp>,
    pub taken: TakenLately,
    /// By the names of the Projects, each with its id and its name.
    pub refused: Vec<(i64, String, Loss<Reason>)>,
    pub set_aside: storage::SetAside,
    /// The names of the Projects of what was set aside, by their ids. A purged one has none.
    pub names: HashMap<i64, String>,
    /// Whether the damaged file of an earlier Backlog is kept beside it.
    pub damaged_backlog: bool,
    /// In bytes, if the system says.
    pub free_space: Option<u64>,
    pub free_space_floor: u64,
    pub floor: Reached,
    pub log_disk_cap: Option<u64>,
    pub cap_reached_at: Option<Timestamp>,
    /// What the process takes in memory, in bytes, if the system says.
    pub memory: Option<u64>,
    pub muted_since: Option<Timestamp>,
    pub notifications: ServerHeldBack,
    /// Why email is off although a mail server is set in Settings, if it is.
    pub email_off: Option<Trouble>,
    pub backups: backups::Report,
    /// What of it needs attention, the most urgent first.
    pub attention: Vec<Attention>,
}

/// Something that needs the Operator's attention.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Attention {
    Stuck,
    DiskLow,
    CapReached,
    Refused,
    SetAside,
    DamagedBacklog,
    BackupFailed,
    /// A mail server is set in Settings, but its settings cannot be used, so email is off.
    EmailOff(Trouble),
    MailServer,
    Provider,
    Muted,
}

impl Attention {
    /// In words that can follow one another.
    pub fn words(self) -> &'static str {
        match self {
            Self::Stuck => "Processing is stuck.",
            Self::DiskLow => "The disk is below the free-space floor.",
            Self::CapReached => "The Log disk cap made Logs go.",
            Self::Refused => "Data was refused because the server could not take it.",
            Self::SetAside => "Data was set aside.",
            Self::DamagedBacklog => "The Backlog was damaged.",
            Self::BackupFailed => "The last backup failed.",
            Self::EmailOff(Trouble::Password) => {
                "Email is off until the mail server’s password is entered again in Settings."
            }
            Self::EmailOff(Trouble::Encryption) => {
                "Email is off, as encrypted connections cannot be prepared."
            }
            Self::MailServer => "The mail server fails.",
            Self::Provider => "A provider limits this server.",
            Self::Muted => "All Notifications are muted.",
        }
    }
}

/// What decides whether something needs attention.
struct Signs<'a> {
    state: State,
    floor: Reached,
    cap_reached_at: Option<Timestamp>,
    has_refused: bool,
    has_set_aside: bool,
    damaged_backlog: bool,
    notifications: &'a ServerHeldBack,
    muted_since: Option<Timestamp>,
    backup_failed: bool,
    email_off: Option<Trouble>,
}

impl Signs<'_> {
    fn attention(&self, now: Timestamp) -> Vec<Attention> {
        let cap_lately = (self.cap_reached_at).is_some_and(|at| now < at + CAP_NEEDS_ATTENTION);
        let notifications = self.notifications;
        let email_is_off = |why| (self.email_off == Some(why), Attention::EmailOff(why));
        [
            (self.state.is_stuck(), Attention::Stuck),
            (self.floor.since.is_some(), Attention::DiskLow),
            (cap_lately, Attention::CapReached),
            (self.has_refused, Attention::Refused),
            (self.has_set_aside, Attention::SetAside),
            (self.damaged_backlog, Attention::DamagedBacklog),
            (self.backup_failed, Attention::BackupFailed),
            email_is_off(Trouble::Password),
            email_is_off(Trouble::Encryption),
            // Without a mail server, none fails.
            (
                notifications.mail_server.is_some() && self.email_off.is_none(),
                Attention::MailServer,
            ),
            (!notifications.providers.is_empty(), Attention::Provider),
            (self.muted_since.is_some(), Attention::Muted),
        ]
        .into_iter()
        .filter_map(|(needs, attention)| needs.then_some(attention))
        .collect()
    }
}

impl Health {
    pub fn new(
        storage: Storage,
        clock: Clock,
        keeping: Keeping,
        losses: Losses,
        (channels, mailer): (Channels, Mailer),
        backups: Backups,
        taken: Taken,
    ) -> Self {
        Self {
            storage,
            clock,
            keeping,
            losses,
            channels,
            mailer,
            backups,
            taken,
        }
    }

    /// How processing gets on. This reads nothing.
    pub fn state(&self) -> State {
        let now = self.clock.now();
        let Some(oldest) = self.storage.oldest_waiting() else {
            return State::UpToDate;
        };
        if now < oldest.since + STUCK_AFTER {
            return State::Working;
        }
        match self.storage.disk_fails_since() {
            Some(since) => State::WaitsForTheDisk {
                since: since.max(oldest.since),
            },
            None => State::Stuck {
                since: oldest.since,
            },
        }
    }

    /// Whether nothing has left the Backlog for a while, although something waits there. This reads nothing.
    pub fn is_stuck(&self) -> bool {
        self.state().is_stuck()
    }

    /// All that the Operator's page shows. It reads a few small things, and asks the system for the free space on the
    /// disk and the memory of the process.
    pub async fn report(&self) -> Result<Report, storage::Error> {
        let now = self.clock.now();
        let settings = self.keeping.settings();
        let refused = self.losses.refused_everywhere().await?;
        let set_aside = self.storage.set_aside().await?;
        let names = self
            .names(set_aside.last.iter().map(|one| one.project_id).collect())
            .await?;
        let notifications = self.channels.held_back_everywhere().await?;
        let mut report = Report {
            state: self.state(),
            backlog: self.storage.backlog_held(),
            oldest: (self.storage.oldest_waiting()).map(|oldest| oldest.received_at),
            taken: self.taken.lately(now),
            damaged_backlog: self.storage.has_damaged_backlog().await?,
            free_space: self.keeping.free_space(),
            free_space_floor: settings.free_space_floor,
            floor: self.keeping.floor_reached(),
            log_disk_cap: settings.log_disk_cap,
            cap_reached_at: self.keeping.cap_reached_at(),
            memory: memory(),
            muted_since: self.channels.muted_since(),
            refused,
            set_aside,
            names,
            notifications,
            email_off: self.mailer.settings().trouble(),
            backups: self.backups.report(),
            attention: Vec::new(),
        };
        let has_refused =
            (report.refused.iter()).any(|(.., loss)| OF_THE_SERVER.contains(&loss.reason));
        let signs = Signs {
            state: report.state,
            floor: report.floor,
            cap_reached_at: report.cap_reached_at,
            has_refused,
            has_set_aside: report.set_aside.envelopes > 0,
            damaged_backlog: report.damaged_backlog,
            notifications: &report.notifications,
            muted_since: report.muted_since,
            backup_failed: report.backups.status.failed.is_some(),
            email_off: report.email_off,
        };
        report.attention = signs.attention(now);
        Ok(report)
    }

    /// The names of the Projects with the ids `projects`.
    async fn names(&self, projects: Vec<i64>) -> Result<HashMap<i64, String>, storage::Error> {
        let find = move |main: &Transaction<'_>| {
            let mut query = main.prepare_cached("SELECT name FROM projects WHERE id = ?1")?;
            let mut names = HashMap::new();
            for project in projects {
                let name = query.query_row([project], |row| row.get(0)).optional()?;
                if let Some(name) = name {
                    names.insert(project, name);
                }
            }
            Ok::<_, storage::Error>(names)
        };
        self.storage.read(find).await
    }

    /// What needs the Operator's attention, the most urgent first, for the Dashboard. It reads less than
    /// [`Health::report`].
    pub async fn attention(&self) -> Result<Vec<Attention>, storage::Error> {
        // So that the floor is known, also if nothing arrived lately.
        self.keeping.free_space();
        let notifications = self.channels.held_back_everywhere().await?;
        let signs = Signs {
            state: self.state(),
            floor: self.keeping.floor_reached(),
            cap_reached_at: self.keeping.cap_reached_at(),
            has_refused: self.losses.has_refused_lately(&OF_THE_SERVER).await?,
            has_set_aside: self.storage.has_set_aside().await?,
            damaged_backlog: self.storage.has_damaged_backlog().await?,
            notifications: &notifications,
            muted_since: self.channels.muted_since(),
            backup_failed: self.backups.report().status.failed.is_some(),
            email_off: self.mailer.settings().trouble(),
        };
        Ok(signs.attention(self.clock.now()))
    }
}

/// What the process takes in memory now, in bytes: its resident set, as the system counts it. Only Linux says it
/// without code that the compiler cannot check, and Warder's releases are for Linux.
fn memory() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|line| line.starts_with("VmRSS:"))?;
    let kib = line
        .trim_start_matches("VmRSS:")
        .trim()
        .strip_suffix("kB")?;
    kib.trim().parse::<u64>().ok()?.checked_mul(1024)
}
