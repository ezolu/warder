//! How many wrong guesses were tried, of codes for 2FA or of passwords, and how long the next has to wait.
//!
//! A guess is counted as wrong before anyone looks whether it is, so that many that come at once are all counted, and
//! the count is forgotten once one is right. They are in memory: only someone who can restart Warder can clear them.

use std::{
    collections::HashMap,
    hash::Hash,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use jiff::Timestamp;

/// How many guesses are free, and how long the waits after them are.
pub(super) struct Steps {
    /// How many wrong ones may be tried before the first wait.
    pub free: u32,
    /// The wait after the first wrong one beyond those. Each further one doubles it.
    pub first: Duration,
    pub longest: Duration,
    /// How many counts are kept at most, so that guesses for ever new keys cannot fill the memory. Past that, the one
    /// guessed least recently is forgotten.
    pub room: usize,
}

/// After a day without a guess, the count starts again.
const FORGOTTEN_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

pub(super) struct Guesses<K> {
    all: Arc<Mutex<HashMap<K, Tried>>>,
    steps: &'static Steps,
}

impl<K> Clone for Guesses<K> {
    fn clone(&self) -> Self {
        Self {
            all: Arc::clone(&self.all),
            steps: self.steps,
        }
    }
}

struct Tried {
    wrong: u32,
    last: Timestamp,
    wait_until: Timestamp,
}

/// What may be done with a guess.
pub(super) enum Guess {
    /// Look whether it is right.
    Look,
    /// The same, but this is the `.0`th wrong one in a row if it is wrong, and the next has to wait: worth a warning.
    LookAndWarn(u32),
    /// Do not look at it at all.
    Wait,
}

impl<K: Hash + Eq + Clone> Guesses<K> {
    pub fn new(steps: &'static Steps) -> Self {
        Self {
            all: Arc::default(),
            steps,
        }
    }

    /// Counts a guess for `key` as wrong, and says whether it may be looked at.
    pub fn count(&self, key: &K, now: Timestamp) -> Guess {
        let mut all = self.all.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|_, tried| tried.last + FORGOTTEN_AFTER > now);
        if !all.contains_key(key) && all.len() >= self.steps.room {
            let least_recent = all.iter().min_by_key(|(_, tried)| tried.last);
            if let Some(least_recent) = least_recent.map(|(key, _)| key.clone()) {
                all.remove(&least_recent);
            }
        }
        let tried = all.entry(key.clone()).or_insert(Tried {
            wrong: 0,
            last: now,
            wait_until: now,
        });
        if tried.wait_until > now {
            return Guess::Wait;
        }
        tried.wrong += 1;
        tried.last = now;
        let Some(further) = tried.wrong.checked_sub(self.steps.free) else {
            return Guess::Look;
        };
        let wait = self
            .steps
            .first
            .saturating_mul(2_u32.saturating_pow(further));
        tried.wait_until = now + wait.min(self.steps.longest);
        Guess::LookAndWarn(tried.wrong)
    }

    /// Forgets the count for `key`, as a guess was right.
    pub fn forget(&self, key: &K) {
        let mut all = self.all.lock().unwrap_or_else(PoisonError::into_inner);
        all.remove(key);
    }
}
