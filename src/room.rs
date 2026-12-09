//! A fixed amount of room that every Project shares, so that a noisy one costs the others nothing
//! (ADR 0014). There is one for what is being received and one for the Backlog, and the same two for Check-ins.
//!
//! A sender gets no more once it holds more than what is still free. One noisy Project can so take
//! about half of the room, and two about a third each. Some is always left for the rest.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    mem,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use tokio::sync::oneshot;

use crate::Clock;

/// How long one request may wait for room in all.
const PATIENCE: Duration = Duration::from_secs(1);

/// Whose data it is.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Sender {
    pub organisation_id: i64,
    pub project_id: i64,
}

/// Among whom the room is shared.
#[derive(Clone, Copy, Debug)]
pub enum Sharing {
    /// The Projects of the one Organisation there is.
    Projects,
    /// Organisations, and then the Projects of each share what is free to it. This is for a binary
    /// that holds many, and Warder's own does not.
    #[cfg_attr(not(test), expect(dead_code, reason = "no binary can ask for it yet"))]
    Organisations,
}

/// There was no room, even after the wait.
#[derive(Debug)]
pub struct NoRoom;

/// Cloning it gives the same one.
#[derive(Clone, Debug)]
pub struct Room(Arc<Shared>);

#[derive(Debug)]
struct Shared {
    /// In bytes, as is everything here.
    size: usize,
    sharing: Sharing,
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    held: usize,
    /// What each holds, if it is anything.
    by_organisation: HashMap<i64, usize>,
    by_sender: HashMap<Sender, usize>,
    /// Those who wait, in the order they came. Some may have given up.
    waiting: BTreeMap<Sender, VecDeque<Waiting>>,
}

#[derive(Debug)]
struct Waiting {
    bytes: usize,
    granted: oneshot::Sender<Held>,
}

impl Room {
    pub fn new(size: usize, sharing: Sharing) -> Self {
        Self(Arc::new(Shared {
            size,
            sharing,
            state: Mutex::default(),
        }))
    }

    /// Nothing yet, which can grow.
    pub fn hold(&self, sender: Sender) -> Held {
        Held {
            room: self.clone(),
            sender,
            bytes: 0,
        }
    }

    /// How much it holds in all, and how much there is, in bytes.
    pub fn held(&self) -> (usize, usize) {
        (self.state().held, self.0.size)
    }

    /// Counts what is there already, whether there is room for it or not.
    pub fn count(&self, sender: Sender, bytes: usize) {
        self.state().add(sender, bytes);
    }

    /// Takes back what was counted, or held until [`Held::keep`], and passes it on to those who wait.
    pub fn give_back(&self, sender: Sender, bytes: usize) {
        if bytes == 0 {
            return;
        }
        let mut state = self.state();
        state.remove(sender, bytes);
        let mut waiting = mem::take(&mut state.waiting);
        waiting.retain(|sender, waiting| {
            while let Some(first) = waiting.front() {
                if !first.granted.is_closed() && !self.has_room(&state, *sender, first.bytes) {
                    break;
                }
                let Some(Waiting { bytes, granted }) = waiting.pop_front() else {
                    break;
                };
                let mut held = self.hold(*sender);
                held.bytes = bytes;
                match granted.send(held) {
                    // If it is let go of at once, that waits until the state is free.
                    Ok(()) => state.add(*sender, bytes),
                    // It was not counted.
                    Err(mut held) => held.bytes = 0,
                }
            }
            !waiting.is_empty()
        });
        state.waiting = waiting;
    }

