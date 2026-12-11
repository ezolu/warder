//! When a scheduled job is to run. [`super::crontab`] finds the times of a crontab.

use jiff::{
    Timestamp, ToSpan,
    tz::{Offset, TimeZone},
};
use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ValueRef};
use serde::{Deserialize, Serialize};

use super::crontab::Crontab;

/// The longest crontab, in bytes. One that lists every minute and hour by itself is shorter.
const LONGEST_CRONTAB: usize = 1000;

/// The longest interval, in minutes: ten years.
const LONGEST_INTERVAL: i64 = 10 * 366 * 24 * 60;

/// It also waits in the Backlog in this form, so an older one must still be read.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub enum Schedule {
    /// Five fields with one space between them, or a name such as `@daily`. It was checked.
    Crontab(String),
    Interval {
        every: i64,
        unit: Unit,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub enum Unit {
    Minute,
    Hour,
    Day,
    Week,
    Month,
    Year,
}

impl Unit {
    pub const ALL: [Self; 6] = [
        Self::Minute,
        Self::Hour,
        Self::Day,
        Self::Week,
        Self::Month,
        Self::Year,
    ];

    /// As it is stored, and as SDKs and people write it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Minute => "minute",
            Self::Hour => "hour",
            Self::Day => "day",
            Self::Week => "week",
            Self::Month => "month",
            Self::Year => "year",
        }
    }

    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|unit| unit.name() == name)
    }

    /// The most minutes that one can have.
    fn minutes(self) -> i64 {
        const DAY: i64 = 24 * 60;
        match self {
            Self::Minute => 1,
            Self::Hour => 60,
            Self::Day => DAY,
            Self::Week => 7 * DAY,
            Self::Month => 31 * DAY,
            Self::Year => 366 * DAY,
        }
    }
}

impl Schedule {
    /// `None` if it is not a crontab, or one that never comes, such as the 30th of February.
    pub fn crontab(text: &str) -> Option<Self> {
        if text.len() > LONGEST_CRONTAB {
            return None;
        }
        let fields: Vec<_> = text.split_whitespace().collect();
        let text = fields.join(" ");
        Crontab::read(&text).map(|_| Self::Crontab(text))
    }

    /// `None` if it is too short or too long.
    pub fn interval(every: i64, unit: Unit) -> Option<Self> {
        let is_valid = (1..=Self::longest_interval(unit)).contains(&every);
        is_valid.then_some(Self::Interval { every, unit })
    }

    /// The most that an interval can have of `unit`.
    pub fn longest_interval(unit: Unit) -> i64 {
        LONGEST_INTERVAL / unit.minutes()
    }
}

impl FromSql for Unit {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        Self::named(value.as_str()?).ok_or(FromSqlError::InvalidType)
    }
}

/// A [`Schedule`], ready to find its times.
pub enum Times {
    Crontab(Crontab, TimeZone),
    Interval { every: i64, unit: Unit },
}

impl Schedule {
    /// `None` if this version of Warder cannot read it any more.
    pub fn times(&self, time_zone: &str) -> Option<Times> {
        Some(match self {
            Self::Crontab(text) => {
                let zone = TimeZone::get(time_zone).unwrap_or(TimeZone::UTC);
                Times::Crontab(Crontab::read(text)?, zone)
            }
            &Self::Interval { every, unit } => Times::Interval { every, unit },
        })
    }
}

impl Times {
    /// The first time after `after`, at which a run started if this is an interval.
    pub fn next(&self, after: Timestamp) -> Option<Timestamp> {
        match self {
            Self::Crontab(crontab, zone) => crontab.next(after, zone),
            Self::Interval { every, unit } => {
                let every = *every;
                let span = match unit {
                    Unit::Minute => every.minutes(),
                    Unit::Hour => every.hours(),
                    Unit::Day => every.days(),
                    Unit::Week => every.weeks(),
                    Unit::Month => every.months(),
                    Unit::Year => every.years(),
                };
                let next = Offset::UTC.to_datetime(after).checked_add(span).ok()?;
                Offset::UTC.to_timestamp(next).ok()
            }
        }
    }
}
