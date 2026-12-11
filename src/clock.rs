//! Time, passed in.
//!
//! Nothing in Warder reads the system's time or sleeps on it except through a [`Clock`], so a test
//! can move time and see what follows. `clippy.toml` refuses the calls that would go around it.

use std::{
    collections::BTreeSet,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use jiff::Timestamp;
use tokio::sync::watch;

/// Says what time it is, and wakes a task when a time comes. Cloning it gives the same clock.
#[derive(Clone, Debug)]
pub struct Clock(Source);

#[derive(Clone, Debug)]
enum Source {
    System,
    Manual(ManualClock),
}

impl Clock {
    /// The system's clock.
    pub fn system() -> Self {
        Self(Source::System)
    }

    pub fn now(&self) -> Timestamp {
        match &self.0 {
            #[expect(clippy::disallowed_methods, reason = "this is the clock")]
            Source::System => Timestamp::now(),
            Source::Manual(clock) => clock.now(),
        }
    }

    /// Returns once it is `deadline` or later; at once if it already is.
    ///
    /// There is no way to sleep for a duration, on purpose: work that is due at a stored time is
    /// still right after a restart, and a test that moves the clock cannot race with it. If the
    /// system's clock is set forward during a long sleep, the sleep ends late by as much.
    pub async fn sleep_until(&self, deadline: Timestamp) {
        match &self.0 {
            Source::System => {
                // Asked again after each sleep, as the system's clock may have been set back.
                while let Ok(left) = Duration::try_from(deadline.duration_since(self.now()))
                    && !left.is_zero()
                {
                    #[expect(clippy::disallowed_methods, reason = "this is the clock")]
                    tokio::time::sleep(left).await;
                }
            }
            Source::Manual(clock) => clock.sleep_until(deadline, &clock.0.sleeps).await,
        }
    }

    /// The same, for upkeep that is due long after whatever woke it, such as the expiry of data. A test of other work can
    /// leave it aside: [`ManualClock::deadlines`] does not list it.
    pub async fn sleep_for_upkeep_until(&self, deadline: Timestamp) {
        match &self.0 {
            Source::System => self.sleep_until(deadline).await,
            Source::Manual(clock) => clock.sleep_until(deadline, &clock.0.upkeep).await,
        }
    }
}

/// A clock for tests, which stands still until it is moved. Cloning it gives the same clock.
#[derive(Clone, Debug)]
pub struct ManualClock(Arc<Manual>);

#[derive(Debug)]
struct Manual {
    now: watch::Sender<Timestamp>,
    /// The deadline of every sleep under way, with a number that tells equal ones apart.
    sleeps: watch::Sender<BTreeSet<(Timestamp, u64)>>,
    /// The same for upkeep.
    upkeep: watch::Sender<BTreeSet<(Timestamp, u64)>>,
    next_sleep: AtomicU64,
}

impl ManualClock {
    pub fn new(now: Timestamp) -> Self {
        Self(Arc::new(Manual {
            now: watch::Sender::new(now),
            sleeps: watch::Sender::default(),
            upkeep: watch::Sender::default(),
            next_sleep: AtomicU64::new(0),
        }))
    }

    /// The clock to pass to a server.
    pub fn clock(&self) -> Clock {
        Clock(Source::Manual(self.clone()))
    }

    pub fn now(&self) -> Timestamp {
        *self.0.now.borrow()
    }

    /// Moves time forward in one step, and wakes every sleep that is then due.
    ///
    /// What the woken tasks do has not happened yet when this returns.
    pub fn advance(&self, by: Duration) {
        self.0.now.send_modify(|now| *now += by);
    }

    /// The times that something is now waiting for, earliest first, but for upkeep. An idle server has none.
    pub fn deadlines(&self) -> Vec<Timestamp> {
        self.waiting(&self.0.sleeps)
    }

    /// The times that upkeep is now waiting for, such as the expiry of data, earliest first.
    pub fn upkeep_deadlines(&self) -> Vec<Timestamp> {
        self.waiting(&self.0.upkeep)
    }

    fn waiting(&self, sleeps: &watch::Sender<BTreeSet<(Timestamp, u64)>>) -> Vec<Timestamp> {
        let now = self.now();
        let sleeps = sleeps.borrow();
        // A sleep that is due stays listed until its task has run.
        let waiting = sleeps.iter().map(|(deadline, _)| *deadline);
        waiting.filter(|deadline| *deadline > now).collect()
    }

    /// Waits until something sleeps on this clock, and returns the earliest time it waits for.
    pub async fn next_deadline(&self) -> Timestamp {
        let mut sleeps = self.0.sleeps.subscribe();
        loop {
            sleeps.mark_unchanged();
            if let Some(deadline) = self.deadlines().first() {
                return *deadline;
            }
            // Cannot fail: `self` holds the sender.
            let _ = sleeps.changed().await;
        }
    }

    /// Waits until something sleeps until `deadline` on this clock, but for upkeep.
    pub async fn until_sleeping_until(&self, deadline: Timestamp) {
        let mut sleeps = self.0.sleeps.subscribe();
        // Cannot fail: `self` holds the sender.
        let _ = sleeps
            .wait_for(|sleeps| sleeps.iter().any(|(at, _)| *at == deadline))
            .await;
    }

    async fn sleep_until(
        &self,
        deadline: Timestamp,
        listed: &watch::Sender<BTreeSet<(Timestamp, u64)>>,
    ) {
        struct Sleep<'a>(
            &'a watch::Sender<BTreeSet<(Timestamp, u64)>>,
            (Timestamp, u64),
        );
        impl Drop for Sleep<'_> {
            fn drop(&mut self) {
                self.0.send_modify(|sleeps| {
                    sleeps.remove(&self.1);
                });
            }
        }

        let number = self.0.next_sleep.fetch_add(1, Ordering::Relaxed);
        let sleep = Sleep(listed, (deadline, number));
        let mut now = self.0.now.subscribe();
        listed.send_modify(|sleeps| {
            sleeps.insert(sleep.1);
        });
        // Cannot fail: `self` holds the sender.
        let _ = now.wait_for(|now| *now >= deadline).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_systems_clock_wakes_a_sleep_when_its_time_has_come() {
        let clock = Clock::system();
        let deadline = clock.now() + Duration::from_millis(50);
        clock.sleep_until(deadline).await;
        assert!(clock.now() >= deadline);
        // Already past.
        clock.sleep_until(Timestamp::UNIX_EPOCH).await;
    }

    #[tokio::test]
    async fn a_sleep_that_is_given_up_is_no_longer_waited_for() {
        let manual = ManualClock::new(Timestamp::UNIX_EPOCH);
        let clock = manual.clock();
        let soon = manual.now() + Duration::from_secs(1);
        let later = manual.now() + Duration::from_secs(2);
        tokio::select! {
            biased;
            () = clock.sleep_until(later) => unreachable!(),
            () = clock.sleep_until(soon) => unreachable!(),
            () = async {
                assert_eq!(manual.next_deadline().await, soon);
                assert_eq!(manual.deadlines(), [soon, later]);
            } => {}
        }
        assert_eq!(manual.deadlines(), []);
    }
}
