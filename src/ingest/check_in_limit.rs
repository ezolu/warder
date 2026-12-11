use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use jiff::Timestamp;

use crate::Clock;

/// How many Check-ins a Project may send in a minute. No real jobs come near it.
const MOST: u32 = 3000;

const MINUTE: Duration = Duration::from_secs(60);

/// Counts the Check-ins of each Project in memory. A Project that sends too many is refused for a minute from then on.
/// Cloning it gives the same one.
///
/// A minute starts with the first Check-in after the last one. Nothing has to happen when it ends.
#[derive(Clone)]
pub struct CheckInLimit {
    clock: Clock,
    by_project: Arc<Mutex<HashMap<i64, Counted>>>,
}

/// How many came in the minute from `since` on. If they are more than [`MOST`], the first that was too many came then.
struct Counted {
    since: Timestamp,
    count: u32,
}

impl CheckInLimit {
    pub fn new(clock: Clock) -> Self {
        Self {
            clock,
            by_project: Arc::default(),
        }
    }

    /// Counts a Check-in of `project`. If it is too many, returns in how many seconds it can send more.
    pub fn count(&self, project: i64) -> Result<(), u32> {
        let by_project = self.by_project.lock();
        let mut by_project = by_project.unwrap_or_else(PoisonError::into_inner);
        // Asked for here, so that it goes back only if the system's clock was set back. Then a new minute starts.
        let now = self.clock.now();
        let counted = by_project.entry(project).or_insert(Counted {
            since: now,
            count: 0,
        });
        let passed = Duration::try_from(now.duration_since(counted.since)).ok();
        let mut left = passed.map_or(Duration::ZERO, |passed| MINUTE.saturating_sub(passed));
        if left.is_zero() {
            (counted.since, counted.count) = (now, 0);
        }
        if counted.count < MOST {
            counted.count += 1;
            return Ok(());
        }
        if counted.count == MOST {
            (counted.since, counted.count) = (now, MOST + 1);
            left = MINUTE;
        }
        let seconds = left.as_secs() + u64::from(left.subsec_nanos() > 0);
        Err(u32::try_from(seconds).expect("at most a minute"))
    }
}
