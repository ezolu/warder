//! What Warder may not have heard yet, or never will: the requests that can hold a Check-in and are not recorded, and
//! when Check-ins were refused. Without it, a job could be reported missed because Warder was behind (ADR 0001).
//!
//! All of it is in memory. What has to outlast a restart is stored by [`crate::cron_monitors`].

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use jiff::Timestamp;
use tokio::sync::Notify;

use crate::Clock;

/// Two refusals that are no further apart are kept as one.
const APART: Duration = Duration::from_secs(60);

/// How many refusals are kept for a Project until they are stored. Beyond that, the oldest become one.
const MOST_REFUSED: usize = 100;

/// Cloning it gives the same one.
#[derive(Clone)]
pub struct Listening(Arc<Shared>);

struct Shared {
    clock: Clock,
    state: Mutex<State>,
    /// Holds a permit once a Project that was waited for has caught up.
    caught_up: Notify,
}

#[derive(Default)]
struct State {
    /// When each request arrived that is not over, and whose Check-ins are not in the Backlog, with a number that tells
    /// equal times apart.
    unsaved: BTreeSet<(Timestamp, u64)>,
    next_number: u64,
    /// How many arrived when, by the id of the Project: those requests, and what is in the Backlog.
    unrecorded: HashMap<i64, BTreeMap<Timestamp, usize>>,
    /// By the id of the Project, up to which time someone waits for it.
    awaited: HashMap<i64, Timestamp>,
    /// By the id of the Project, what is not stored yet, the last at the end.
    refused: HashMap<i64, Vec<Period>>,
    stopped_at: Option<Timestamp>,
}

/// Both ends are in it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Period {
    pub from: Timestamp,
    pub until: Timestamp,
}

impl Listening {
    pub fn new(clock: Clock) -> Self {
        Self(Arc::new(Shared {
            clock,
            state: Mutex::default(),
            caught_up: Notify::new(),
        }))
    }

    /// A request of `project` arrives, which may hold a Check-in.
    pub fn arrive(&self, project: i64) -> Arrival {
        let mut state = self.state();
        // Asked for here, so that nobody who looks before this can have seen a later time.
        let at = whole_milliseconds(self.0.clock.now());
        let number = state.next_number;
        state.next_number += 1;
        state.unsaved.insert((at, number));
        state.add(project, at);
        Arrival {
            listening: self.clone(),
            project,
            at,
            number,
            waits_since: None,
        }
    }

    /// Counts Check-ins that are in the Backlog already, and arrived at `at`.
    pub fn count(&self, project: i64, at: Timestamp) {
        self.state().add(project, at);
    }

    /// Check-ins from the Backlog that arrived at `at` are recorded.
    pub fn recorded(&self, project: i64, at: Timestamp) {
        self.remove(&mut self.state(), project, at);
    }

    /// The same for some that never will be.
    pub fn lost(&self, project: i64, at: Timestamp) {
        let mut state = self.state();
        state.refuse(
            project,
            Period {
                from: at,
                until: at,
            },
        );
        self.remove(&mut state, project, at);
    }

    /// Check-ins of `project` may have been refused.
    pub fn refuse(&self, project: i64, period: Period) {
        self.state().refuse(project, period);
    }

    /// Up to when everything that `project` sent is recorded. Whatever is recorded later arrived then or later.
    pub fn recorded_until(&self, project: i64) -> Timestamp {
        self.state().recorded_until(project, self.0.clock.now())
    }

    /// Whether everything that `project` sent before `time` is recorded. If not, [`Listening::caught_up`] returns once
    /// it is.
    pub fn is_recorded_until(&self, project: i64, time: Timestamp) -> bool {
        let mut state = self.state();
        let is_recorded = state.recorded_until(project, self.0.clock.now()) >= time;
        if !is_recorded {
            let awaited = state.awaited.entry(project).or_insert(time);
            *awaited = time.min(*awaited);
        }
        is_recorded
    }

    /// Returns once a Project has caught up for which the answer was no; at once if that happened since the last call.
    pub async fn caught_up(&self) {
        self.0.caught_up.notified().await;
    }

    /// Up to when everything that arrived is safe or was refused, so that a crash now would lose nothing of it.
    pub fn heard_until(&self) -> Timestamp {
        let state = self.state();
        let now = self.0.clock.now();
        let now = state.stopped_at.map_or(now, |stopped| stopped.min(now));
        let first = state.unsaved.first().map(|(at, _)| *at);
        first.map_or(now, |first| first.min(now))
    }

    /// From now on, Warder may take no more requests.
    pub fn stop(&self) {
        self.state().stopped_at = Some(self.0.clock.now());
    }

