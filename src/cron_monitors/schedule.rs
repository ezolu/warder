//! When a scheduled job is to run.

use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ValueRef};
use serde::{Deserialize, Serialize};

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
    const ALL: [Self; 6] = [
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
        let is_valid = match fields[..] {
            [name] => matches!(
                name,
                "@yearly"
                    | "@annually"
                    | "@monthly"
                    | "@weekly"
                    | "@daily"
                    | "@midnight"
                    | "@hourly"
            ),
            [minutes, hours, days, months, weekdays] => {
                MINUTES.read(minutes).is_some()
                    && HOURS.read(hours).is_some()
                    && is_some_day(days, months, weekdays)
            }
            _ => false,
        };
        is_valid.then(|| Self::Crontab(fields.join(" ")))
    }

    /// `None` if it is too short or too long.
    pub fn interval(every: i64, unit: Unit) -> Option<Self> {
        let is_valid = (1..=LONGEST_INTERVAL / unit.minutes()).contains(&every);
        is_valid.then_some(Self::Interval { every, unit })
    }
}

/// Whether the three fields that choose days can be read, and there is such a day.
fn is_some_day(days: &str, months: &str, weekdays: &str) -> bool {
    let any = |field| if field == "?" { "*" } else { field };
    let fields = (
        DAYS.read(any(days)),
        MONTHS.read(months),
        WEEKDAYS.read(any(weekdays)),
    );
    let (Some(chosen), Some(months), Some(_)) = fields else {
        return false;
    };
    // If both are chosen, either is enough.
    if !any(weekdays).starts_with('*') {
        return true;
    }
    let longest = (1..).zip([31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]);
    let mut longest = longest.filter(|(month, _)| months & 1 << month != 0);
    longest.any(|(_, days)| chosen.trailing_zeros() <= days)
}

/// What one field of a crontab can have.
struct Field {
    first: u32,
    last: u32,
    /// What its numbers are called, from the first on.
    names: &'static [&'static str],
}

const MINUTES: Field = Field {
    first: 0,
    last: 59,
    names: &[],
};
const HOURS: Field = Field {
    first: 0,
    last: 23,
    names: &[],
};
const DAYS: Field = Field {
    first: 1,
    last: 31,
    names: &[],
};
const MONTHS: Field = Field {
    first: 1,
    last: 12,
    names: &[
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ],
};
/// Sunday is both the first and the last.
const WEEKDAYS: Field = Field {
    first: 0,
    last: 7,
    names: &["sun", "mon", "tue", "wed", "thu", "fri", "sat", "sun"],
};

impl Field {
    /// The numbers that `text` chooses, each as a bit.
    fn read(&self, text: &str) -> Option<u64> {
        text.split(',').try_fold(0, |chosen, part| {
            let (range, step) = match part.split_once('/') {
                Some((range, step)) => (range, Some(number(step).filter(|step| *step > 0)?)),
                None => (part, None),
            };
            let (from, to) = match range.split_once('-') {
                _ if range == "*" => (self.first, self.last),
                Some((from, to)) => (self.number(from)?, self.last_number(to)?),
                None => {
                    let from = self.number(range)?;
                    (from, step.map_or(from, |_| self.last))
                }
            };
            let numbers = (from..=to).step_by(step.unwrap_or(1) as usize);
            (from <= to).then(|| numbers.fold(chosen, |chosen, number| chosen | 1 << number))
        })
    }

    fn number(&self, text: &str) -> Option<u32> {
        let mut names = self.names.iter();
        let named = names.position(|name| name.eq_ignore_ascii_case(text));
        let number = match named {
            Some(place) => self.first + u32::try_from(place).ok()?,
            None => number(text)?,
        };
        (self.first..=self.last).contains(&number).then_some(number)
    }

    /// The same for the end of a range, where a name that two numbers have means the last.
    fn last_number(&self, text: &str) -> Option<u32> {
        let is_last = self
            .names
            .last()
            .is_some_and(|name| name.eq_ignore_ascii_case(text));
        if is_last {
            Some(self.last)
        } else {
            self.number(text)
        }
    }
}

/// Digits only: Rust would also read `+5`.
fn number(text: &str) -> Option<u32> {
    let is_number = text.bytes().all(|byte| byte.is_ascii_digit());
    text.parse().ok().filter(|_| is_number)
}

impl FromSql for Unit {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        Self::named(value.as_str()?).ok_or(FromSqlError::InvalidType)
    }
}
