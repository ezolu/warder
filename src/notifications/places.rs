//! The places in which Notifications and tests are sent, and whose turn it is (ADR 0024).
//!
//! Up to 16 are sent at once, and only one at a time to each Channel. They are shared by ingest's rule (ADR 0014),
//! counted in places instead of bytes: an Organisation may start another send only while it holds fewer places than are
//! still free, and each of its Projects only while it holds fewer than are still free to the Organisation. So one alone
//! holds at most 8. Free places go to each Organisation in turn, then to each of its Projects, and there to what has
//! been due longest.
//!
//! Emails through the installation's mail server share it with everyone, so they hold at most 4 of the places, shared among
//! them by the same rule.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use jiff::Timestamp;
use tokio::sync::watch;

use crate::room::{Sender, Sharing};

/// How many Notifications and tests are sent at the same time.
const MOST_AT_ONCE: usize = 16;

/// How many of them may be emails through the installation's mail server.
const MOST_EMAILS: usize = 4;

/// Cloning it gives the same places.
#[derive(Clone)]
pub(super) struct Places(Arc<Shared>);

struct Shared {
    sharing: Sharing,
    state: Mutex<State>,
    /// Changes whenever a place is given back, or something else may let a send start.
    freed: watch::Sender<()>,
}

#[derive(Default)]
struct State {
    all: Held,
    /// Those that are emails through the installation's mail server.
    emails: Held,
    /// The Channels that something is sent to now.
    busy: HashSet<i64>,
    /// Those for which a test waits. No Notification starts there meanwhile, as the test is the next thing sent.
    tests_waiting: HashMap<i64, usize>,
}

/// How many places are held, and by whom.
#[derive(Default)]
struct Held {
    held: usize,
    /// What each holds, if it is anything.
    by_organisation: HashMap<i64, usize>,
    by_project: HashMap<Sender, usize>,
}

impl Held {
    fn take(&mut self, sender: Sender) {
        self.held += 1;
        *self
            .by_organisation
            .entry(sender.organisation_id)
            .or_default() += 1;
        *self.by_project.entry(sender).or_default() += 1;
    }

    fn give_back(&mut self, sender: Sender) {
        self.held -= 1;
        if is_nothing_left(self.by_organisation.get_mut(&sender.organisation_id)) {
            self.by_organisation.remove(&sender.organisation_id);
        }
        if is_nothing_left(self.by_project.get_mut(&sender)) {
            self.by_project.remove(&sender);
        }
    }

    /// Whether `sender` may start another send, of the `most` there are, by the `sharing` rule.
    fn may_start(&self, sharing: Sharing, most: usize, sender: Sender) -> bool {
        let free = most - self.held;
        let project = self.by_project.get(&sender).copied().unwrap_or_default();
        match sharing {
            Sharing::Projects => project < free,
            Sharing::Organisations => {
                let organisation = self.by_organisation.get(&sender.organisation_id);
                let organisation = organisation.copied().unwrap_or_default();
                // What it starts is no longer free either, so it can start half of the difference, rounded up.
                let free_to_organisation = free.saturating_sub(organisation).div_ceil(2);
                organisation < free && project < free_to_organisation
            }
        }
    }
}

/// One place, which is given back when this is dropped.
pub(super) struct Place {
    places: Places,
    sender: Sender,
    channel: i64,
    is_email: bool,
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut state = self.places.state();
        state.all.give_back(self.sender);
        if self.is_email {
            state.emails.give_back(self.sender);
        }
        state.busy.remove(&self.channel);
        drop(state);
        self.places.nudge();
    }
}

/// Takes one from what `held` counts, and says whether nothing is left.
fn is_nothing_left(held: Option<&mut usize>) -> bool {
    held.is_none_or(|held| {
        *held -= 1;
        *held == 0
    })
}

/// A test that waits for its Channel. Dropping it lets Notifications go there again.
pub(super) struct TestWaits {
    places: Places,
    channel: i64,
}

