//! Readings for the Dashboard and the lists of Issues, earliest first.

use crate::events::Period;

pub fn most(counts: &[i64]) -> i64 {
    counts.iter().copied().max().unwrap_or_default()
}

/// Each label gives the start of its interval, including the last, partly elapsed one.
pub fn readings<'a>(
    period: &'a Period,
    counts: &'a [i64],
) -> impl Iterator<Item = (String, i64, String)> + 'a {
    let step = period.end.duration_since(period.start) / counts.len() as i32;
    counts.iter().enumerate().map(move |(index, &count)| {
        let start = period.start + step * index as i32;
        (super::date(&start), count, super::number(count))
    })
}
