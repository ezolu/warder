//! The runs of the last 24 hours in one Environment, as the list shows them: counted in half hours, so that a job that
//! runs every minute has no more to draw than any other. Nothing is left out of the counts.

use jiff::{SignedDuration, Timestamp};
use rusqlite::Transaction;

use super::{Position, State, read_state};
use crate::{
    cron_monitors::Outcome,
    storage::{self, timestamp},
};

/// How many half hours there are.
pub const SLOTS: usize = 48;
pub const SLOT: SignedDuration = SignedDuration::from_mins(30);

/// Whether a run in `runs` is a failure, as [`State::is_failure`] says.
macro_rules! is_failure {
    () => {
        "(runs.is_too_long = 1 OR runs.result = 'error' OR runs.timing = 'missed')"
    };
}

/// Whether the one in `cron_environments` had a failure after `?2`. What was missed and then succeeded is none.
macro_rules! has_failures {
    () => {
        concat!(
            "EXISTS (
                SELECT 1 FROM judgements JOIN runs ON runs.id = run_id
                WHERE judgements.cron_environment_id = cron_environments.id
                    AND judged_at > ?2 AND place IS NOT NULL AND ",
            is_failure!(),
            ")"
        )
    };
}

/// The Environments of a Cron Monitor by name, each with whether it had a failure after `?2`.
pub const ENVIRONMENTS: &str = concat!(
    "SELECT id, ",
    has_failures!(),
    " FROM cron_environments WHERE cron_monitor_id = ?1 ORDER BY name"
);

/// Whether the one in `cron_monitors` had a failure after `?2`, in any Environment.
pub const MONITOR_HAS_FAILURES: &str = concat!(
    "EXISTS (SELECT 1 FROM cron_environments WHERE cron_monitor_id = cron_monitors.id AND ",
    has_failures!(),
    ")"
);

/// How many runs there are of each kind.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Counts {
    pub succeeded: i64,
    pub failed: i64,
    pub missed: i64,
    pub too_long: i64,
    pub in_progress: i64,
    pub no_result: i64,
    /// Those that are counted above and were late, or extra.
    pub late: i64,
    pub extra: i64,
}

impl Counts {
    pub fn all(&self) -> i64 {
        self.succeeded + self.failures() + self.in_progress + self.no_result
    }

    pub fn failures(&self) -> i64 {
        self.failed + self.missed + self.too_long
    }

    fn of_state(&mut self, state: State) -> &mut i64 {
        match state {
            State::InProgress => &mut self.in_progress,
            State::NoResult => &mut self.no_result,
            State::Missed => &mut self.missed,
            State::TooLong => &mut self.too_long,
            State::Ended(Outcome::Succeeded) => &mut self.succeeded,
            State::Ended(Outcome::Failed) => &mut self.failed,
        }
    }

    fn add(&mut self, other: &Self) {
        self.succeeded += other.succeeded;
        self.failed += other.failed;
        self.missed += other.missed;
        self.too_long += other.too_long;
        self.in_progress += other.in_progress;
        self.no_result += other.no_result;
        self.late += other.late;
        self.extra += other.extra;
    }
}

#[derive(Clone, Debug)]
pub struct Timeline {
    pub start: Timestamp,
    /// The runs that started in each half hour, from the first. The first also has the failures of these 24 hours whose
    /// runs had started before.
    pub slots: Vec<Counts>,
    /// How many of those there are.
    pub earlier: i64,
    /// When the last run that failed started, and the place in the list of runs from which that is the first.
    pub last_failure: Option<(Timestamp, Position)>,
}

impl Timeline {
    /// When the timeline that ends at `now` starts.
    pub fn start(now: Timestamp) -> Timestamp {
        now - SLOT * SLOTS as i32
    }

    pub fn counts(&self) -> Counts {
        self.slots
            .iter()
            .fold(Counts::default(), |mut all, counts| {
                all.add(counts);
                all
            })
    }

    /// That of `environment` from `start` on.
    pub(super) fn read(
        main: &Transaction<'_>,
        environment: i64,
        start: Timestamp,
    ) -> Result<Self, storage::Error> {
        let mut timeline = Self {
            start,
            slots: vec![Counts::default(); SLOTS],
            earlier: 0,
            last_failure: None,
        };
        // First all of them as if they had succeeded on time. An index has no more than the times, and nearly all did.
        let mut count = main.prepare_cached(ALL)?;
        let key = (environment, start.as_millisecond(), SLOT.as_millis() as i64);
        let mut rows = count.query(key)?;
        while let Some(row) = rows.next()? {
            timeline.slot(row.get(0)?).succeeded += row.get::<_, i64>(1)?;
        }
        for (sql, is_earlier) in [(OUT_OF_THE_ORDINARY, false), (EARLIER, true)] {
            let mut find = main.prepare_cached(sql)?;
            let mut rows = find.query((environment, start.as_millisecond()))?;
            while let Some(row) = rows.next()? {
                let (id, started_at): (i64, i64) = (row.get(0)?, row.get(1)?);
                let (state, _) = read_state(row, 2)?;
                let timing: String = row.get(3)?;
                let slot = match is_earlier {
                    true => {
                        timeline.earlier += 1;
                        timeline.slot(0)
                    }
                    false => {
                        let after = started_at - start.as_millisecond();
                        let slot = timeline.slot(after / SLOT.as_millis() as i64);
                        slot.succeeded -= 1;
                        slot
                    }
                };
                *slot.of_state(state) += 1;
                slot.late += i64::from(timing == "late");
                slot.extra += i64::from(timing == "extra");
                let last = timeline.last_failure.map(|(_, place)| place.started_at);
                if state.is_failure() && last.is_none_or(|last| last <= started_at) {
                    let place = Position {
                        started_at,
                        id: id + 1,
                    };
                    timeline.last_failure = Some((timestamp(1, started_at)?, place));
                }
            }
        }
        Ok(timeline)
    }

    /// The last one ends now, so what started at this moment is in it too.
    fn slot(&mut self, number: i64) -> &mut Counts {
        let number = usize::try_from(number).unwrap_or_default();
        &mut self.slots[number.min(SLOTS - 1)]
    }
}

pub const ALL: &str = "SELECT (started_at - ?2) / ?3 AS slot, count(*) FROM runs
    WHERE cron_environment_id = ?1 AND started_at > ?2 GROUP BY slot";

pub const OUT_OF_THE_ORDINARY: &str =
    "SELECT id, started_at, result, timing, is_too_long, limit_at IS NULL FROM runs
    WHERE cron_environment_id = ?1 AND started_at > ?2
        AND (result IS NOT 'ok' OR timing <> 'scheduled' OR is_too_long = 1)
    ORDER BY started_at, id";

/// The failures after the start whose runs had started by then. A run can have two: it was missed, and then it failed.
pub const EARLIER: &str = concat!(
    "SELECT DISTINCT runs.id, started_at, result, timing, is_too_long, limit_at IS NULL
    FROM judgements JOIN runs ON runs.id = run_id
    WHERE judgements.cron_environment_id = ?1 AND judged_at > ?2 AND place IS NOT NULL AND started_at <= ?2 AND ",
    is_failure!(),
    " ORDER BY started_at, runs.id"
);
