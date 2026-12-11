//! Whether processing gets on with the Backlog, kept in memory as it changes, so that whoever asks reads nothing.
//!
//! Processing hands out the oldest envelope of each Project in turns, and the oldest of all is the first of its Project.
//! So while processing gets on, the oldest envelope changes within a few rounds: it is stored, set aside after three
//! tries, or purged. A long Purge or expiry gives the writer back between small steps, so processing gets on meanwhile.
//! If the oldest stays the oldest for long, nothing gets on: processing has stopped, or waits for a disk that fails.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension};

use super::{Error, timestamp};
use crate::Clock;

/// The envelope that has waited longest in the Backlog.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Oldest {
    id: i64,
    /// When it arrived.
    pub received_at: Timestamp,
    /// Since when it has been the oldest: since it arrived, the one before it left, or Warder started.
    pub since: Timestamp,
}

#[derive(Default)]
struct State {
    oldest: Option<Oldest>,
    /// Since when storing has failed because of the disk, if it does.
    disk_fails_since: Option<Timestamp>,
}

/// Cloning it gives the same one.
#[derive(Clone)]
pub(super) struct Progress {
    clock: Clock,
    state: Arc<Mutex<State>>,
}

impl Progress {
    /// Starts with what waits in `backlog` already, as if it had arrived now.
    pub fn new(backlog: &Connection, clock: &Clock) -> Result<Self, Error> {
        let progress = Self {
            clock: clock.clone(),
            state: Arc::default(),
        };
        progress.look_again(backlog)?;
        Ok(progress)
    }

    pub fn oldest(&self) -> Option<Oldest> {
        self.state().oldest
    }

    pub fn disk_fails_since(&self) -> Option<Timestamp> {
        self.state().disk_fails_since
    }

    /// Envelopes were saved. Only the first matters, if the Backlog was empty.
    pub fn saved(&self, backlog: &Connection) {
        if self.state().oldest.is_none() {
            self.or_log(backlog);
        }
    }

    /// The envelopes with the ids `left` left the Backlog.
    pub fn left(&self, backlog: &Connection, left: &[i64]) {
        let oldest = self.state().oldest;
        if oldest.is_some_and(|oldest| left.contains(&oldest.id)) {
            self.or_log(backlog);
        }
    }

    /// Envelopes left the Backlog, whichever they were.
    pub fn some_left(&self, backlog: &Connection) {
        self.or_log(backlog);
    }

    /// Storing failed because of the disk, or worked again.
    pub fn disk_failed(&self, fails: bool) {
        let mut state = self.state();
        state.disk_fails_since = match fails {
            true => state.disk_fails_since.or(Some(self.clock.now())),
            false => None,
        };
    }

    fn or_log(&self, backlog: &Connection) {
        if let Err(error) = self.look_again(backlog) {
            tracing::warn!(%error, "the oldest envelope in the Backlog could not be found");
        }
    }

    /// Finds the oldest envelope again. If it is the same, it has been the oldest since then.
    fn look_again(&self, backlog: &Connection) -> Result<(), Error> {
        let sql = "SELECT id, received_at FROM envelopes ORDER BY id LIMIT 1";
        let now = self.clock.now();
        let found = backlog
            .prepare_cached(sql)?
            .query_row([], |row| {
                // A damaged time does not keep it from being processed, or set aside.
                let received_at = timestamp(1, row.get(1)?).unwrap_or(now);
                Ok((row.get(0)?, received_at))
            })
            .optional()?;
        let mut state = self.state();
        state.oldest = found.map(|(id, received_at)| match state.oldest {
            Some(oldest) if oldest.id == id => oldest,
            _ => Oldest {
                id,
                received_at,
                since: now,
            },
        });
        Ok(())
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
