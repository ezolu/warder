//! Readings for the Dashboard and the lists of Issues, earliest first.

use jiff::{SignedDuration, Timestamp, civil::DateTime, tz::Offset};

use crate::events::{HOURS, Period};

pub fn most(counts: &[i64]) -> i64 {
    counts.iter().copied().max().unwrap_or_default()
}

pub struct Intervals {
    start: DateTime,
    step: SignedDuration,
}

impl Intervals {
    pub fn dashboard(period: &Period, bars: usize) -> Self {
        Self {
            start: Offset::UTC.to_datetime(period.start),
            step: period.end.duration_since(period.start) / bars as i32,
        }
    }

    pub fn hours(last_seen: &Timestamp) -> Self {
        // UTC civil time has room for the preceding 23 hours even at Timestamp::MIN.
        let last = Offset::UTC.to_datetime(*last_seen);
        Self {
            start: last - SignedDuration::from_hours(HOURS as i64 - 1),
            step: SignedDuration::from_hours(1),
        }
    }

    /// Every interval starts on the hour, even when the Issue was last seen partway through it.
    pub fn readings<'a>(
        &'a self,
        counts: &'a [i64],
    ) -> impl Iterator<Item = (String, i64, String)> + 'a {
        counts.iter().enumerate().map(move |(index, &count)| {
            let start = self.start + self.step * index as i32;
            let label = start.strftime("%-d %b %Y, %H:00 UTC").to_string();
            (label, count, super::number(count))
        })
    }
}
