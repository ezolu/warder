//! Counts the Log patterns that a search finds, all of them and not only those of the newest Logs.

use jiff::Timestamp;

use super::{
    hourly,
    reading::Period,
    search::Search,
    slices::{self, Wanted},
    tally::{OfName, Reach, Tally},
};
use crate::storage::{Error, LogFiles, TimeLimit};

/// One Log pattern among the Logs that a search finds.
#[derive(Debug)]
pub struct Pattern {
    pub template: String,
    pub logs: i64,
    /// The start of the first hour that has any of them.
    pub since: Timestamp,
}

/// All Log patterns among the Logs that a search finds.
#[derive(Debug)]
pub struct Patterns {
    /// Never [`Reach::Newest`].
    pub reach: Reach,
    /// In no order.
    pub patterns: Vec<Pattern>,
    /// How many Logs have one of those that are counted together.
    pub others: i64,
    /// How many Logs have none.
    pub without: i64,
}

/// `now` is when `period` was made.
pub fn count(
    files: &LogFiles,
    time: &TimeLimit,
    projects: &[i64],
    search: &Search,
    period: Period,
    now: Timestamp,
) -> Result<Patterns, Error> {
    let (tally, reach) = match search.severities() {
        Some(severities) => hourly::count(files, time, projects, severities, period, now)?,
        None => {
            let mut tally = Tally::default();
            let part = period.since.as_microsecond()..period.until.as_microsecond();
            let wanted = Wanted::Condition(search.condition.as_ref());
            let uncounted = slices::count(files, time, projects, wanted, part, &mut tally)?;
            let reach = uncounted.map(|back_to| Reach::back_to(back_to, period));
            (tally, reach.unwrap_or(Reach::Everything))
        }
    };
    let all: i64 = tally.severities.values().sum();
    let named: i64 = tally.patterns.values().map(|it| it.logs).sum();
    let pattern = |(template, of_pattern): (String, OfName)| Pattern {
        template,
        logs: of_pattern.logs,
        since: Timestamp::from_microsecond(of_pattern.since).unwrap_or(period.since),
    };
    Ok(Patterns {
        reach,
        others: tally.other_patterns,
        without: all - named - tally.other_patterns,
        patterns: tally.patterns.into_iter().map(pattern).collect(),
    })
}