    /// What was refused and is not stored yet, with the ids of the Projects.
    pub fn refused(&self) -> Vec<(i64, Period)> {
        let state = self.state();
        let all = state.refused.iter();
        all.flat_map(|(project, periods)| periods.iter().map(|it| (*project, *it)))
            .collect()
    }

    /// These are stored. One that has grown since is kept.
    pub fn forget_refused(&self, stored: &[(i64, Period)]) {
        if stored.is_empty() {
            return;
        }
        self.state().refused.retain(|project, periods| {
            periods.retain(|period| !stored.contains(&(*project, *period)));
            !periods.is_empty()
        });
    }

    fn remove(&self, state: &mut State, project: i64, at: Timestamp) {
        let Some(arrived) = state.unrecorded.get_mut(&project) else {
            return;
        };
        if let Some(count) = arrived.get_mut(&at) {
            *count -= 1;
            if *count == 0 {
                arrived.remove(&at);
            }
        }
        let first = arrived.first_key_value().map(|(first, _)| *first);
        if first.is_none() {
            state.unrecorded.remove(&project);
        }
        let awaited = state.awaited.get(&project);
        if awaited.is_some_and(|awaited| first.is_none_or(|first| first >= *awaited)) {
            state.awaited.remove(&project);
            self.0.caught_up.notify_one();
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        let state = self.0.state.lock();
        state.unwrap_or_else(PoisonError::into_inner)
    }
}

impl State {
    fn add(&mut self, project: i64, at: Timestamp) {
        let arrived = self.unrecorded.entry(project).or_default();
        *arrived.entry(at).or_default() += 1;
    }

    fn recorded_until(&self, project: i64, now: Timestamp) -> Timestamp {
        let first = self.unrecorded.get(&project);
        let first = first.and_then(|arrived| arrived.keys().next().copied());
        first.map_or(now, |first| first.min(now))
    }

    fn refuse(&mut self, project: i64, period: Period) {
        let periods = self.refused.entry(project).or_default();
        if let Some(last) = periods.last_mut()
            && last.from <= period.until + APART
            && period.from <= last.until + APART
        {
            last.from = last.from.min(period.from);
            last.until = last.until.max(period.until);
            return;
        }
        periods.push(period);
        if periods.len() > MOST_REFUSED {
            let first = periods.remove(0);
            periods[0].from = first.from.min(periods[0].from);
            periods[0].until = first.until.max(periods[0].until);
        }
    }
}

/// As times are stored.
fn whole_milliseconds(time: Timestamp) -> Timestamp {
    Timestamp::from_millisecond(time.as_millisecond()).unwrap_or(time)
}

/// A request that may hold a Check-in, until that is safe or it turns out that there is none. It goes where the Check-in
/// goes, even if whoever sent it has gone.
pub struct Arrival {
    listening: Listening,
    project: i64,
    at: Timestamp,
    number: u64,
    /// Since when it waits for Warder, or has waited and is not all read.
    waits_since: Option<Timestamp>,
}

impl Arrival {
    pub fn at(&self) -> Timestamp {
        self.at
    }

    /// It may now have to wait for Warder. If the sender gives up because of that, a Check-in may be lost.
    pub fn start_to_wait(&mut self) {
        let now = self.listening.0.clock.now();
        self.waits_since.get_or_insert(now);
    }

    /// It goes on. If it really had to wait, the sender may have gone already, which shows only later.
    pub fn stop_waiting(&mut self) {
        let now = self.listening.0.clock.now();
        self.waits_since = self.waits_since.filter(|since| *since < now);
    }

    /// All of it was read, so whatever becomes of the sender, nothing of it is lost.
    pub fn is_read(&mut self) {
        self.waits_since = None;
    }

    /// A Check-in in it is refused, and the SDK is told to wait for so many seconds.
    pub fn refuse(&self, seconds: u32) {
        let now = self.listening.0.clock.now();
        let period = Period {
            from: self.at,
            until: now + Duration::from_secs(seconds.into()),
        };
        self.listening.refuse(self.project, period);
    }

    /// Its Check-ins are in the Backlog, until [`Listening::recorded`] or [`Listening::lost`].
    pub fn saved(self) {
        // The rest is done when this is dropped.
        self.listening.count(self.project, self.at);
    }
}

impl Drop for Arrival {
    fn drop(&mut self) {
        if self.waits_since.is_some() {
            self.refuse(0);
        }
        let mut state = self.listening.state();
        state.unsaved.remove(&(self.at, self.number));
        self.listening.remove(&mut state, self.project, self.at);
    }
}
