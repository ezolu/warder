//! The sparkline of an Issue: its Events in each of 24 hours, up to the hour in which it was last seen.

use jiff::Timestamp;

pub const HOURS: usize = 24;

/// The earliest hour first. They are those of the clock, in UTC.
#[derive(Clone, Copy, Debug, Default)]
pub struct Hours(pub [u32; HOURS]);

/// How it is stored.
pub type Stored = [u8; HOURS * 4];

impl Hours {
    /// Adds an Event that happened at `happened_at` to those of an Issue that was last seen at `last_seen_at`.
    /// If it is later than that, the hours move on. One from before the first hour is left out.
    pub fn add(&mut self, last_seen_at: Timestamp, happened_at: Timestamp) {
        self.move_on(last_seen_at, happened_at);
        let later = hour(happened_at) - hour(last_seen_at);
        let before_last = usize::try_from(-later.min(0)).unwrap_or(HOURS);
        if let Some(place) = (HOURS - 1).checked_sub(before_last) {
            self.0[place] = self.0[place].saturating_add(1);
        }
    }

    /// Moves the hours of an Issue that was last seen at `last_seen_at` on to that of `time`, if that is later.
    pub fn move_on(&mut self, last_seen_at: Timestamp, time: Timestamp) {
        let later = hour(time) - hour(last_seen_at);
        if later > 0 {
            let gone = usize::try_from(later).map_or(HOURS, |later| later.min(HOURS));
            self.0.copy_within(gone.., 0);
            self.0[HOURS - gone..].fill(0);
        }
    }

    pub fn stored(self) -> Stored {
        let mut stored = [0; HOURS * 4];
        for (bytes, count) in stored.as_chunks_mut().0.iter_mut().zip(self.0) {
            *bytes = count.to_le_bytes();
        }
        stored
    }
}

impl From<Stored> for Hours {
    fn from(stored: Stored) -> Self {
        let mut hours = Self::default();
        for (count, bytes) in hours.0.iter_mut().zip(stored.as_chunks().0) {
            *count = u32::from_le_bytes(*bytes);
        }
        hours
    }
}

fn hour(time: Timestamp) -> i64 {
    time.as_second().div_euclid(60 * 60)
}