    /// Whether `sender` may take `bytes` more.
    fn has_room(&self, state: &State, sender: Sender, bytes: usize) -> bool {
        let free = self.0.size.saturating_sub(state.held);
        let free_to_organisation = match self.0.sharing {
            Sharing::Projects => Some(free),
            Sharing::Organisations => {
                let held = state.by_organisation.get(&sender.organisation_id);
                // What it takes is no longer free either, so it can take half of the difference
                // before it holds more than what is free.
                let left = free.checked_sub(held.copied().unwrap_or_default());
                left.map(|left| left / 2)
            }
        };
        let held = state.by_sender.get(&sender).copied().unwrap_or_default();
        bytes <= free && free_to_organisation.is_some_and(|free| held <= free)
    }

    /// Takes `bytes` at once if there is room and nobody of the same Project waits. Otherwise returns
    /// where they will come, once there is.
    fn take(&self, sender: Sender, bytes: usize) -> Result<(), oneshot::Receiver<Held>> {
        let mut state = self.state();
        if let Some(waiting) = state.waiting.get_mut(&sender) {
            while waiting.front().is_some_and(|it| it.granted.is_closed()) {
                waiting.pop_front();
            }
            if waiting.is_empty() {
                state.waiting.remove(&sender);
            }
        }
        if !state.waiting.contains_key(&sender) && self.has_room(&state, sender, bytes) {
            state.add(sender, bytes);
            return Ok(());
        }
        let (granted, receiver) = oneshot::channel();
        let waiting = state.waiting.entry(sender).or_default();
        waiting.push_back(Waiting { bytes, granted });
        Err(receiver)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        let state = self.0.state.lock();
        state.unwrap_or_else(PoisonError::into_inner)
    }
}

impl State {
    fn add(&mut self, sender: Sender, bytes: usize) {
        self.held += bytes;
        let organisation = self.by_organisation.entry(sender.organisation_id);
        *organisation.or_default() += bytes;
        *self.by_sender.entry(sender).or_default() += bytes;
    }

    fn remove(&mut self, sender: Sender, bytes: usize) {
        self.held = self.held.saturating_sub(bytes);
        let organisation = self.by_organisation.get_mut(&sender.organisation_id);
        if organisation.is_some_and(|held| is_nothing_without(held, bytes)) {
            self.by_organisation.remove(&sender.organisation_id);
        }
        let project = self.by_sender.get_mut(&sender);
        if project.is_some_and(|held| is_nothing_without(held, bytes)) {
            self.by_sender.remove(&sender);
        }
    }
}

/// Takes `bytes` from `held`, and returns whether nothing is left.
fn is_nothing_without(held: &mut usize, bytes: usize) -> bool {
    *held = held.saturating_sub(bytes);
    *held == 0
}

/// Room that one request holds. It is given back when this is dropped, however that comes about.
#[derive(Debug)]
pub struct Held {
    room: Room,
    sender: Sender,
    bytes: usize,
}

impl Held {
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Takes `bytes` more, and waits for them if it must.
    ///
    /// Whoever holds some should not need more of the same room to finish: if all who share it did,
    /// they would wait for each other.
    pub async fn grow(&mut self, bytes: usize, patience: &mut Patience) -> Result<(), NoRoom> {
        if bytes == 0 {
            return Ok(());
        }
        match self.room.take(self.sender, bytes) {
            Ok(()) => self.bytes += bytes,
            Err(granted) => {
                let mut more = patience.wait_for(granted).await.ok_or(NoRoom)?;
                self.bytes += mem::take(&mut more.bytes);
            }
        }
        Ok(())
    }

    /// Gives back all but `bytes`.
    pub fn shrink_to(&mut self, bytes: usize) {
        let more = self.bytes.saturating_sub(bytes);
        self.bytes -= more;
        self.room.give_back(self.sender, more);
    }

    /// Leaves the room taken, until [`Room::give_back`].
    pub fn keep(mut self) {
        self.bytes = 0;
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.shrink_to(0);
    }
}

/// How much longer one request waits for room, whatever it needs it for.
pub struct Patience {
    clock: Clock,
    left: Duration,
}

impl Patience {
    pub fn new(clock: Clock) -> Self {
        Self::of(PATIENCE, clock)
    }

