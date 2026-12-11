//! Reads crontabs, and finds their times as cron does, also when the clocks change.

use jiff::{
    SignedDuration, Timestamp, ToSpan,
    civil::{Date, DateTime, Time},
    tz::{Offset, TimeZone},
};

/// How far ahead a time is looked for. The rarest day is a 29th of February that has to be a certain weekday, which can
/// take 40 years.
const YEARS_AHEAD: i64 = 41;

/// How far back, in minutes.
const FARTHEST_BACK: i64 = YEARS_AHEAD * 366 * 24 * 60;

/// The numbers that each field chooses, each as a bit.
#[derive(Debug)]
pub struct Crontab {
    minutes: u64,
    hours: u64,
    days: u64,
    months: u64,
    /// Sunday is 0.
    weekdays: u64,
    /// Whether a day has to be in both fields for days. If neither begins with a star, one of them is enough.
    needs_both: bool,
    /// Whether neither its minutes nor its hours begin with a star. When the clocks change, cron sees to it that such a
    /// job neither is left out nor runs twice. The others go by the time that really passes.
    is_fixed: bool,
}

impl Crontab {
    /// Reads five fields with a space between them, or a name such as `@daily`. `None` if it is not a crontab, or one
    /// that never comes.
    pub fn read(text: &str) -> Option<Self> {
        let text = match text {
            "@yearly" | "@annually" => "0 0 1 1 *",
            "@monthly" => "0 0 1 * *",
            "@weekly" => "0 0 * * 0",
            "@daily" | "@midnight" => "0 0 * * *",
            "@hourly" => "0 * * * *",
            text => text,
        };
        let fields: Vec<_> = text.split(' ').collect();
        let [minutes, hours, days, months, weekdays] = fields[..] else {
            return None;
        };
        let any = |field| if field == "?" { "*" } else { field };
        let (days, weekdays) = (any(days), any(weekdays));
        let has_star = |field: &str| field.starts_with('*');
        let chosen = WEEKDAYS.read(weekdays)?;
        let crontab = Self {
            minutes: MINUTES.read(minutes)?,
            hours: HOURS.read(hours)?,
            days: DAYS.read(days)?,
            months: MONTHS.read(months)?,
            weekdays: chosen | chosen >> 7,
            needs_both: has_star(days) || has_star(weekdays),
            is_fixed: !has_star(minutes) && !has_star(hours),
        };
        crontab.has_days().then_some(crontab)
    }

    /// Whether there is such a day.
    fn has_days(&self) -> bool {
        // Each day of a month is any weekday in some year.
        if !self.needs_both {
            return true;
        }
        let longest = (1..).zip([31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]);
        let mut longest = longest.filter(|(month, _)| has(self.months, *month));
        longest.any(|(_, days)| self.days.trailing_zeros() <= days)
    }

    fn has_day(&self, date: Date) -> bool {
        let day = has(self.days, date.day());
        let weekday = has(self.weekdays, date.weekday().to_sunday_zero_offset());
        if self.needs_both {
            day && weekday
        } else {
            day || weekday
        }
    }

    /// The first time from `from` on and before `before`, for clocks that never change.
    fn first(&self, from: DateTime, before: DateTime) -> Option<DateTime> {
        let mut date = from.date();
        let mut earliest = from.time();
        if earliest.second() > 0 || earliest.subsec_nanosecond() > 0 {
            let minute = Time::constant(earliest.hour(), earliest.minute(), 0, 0);
            let next = date.to_datetime(minute).checked_add(1.minute()).ok()?;
            (date, earliest) = (next.date(), next.time());
        }
        while date <= before.date() {
            if !has(self.months, date.month()) {
                date = date.last_of_month().tomorrow().ok()?;
                earliest = Time::midnight();
                continue;
            }
            if self.has_day(date)
                && let Some(time) = self.first_of_day(earliest)
            {
                return Some(date.to_datetime(time)).filter(|found| *found < before);
            }
            date = date.tomorrow().ok()?;
            earliest = Time::midnight();
        }
        None
    }

    fn first_of_day(&self, earliest: Time) -> Option<Time> {
        let hours = (earliest.hour()..24).filter(|hour| has(self.hours, *hour));
        let mut times = hours.filter_map(|hour| {
            let is_first = hour == earliest.hour();
            let minute = if is_first { earliest.minute() } else { 0 };
            let minute = (minute..60).find(|minute| has(self.minutes, *minute))?;
            Some(Time::constant(hour, minute, 0, 0))
        });
        times.next()
    }

    /// The first time after `after`, for the clocks in `zone`.
    pub fn next(&self, after: Timestamp, zone: &TimeZone) -> Option<Timestamp> {
        let end = Offset::UTC.to_datetime(after);
        let end = end.checked_add(YEARS_AHEAD.years()).ok()?;
        self.next_before(after, Offset::UTC.to_timestamp(end).ok()?, zone)
    }

    /// The same, if it is before `end`.
    ///
    /// This goes from one change of the clocks to the next, as between them it is easy.
    fn next_before(&self, after: Timestamp, end: Timestamp, zone: &TimeZone) -> Option<Timestamp> {
        let mut from = after.checked_add(SignedDuration::from_millis(1)).ok()?;
        let instant = SignedDuration::from_nanos(1);
        while from < end {
            let offset = zone.to_offset(from);
            let mut first = offset.to_datetime(from);
            let last_change = zone.preceding(from.checked_add(instant).ok()?).next();
            if let Some(change) = last_change.filter(|_| self.is_fixed) {
                let change = change.timestamp();
                let before = change.checked_sub(instant).ok()?;
                let old = zone.to_offset(before).to_datetime(change);
                let new = offset.to_datetime(change);
                // What was left out comes right after the change.
                if from == change && self.first(old, new).is_some() {
                    return Some(change);
                }
                // What came before the clocks were set back does not come again.
                first = first.max(old);
            }
            let next_change = zone.following(from).next();
            let until = next_change.map_or(end, |change| change.timestamp().min(end));
            if let Some(found) = self.first(first, offset.to_datetime(until)) {
                return offset.to_timestamp(found).ok();
            }
            from = until;
        }
        None
    }

    /// The last time that is not after `until`.
    pub fn last(&self, until: Timestamp, zone: &TimeZone) -> Option<Timestamp> {
        let end = until.checked_add(SignedDuration::from_millis(1)).ok()?;
        let next = |after| self.next_before(after, end, zone);
        let mut minutes = 1;
        let mut last = loop {
            let from = until.checked_sub(SignedDuration::from_mins(minutes)).ok()?;
            if let Some(found) = next(from) {
                break found;
            }
            minutes *= 2;
            if minutes > 2 * FARTHEST_BACK {
                return None;
            }
        };
        // There is none after this, and two are at least a minute apart.
        let mut none_after = until;
        while none_after.duration_since(last) >= SignedDuration::from_mins(1) {
            let middle = last + none_after.duration_since(last) / 2;
            match next(middle) {
                Some(found) => last = found,
                None => none_after = middle,
            }
        }
        Some(last)
    }
}

fn has(chosen: u64, number: i8) -> bool {
    chosen & 1 << number != 0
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