impl Drop for TestWaits {
    fn drop(&mut self) {
        let mut state = self.places.state();
        let waiting = state.tests_waiting.get_mut(&self.channel);
        if is_nothing_left(waiting) {
            state.tests_waiting.remove(&self.channel);
        }
        drop(state);
        self.places.nudge();
    }
}

/// Something that may be sent now to its Channel, if it gets a place.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Ready {
    pub channel: i64,
    pub sender: Sender,
    /// Since when its first Notification is due.
    pub due_at: Timestamp,
    /// Whether it goes through the installation's mail server.
    pub is_email: bool,
}

impl Places {
    pub fn new(sharing: Sharing) -> Self {
        Self(Arc::new(Shared {
            sharing,
            state: Mutex::default(),
            freed: watch::Sender::new(()),
        }))
    }

    /// Changes whenever a send may start that could not before.
    pub fn freed(&self) -> watch::Receiver<()> {
        self.0.freed.subscribe()
    }

    /// Wakes whoever waits for a place, because something changed.
    pub fn nudge(&self) {
        self.0.freed.send_replace(());
    }

    /// Whether a Notification may be sent to `channel` if there is a place: nothing is sent there now, and no test waits.
    pub fn is_free(&self, channel: i64) -> bool {
        let state = self.state();
        !state.busy.contains(&channel) && !state.tests_waiting.contains_key(&channel)
    }

    /// The Channels that are not free now, as [`Places::is_free`] says. Whoever reads the database to decide what to send
    /// takes this first: a Channel whose place is given back after that may have stored what came of its send after the read
    /// began, such as a pause, and has to be planned again with that.
    pub fn taken(&self) -> HashSet<i64> {
        let state = self.state();
        let waited_for = state.tests_waiting.keys().copied();
        state.busy.iter().copied().chain(waited_for).collect()
    }

    /// Marks a test of `channel` as waiting, until the mark is dropped. No Notification starts there meanwhile, as the
    /// test is the next thing sent, also while it waits for what the receiver asked.
    pub fn test_waits(&self, channel: i64) -> TestWaits {
        *self.state().tests_waiting.entry(channel).or_default() += 1;
        TestWaits {
            places: self.clone(),
            channel,
        }
    }

    /// A place for a test of `channel`, once there is one. The test has to be marked with [`Places::test_waits`].
    pub async fn for_test(&self, sender: Sender, channel: i64, is_email: bool) -> Place {
        loop {
            let mut freed = self.freed();
            if let Some(place) = self.take(sender, channel, is_email, true) {
                return place;
            }
            // Cannot fail: `self` holds the sender.
            let _ = freed.changed().await;
        }
    }

    /// Gives places to what is `ready`, in turns, and returns what got one.
    pub fn share(&self, turns: &mut Turns, ready: Vec<Ready>) -> Vec<(Ready, Place)> {
        // By Organisation and Project, each with the one due longest last.
        let mut waiting: BTreeMap<i64, BTreeMap<i64, Vec<Ready>>> = BTreeMap::new();
        for one in ready {
            let Sender {
                organisation_id,
                project_id,
            } = one.sender;
            let organisation = waiting.entry(organisation_id).or_default();
            organisation.entry(project_id).or_default().push(one);
        }
        for projects in waiting.values_mut() {
            for ready in projects.values_mut() {
                ready.sort_by_key(|it| std::cmp::Reverse((it.due_at, it.channel)));
            }
        }
        let mut started = Vec::new();
        loop {
            let mut any = false;
            for organisation in in_turn(waiting.keys(), turns.organisation) {
                let projects = waiting
                    .get_mut(&organisation)
                    .expect("it is one of the keys");
                let last = turns.projects.get(&organisation).copied();
                for project in in_turn(projects.keys(), last) {
                    let ready = projects.get_mut(&project).expect("it is one of the keys");
                    let Some(next) = ready.pop() else { continue };
                    match self.take(next.sender, next.channel, next.is_email, false) {
                        Some(place) => {
                            started.push((next, place));
                            turns.organisation = Some(organisation);
                            turns.projects.insert(organisation, project);
                            any = true;
                            break;
                        }
                        // It has had its share, unless a test took its Channel meanwhile.
                        None if self.is_free(next.channel) => ready.clear(),
                        None => {}
                    }
                }
            }
            if !any {
                return started;
            }
        }
    }

