use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use jiff::Timestamp;
use rusqlite::Transaction;

use crate::{Clock, storage};

const MINUTE: Duration = Duration::from_secs(60);

/// The Project sent as many Events as it may, and can send more in so many seconds.
#[derive(Debug, PartialEq)]
pub struct OverLimit {
    pub seconds: u32,
}

/// The Projects with a Rate limit, by id, and how much of it they have used. Cloning it gives the
/// same one. Only the writer changes the limits, right after each commit.
///
/// A minute starts with the first Event after the last one. Nothing has to happen when it ends.
#[derive(Clone)]
pub struct RateLimits {
    clock: Clock,
    used: Arc<Mutex<HashMap<i64, Used>>>,
}

struct Used {
    limit: u32,
    /// How many Events were taken since then.
    taken: u32,
    since: Timestamp,
}

impl RateLimits {
    pub fn load(transaction: &Transaction<'_>, clock: Clock) -> Result<Self, storage::Error> {
        let sql = "SELECT id, rate_limit FROM projects WHERE rate_limit IS NOT NULL";
        let mut query = transaction.prepare(sql)?;
        let limits = query.query_map([], |row| Ok((row.get(0)?, Used::new(row.get(1)?))))?;
        let used = limits.collect::<Result<_, _>>()?;
        Ok(Self {
            clock,
            used: Arc::new(Mutex::new(used)),
        })
    }

    /// What was already sent in this minute counts for the new limit too.
    pub fn set(&self, project: i64, limit: Option<u32>) {
        let mut used = self.used();
        match limit {
            Some(limit) => used.entry(project).or_insert(Used::new(limit)).limit = limit,
            None => drop(used.remove(&project)),
        }
    }

    /// Whether the Project may send `events` more. If so, they are counted.
    pub fn take(&self, project: i64, events: u32) -> Result<(), OverLimit> {
        let mut used = self.used();
        let Some(used) = used.get_mut(&project) else {
            return Ok(());
        };
        // Asked for here, so that it goes back only if the system's clock was set back. Then a new
        // minute starts.
        let now = self.clock.now();
        let passed = Duration::try_from(now.duration_since(used.since)).ok();
        let left = passed.and_then(|passed| MINUTE.checked_sub(passed));
        let left = left.filter(|left| !left.is_zero());
        if let Some(left) = left
            && used.taken >= used.limit
        {
            let seconds = left.as_secs() + u64::from(left.subsec_nanos() > 0);
            return Err(OverLimit {
                seconds: u32::try_from(seconds).expect("at most a minute"),
            });
        }
        if events > 0 {
            if left.is_none() {
                (used.since, used.taken) = (now, 0);
            }
            used.taken += events;
        }
        Ok(())
    }

    fn used(&self) -> MutexGuard<'_, HashMap<i64, Used>> {
        self.used.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Used {
    fn new(limit: u32) -> Self {
        Self {
            limit,
            taken: 0,
            since: Timestamp::UNIX_EPOCH,
        }
    }
}
