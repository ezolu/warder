//! Tells those who watch Logs which ones were just stored.
//!
//! Only their positions are handed on, and only if someone watches. Whoever watches reads the Logs themselves,
//! so a search finds the same here as anywhere else, and storing never waits for a slow reader.

use std::{
    collections::VecDeque,
    mem,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use tokio::sync::watch;

use super::Position;
use crate::{room::Sharing, storage::LogFile};

/// How many can watch at the same time in an installation. Each can take some 100 KB of memory. Where there are many
/// Organisations, they share them by ingest's rule (ADR 0014): one may start to watch only while it watches fewer than are
/// still free, so one alone has at most half.
const MOST_WATCHES: usize = 50;

/// How many Logs wait for one who watches. If more arrive before they are read, the first are left out.
const MOST_WAITING: usize = 5000;

/// Everyone who watches now. Cloning it gives the same.
#[derive(Clone)]
pub struct Live(Arc<Mutex<Watches>>);

struct Watches {
    all: Vec<Watching>,
    is_closed: bool,
    sharing: Sharing,
}

impl Default for Live {
    fn default() -> Self {
        Self::new(Sharing::Projects)
    }
}

#[derive(Clone)]
struct Watching {
    organisation_id: i64,
    /// `None` for all Projects of the Organisation.
    project_id: Option<i64>,
    arrivals: Arc<watch::Sender<Arrivals>>,
}

impl Watching {
    fn includes(&self, organisation_id: i64, project_id: i64) -> bool {
        self.organisation_id == organisation_id
            && self.project_id.is_none_or(|only| only == project_id)
    }
}

struct Arrivals {
    /// Whether Logs may have been stored without being told.
    start_from_newest: bool,
    /// In the order in which they were stored.
    positions: VecDeque<Position>,
    has_dropped: bool,
    is_closed: bool,
}

/// What to read for someone who watches.
pub enum New {
    /// The newest Logs that there are. This comes first.
    Newest,
    Stored {
        /// Those that arrived, whether the search finds them or not.
        positions: Vec<Position>,
        /// Whether there were so many that others are missing.
        has_dropped: bool,
    },
}

impl Live {
    /// Shared as `sharing` says: among Organisations first, where there are many.
    pub fn new(sharing: Sharing) -> Self {
        Self(Arc::new(Mutex::new(Watches {
            all: Vec::new(),
            is_closed: false,
            sharing,
        })))
    }

    fn lock(&self) -> MutexGuard<'_, Watches> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Returns `None` if too many watch already.
    pub fn watch(&self, organisation_id: i64, project_id: Option<i64>) -> Option<Watch> {
        let mut watches = self.lock();
        let free = MOST_WATCHES.saturating_sub(watches.all.len());
        let is_full = match watches.sharing {
            Sharing::Projects => free == 0,
            Sharing::Organisations => {
                let all = watches.all.iter();
                let own = all
                    .filter(|it| it.organisation_id == organisation_id)
                    .count();
                own >= free
            }
        };
        if is_full {
            return None;
        }
        let arrivals = Arrivals {
            start_from_newest: true,
            positions: VecDeque::new(),
            has_dropped: false,
            is_closed: watches.is_closed,
        };
        let watching = Watching {
            organisation_id,
            project_id,
            arrivals: Arc::new(watch::Sender::new(arrivals)),
        };
        watches.all.push(watching.clone());
        Some(Watch {
            live: self.clone(),
            arrivals: watching.arrivals,
        })
    }

    /// Whether someone wants to know which Logs are stored in `file`.
    pub fn is_watched(&self, organisation_id: i64, file: LogFile) -> bool {
        let watches = self.lock();
        let mut all = watches.all.iter();
        all.any(|it| it.includes(organisation_id, file.project_id))
    }

    /// Wakes those who watch, once Logs are on disk. `ids` are those of the rows, or `None` if nobody watched
    /// when they were about to be stored. Whoever came since then may have read the file too early.
    pub fn stored(&self, organisation_id: i64, file: LogFile, ids: Option<&[i64]>) {
        if ids.is_some_and(<[_]>::is_empty) {
            return;
        }
        let LogFile { project_id, day } = file;
        let watches = self.lock();
        let all = watches.all.iter();
        for watching in all.filter(|it| it.includes(organisation_id, project_id)) {
            watching.arrivals.send_modify(|arrivals| {
                let Some(ids) = ids else {
                    arrivals.start_from_newest = true;
                    return;
                };
                let positions = &mut arrivals.positions;
                positions.extend(ids.iter().map(|id| Position {
                    day,
                    id: *id,
                    project_id,
                }));
                let too_many = positions.len().saturating_sub(MOST_WAITING);
                positions.drain(..too_many);
                arrivals.has_dropped |= too_many > 0;
            });
        }
    }

    /// Ends it for everyone who watches, and for whoever comes later.
    pub fn close(&self) {
        let mut watches = self.lock();
        watches.is_closed = true;
        for watching in &watches.all {
            let close = |arrivals: &mut Arrivals| arrivals.is_closed = true;
            watching.arrivals.send_modify(close);
        }
    }
}

/// One who watches, until this is dropped.
pub struct Watch {
    live: Live,
    arrivals: Arc<watch::Sender<Arrivals>>,
}

impl Watch {
    /// Returns once there is something to take.
    pub async fn arrived(&self) {
        let has_some = |it: &Arrivals| it.start_from_newest || !it.positions.is_empty();
        self.until(has_some).await;
    }

    /// Returns once the server is about to stop.
    pub async fn closed(&self) {
        self.until(|arrivals| arrivals.is_closed).await;
    }

    async fn until(&self, holds: impl FnMut(&Arrivals) -> bool) {
        // Cannot fail: `self` holds the sender.
        let _ = self.arrivals.subscribe().wait_for(holds).await;
    }

    pub fn take(&self) -> New {
        let mut new = New::Newest;
        self.arrivals.send_if_modified(|arrivals| {
            if !mem::take(&mut arrivals.start_from_newest) {
                new = New::Stored {
                    positions: mem::take(&mut arrivals.positions).into(),
                    has_dropped: mem::take(&mut arrivals.has_dropped),
                };
            }
            // There is nothing to wake anyone for.
            false
        });
        new
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let mut watches = self.live.lock();
        let is_other = |it: &Watching| !Arc::ptr_eq(&it.arrivals, &self.arrivals);
        watches.all.retain(is_other);
    }
}