    /// A place for `sender` to send to `channel`, if it may have one now. Only a test goes ahead of a test that waits.
    fn take(&self, sender: Sender, channel: i64, is_email: bool, is_test: bool) -> Option<Place> {
        let mut state = self.state();
        let is_waited_for = !is_test && state.tests_waiting.contains_key(&channel);
        let sharing = self.0.sharing;
        let may_start = state.all.may_start(sharing, MOST_AT_ONCE, sender)
            && (!is_email || state.emails.may_start(sharing, MOST_EMAILS, sender));
        if state.busy.contains(&channel) || is_waited_for || !may_start {
            return None;
        }
        state.all.take(sender);
        if is_email {
            state.emails.take(sender);
        }
        state.busy.insert(channel);
        Some(Place {
            places: self.clone(),
            sender,
            channel,
            is_email,
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Who had the last place. It is only in memory, so a restart starts the turns afresh.
#[derive(Default)]
pub(super) struct Turns {
    organisation: Option<i64>,
    /// In each Organisation.
    projects: HashMap<i64, i64>,
}

/// `all` in order, starting after `last`.
fn in_turn<'a>(all: impl Iterator<Item = &'a i64>, last: Option<i64>) -> Vec<i64> {
    let (before, after): (Vec<i64>, Vec<i64>) =
        all.partition(|it| last.is_some_and(|last| **it <= last));
    [after, before].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready(organisation_id: i64, project_id: i64, channel: i64, due: i64) -> Ready {
        Ready {
            channel,
            sender: Sender {
                organisation_id,
                project_id,
            },
            due_at: Timestamp::from_second(due).unwrap(),
            is_email: false,
        }
    }

    /// The same, as emails through the installation's mail server.
    fn emails(organisation: i64, project: i64, first_channel: i64, count: i64) -> Vec<Ready> {
        let many = many(organisation, project, first_channel, count).into_iter();
        many.map(|ready| Ready {
            is_email: true,
            ..ready
        })
        .collect()
    }

    /// One Channel for each of `count`, all due at once.
    fn many(organisation: i64, project: i64, first_channel: i64, count: i64) -> Vec<Ready> {
        let channels = first_channel..first_channel + count;
        channels
            .map(|channel| ready(organisation, project, channel, 0))
            .collect()
    }

    fn channels(started: &[(Ready, Place)]) -> Vec<i64> {
        started.iter().map(|(ready, _)| ready.channel).collect()
    }

    #[test]
    fn one_project_alone_has_half_of_the_places_and_others_the_rest() {
        let places = Places::new(Sharing::Projects);
        let mut turns = Turns::default();
        let noisy = places.share(&mut turns, many(1, 1, 1, 20));
        assert_eq!(channels(&noisy), (1..=8).collect::<Vec<_>>());
        let others = [many(1, 2, 100, 20), many(1, 3, 200, 20)].concat();
        let others = places.share(&mut turns, others);
        // In turns, with the rest of what is free.
        assert_eq!(channels(&others), [100, 200, 101, 201, 102, 202]);
        // Any other may start one while two are free, and one more is left for another.
        let fourth = places.share(&mut turns, many(1, 4, 300, 5));
        assert_eq!(channels(&fourth), [300]);
        let fifth = places.share(&mut turns, many(1, 5, 400, 5));
        assert_eq!(channels(&fifth), [400]);
        assert!(places.share(&mut turns, many(1, 6, 600, 1)).is_empty());
        // Once places are given back, the next in turn comes first.
        drop(noisy);
        let next = places.share(
            &mut turns,
            [many(1, 2, 103, 1), many(1, 6, 600, 1)].concat(),
        );
        assert_eq!(channels(&next), [600, 103]);
    }

    #[test]
    fn organisations_share_first_however_many_projects_they_have() {
        let places = Places::new(Sharing::Organisations);
        let mut turns = Turns::default();
        let noisy: Vec<_> = (1..=40)
            .flat_map(|project| many(1, project, project * 10, 2))
            .collect();
        let held = places.share(&mut turns, noisy.clone());
        assert_eq!(held.len(), 8);
        // Each of its Projects in turn.
        let projects: HashSet<_> = held.iter().map(|(it, _)| it.sender.project_id).collect();
        assert_eq!(projects.len(), 8);
        // Another has as much of what is left as if it were alone.
        let quiet = places.share(&mut turns, many(2, 100, 1000, 20));
        assert_eq!(quiet.len(), 2);
        drop((held, quiet));

        // One Project alone, beside nothing else.
        let alone = places.share(&mut turns, many(3, 1, 1, 20));
        assert_eq!(alone.len(), 4);
    }

    #[test]
    fn a_channel_gets_one_place_and_what_was_due_longest_goes_first() {
        let places = Places::new(Sharing::Projects);
        let mut turns = Turns::default();
        let started = places.share(&mut turns, vec![ready(1, 1, 5, 10), ready(1, 1, 6, 2)]);
        assert_eq!(channels(&started), [6, 5]);
        assert!(!places.is_free(5));
        assert!(places.share(&mut turns, vec![ready(1, 1, 5, 0)]).is_empty());
        drop(started);
        assert!(places.is_free(5));
        assert_eq!(places.state().all.held, 0);
        assert!(places.state().all.by_project.is_empty());
    }

    #[test]
    fn emails_through_the_installation_hold_at_most_4_places_shared_by_the_same_rule() {
        let places = Places::new(Sharing::Projects);
        let mut turns = Turns::default();
        let noisy = places.share(&mut turns, emails(1, 1, 1, 10));
        assert_eq!(channels(&noisy), [1, 2]);
        let others = [emails(1, 2, 100, 10), emails(1, 3, 200, 10)].concat();
        let others = places.share(&mut turns, others);
        assert_eq!(channels(&others), [100, 200]);
        // The rest go to everything else.
        let webhooks = places.share(&mut turns, many(1, 4, 300, 20));
        assert_eq!(webhooks.len(), 6);
        assert!(places.share(&mut turns, emails(1, 5, 400, 1)).is_empty());
        drop((noisy, others, webhooks));
        assert_eq!(places.state().emails.held, 0);
        assert!(places.state().emails.by_organisation.is_empty());
    }

    #[tokio::test]
    async fn a_test_is_the_next_thing_sent_to_its_channel() {
        let places = Places::new(Sharing::Projects);
        let mut turns = Turns::default();
        let sender = Sender {
            organisation_id: 1,
            project_id: 1,
        };
        let busy = places.share(&mut turns, vec![ready(1, 1, 5, 0)]);
        let waits = places.test_waits(5);
        let test = places.for_test(sender, 5, false);
        tokio::pin!(test);
        assert!(futures_poll(&mut test).is_none());
        // While it waits, nothing else starts there.
        assert!(!places.is_free(5));
        drop(busy);
        assert!(places.share(&mut turns, vec![ready(1, 1, 5, 0)]).is_empty());
        let place = test.await;
        assert!(!places.is_free(5));
        drop(place);
        assert!(!places.is_free(5));
        drop(waits);
        assert!(places.is_free(5));
    }

    /// Polls `future` once.
    fn futures_poll<F: Future + Unpin>(future: &mut F) -> Option<F::Output> {
        let waker = std::task::Waker::noop();
        let mut context = std::task::Context::from_waker(waker);
        match std::pin::Pin::new(future).poll(&mut context) {
            std::task::Poll::Ready(output) => Some(output),
            std::task::Poll::Pending => None,
        }
    }
}