    /// For what is worth more of a wait than other data.
    pub fn of(left: Duration, clock: Clock) -> Self {
        Self { clock, left }
    }

    async fn wait_for(&mut self, granted: oneshot::Receiver<Held>) -> Option<Held> {
        let since = self.clock.now();
        let held = tokio::select! {
            biased;
            held = granted => held.ok(),
            () = self.clock.sleep_until(since + self.left) => None,
        };
        let waited = Duration::try_from(self.clock.now().duration_since(since));
        self.left = self.left.saturating_sub(waited.unwrap_or_default());
        held
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ManualClock;

    fn sender(organisation_id: i64, project_id: i64) -> Sender {
        Sender {
            organisation_id,
            project_id,
        }
    }

    /// Takes one by one for each of `senders` in turn until nobody gets more, and returns what each
    /// then holds.
    async fn fill(room: &Room, senders: &[Sender]) -> Vec<Held> {
        let mut all: Vec<_> = senders.iter().map(|it| room.hold(*it)).collect();
        loop {
            let mut grew = false;
            for held in &mut all {
                grew |= grows(held, 1).await;
            }
            if !grew {
                return all;
            }
        }
    }

    /// Whether there is room without a wait.
    async fn grows(held: &mut Held, bytes: usize) -> bool {
        let clock = ManualClock::new(jiff::Timestamp::UNIX_EPOCH).clock();
        let left = Duration::ZERO;
        held.grow(bytes, &mut Patience { clock, left })
            .await
            .is_ok()
    }

    fn bytes(all: &[Held]) -> Vec<usize> {
        all.iter().map(Held::bytes).collect()
    }

    #[tokio::test]
    async fn projects_share_the_room_of_one_organisation() {
        for (count, share) in [(1, 501), (2, 334), (3, 250)] {
            let room = Room::new(1000, Sharing::Projects);
            let senders: Vec<_> = (0..count).map(|project| sender(1, project)).collect();
            for held in fill(&room, &senders).await {
                assert!(held.bytes().abs_diff(share) <= 1, "{count}: {held:?}");
            }
        }
    }

    /// No server holds more than one yet.
    #[tokio::test]
    async fn organisations_share_the_room_first_however_many_projects_they_have() {
        let room = Room::new(1000, Sharing::Organisations);
        let noisy: Vec<_> = (0..50).map(|project| sender(1, project)).collect();
        let held = fill(&room, &noisy).await;
        let total: usize = bytes(&held).iter().sum();
        assert!((450..=501).contains(&total), "{total}");
        // Another is as free as if it were the only one, in what is left.
        let mut quiet = room.hold(sender(2, 100));
        assert!(grows(&mut quiet, 100).await);
        drop((held, quiet));

        // One noisy Project leaves as much to the others of its Organisation.
        let held = fill(&room, &noisy[..1]).await;
        assert!((250..=251).contains(&held[0].bytes()), "{held:?}");
        let mut quiet = room.hold(noisy[1]);
        assert!(grows(&mut quiet, 100).await);
        drop((held, quiet));
        assert!(room.state().by_sender.is_empty());
        assert!(room.state().by_organisation.is_empty());
        assert_eq!(room.state().held, 0);
    }

    #[tokio::test]
    async fn room_that_comes_for_someone_who_has_gone_is_free_again() {
        let room = Room::new(10, Sharing::Projects);
        let (one, other) = (sender(1, 1), sender(1, 2));
        let mut all = room.hold(one);
        assert!(grows(&mut all, 10).await);
        let gone = room.take(other, 5).unwrap_err();
        let granted = room.take(other, 5).unwrap_err();
        drop(gone);
        drop(all);
        assert_eq!(room.state().held, 5);
        // It came, but nobody looked.
        drop(granted);
        assert_eq!(room.state().held, 0);
        assert!(room.state().waiting.is_empty());
    }
}
