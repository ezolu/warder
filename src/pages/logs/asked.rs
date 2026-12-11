//! What someone asks of the Logs. All of it is in the address, so that a link shows the same to others.

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use url::form_urlencoded;

use crate::{
    events,
    logs::{Kept, Period, Position, Search, period_around, trace_term},
    pages::{date, failure::Failure},
};

/// The ranges that are offered, each with its name in the address and how it is shown.
pub const RANGES: [(&str, &str, SignedDuration); 5] = [
    ("15m", "15 minutes", SignedDuration::from_mins(15)),
    (USUAL, "1 hour", SignedDuration::from_hours(1)),
    ("24h", "24 hours", SignedDuration::from_hours(24)),
    ("7d", "7 days", SignedDuration::from_hours(7 * 24)),
    ("30d", "30 days", SignedDuration::from_hours(30 * 24)),
];

/// The range of a page that was asked for nothing else.
const USUAL: &str = "1h";

/// The view that counts Log patterns.
const PATTERNS: &str = "patterns";

/// The view that shows Logs as they arrive.
const STREAM: &str = "stream";

/// How the Logs are shown.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum View {
    List,
    Patterns,
    Stream,
}

/// The order in which the Log patterns that are seen since the latest hour come first.
const NEWEST: &str = "newest";

/// The longest that one search can cover (ADR 0021).
const LONGEST: SignedDuration = SignedDuration::from_hours(31 * 24);

/// What is stored of a time.
const MICROSECOND: SignedDuration = SignedDuration::from_micros(1);

/// The fields of the address, as they were typed. An empty one is the same as none.
#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub struct Asked {
    /// The search.
    pub q: String,
    /// How far back it goes: one of [`RANGES`].
    pub range: String,
    /// The dates that it covers, instead of a range. Without `until`, it goes on until now.
    pub from: String,
    pub until: String,
    /// How the Logs are shown: empty for a list, [`PATTERNS`] or [`STREAM`].
    pub view: String,
    /// Which Log patterns come first: empty for those with the most Logs, or [`NEWEST`].
    pub order: String,
    /// When the first page was opened, if this is one that follows. The range stays what it was then, or
    /// the oldest Logs would leave it from one page to the next.
    pub at: String,
    /// The page has the Logs before this [`Position`].
    pub before: String,
    /// On the page of one Log: whether it was opened from the list of all Projects.
    #[serde(deserialize_with = "is_there")]
    pub all: bool,
}

fn is_there<'de, D: Deserializer<'de>>(field: D) -> Result<bool, D::Error> {
    String::deserialize(field).map(|text| !text.is_empty())
}

/// Why there is no time to search.
pub enum NoPeriod {
    /// What is wrong with each of the dates, for whoever typed them.
    Dates {
        from: Option<&'static str>,
        until: Option<&'static str>,
    },
    /// Nobody typed it.
    Address,
}

impl Asked {
    /// All Logs of the trace with the id `trace`, which had something at `moment`.
    pub fn of_trace(trace: &[u8; 16], moment: Timestamp) -> Self {
        let Period { since, until } = period_around(moment);
        // The address has whole seconds.
        let until = until.checked_add(SignedDuration::from_secs(1));
        Self {
            q: trace_term(trace),
            from: in_field(&since),
            until: in_field(&until.unwrap_or(Timestamp::MAX)),
            ..Self::default()
        }
    }

    /// The last Log of the page before this one, if it is not the first.
    pub fn before(&self) -> Result<Option<Position>, Failure> {
        let before = Some(&self.before).filter(|it| !it.is_empty());
        let before = before.map(|position| position.parse()).transpose();
        before.map_err(|_| Failure::NotFound)
    }

    pub fn view(&self) -> Result<View, Failure> {
        match self.view.as_str() {
            "" => Ok(View::List),
            PATTERNS => Ok(View::Patterns),
            STREAM => Ok(View::Stream),
            _ => Err(Failure::NotFound),
        }
    }

    pub fn is_newest_first(&self) -> Result<bool, Failure> {
        match self.order.as_str() {
            "" => Ok(false),
            NEWEST => Ok(true),
            _ => Err(Failure::NotFound),
        }
    }

    /// The same search as a list, from its first page.
    pub fn list(&self) -> Self {
        Self {
            view: String::new(),
            order: String::new(),
            ..self.first()
        }
    }

    /// The same search in the Patterns view.
    pub fn patterns(&self, newest_first: bool) -> Self {
        Self {
            view: PATTERNS.to_owned(),
            order: if newest_first { NEWEST } else { "" }.to_owned(),
            ..self.first()
        }
    }

    /// The same search in the Stream view.
    pub fn stream(&self) -> Self {
        Self {
            view: STREAM.to_owned(),
            ..self.list()
        }
    }

    /// Whether it can find Logs that are written after `now`.
    pub fn goes_on(&self, now: Timestamp) -> bool {
        self.period(now).is_ok_and(|period| period.until > now)
    }

    pub fn has_dates(&self) -> bool {
        !self.from.is_empty() || !self.until.is_empty()
    }

    pub fn range(&self) -> &str {
        match self.range.as_str() {
            _ if self.has_dates() => "",
            "" => USUAL,
            range => range,
        }
    }

    /// The time to search, if it is now `now`.
    pub fn period(&self, now: Timestamp) -> Result<Period, NoPeriod> {
        let opened_at = match self.at.as_str() {
            "" => now,
            at => at.parse().map_err(|_| NoPeriod::Address)?,
        };
        // With the Logs of this very moment.
        let end = opened_at.checked_add(MICROSECOND);
        let end = end.map_err(|_| NoPeriod::Address)?;
        if !self.has_dates() {
            let mut ranges = RANGES.iter();
            let range = ranges.find(|(name, ..)| *name == self.range());
            let (.., length) = range.ok_or(NoPeriod::Address)?;
            let since = opened_at.checked_sub(*length);
            let since = since.map_err(|_| NoPeriod::Address)?;
            return Ok(Period { since, until: end });
        }
        const UNREADABLE: &str = "Enter a date and a time, such as 2030-01-31T14:00.";
        let since = time(&self.from);
        let until = match self.until.trim() {
            "" => Some(end),
            until => time(until),
        };
        let (Some(since), Some(until)) = (since, until) else {
            return Err(NoPeriod::Dates {
                from: since.is_none().then_some(UNREADABLE),
                until: until.is_none().then_some(UNREADABLE),
            });
        };
        let length = until.duration_since(since);
        let problem = if length <= SignedDuration::ZERO {
            "This has to be after the start."
        } else if length > LONGEST {
            "This is more than 31 days after the start. One search can cover up to 31."
        } else {
            return Ok(Period { since, until });
        };
        Err(NoPeriod::Dates {
            from: None,
            until: Some(problem),
        })
    }

    /// The first page of the same search.
    pub fn first(&self) -> Self {
        Self {
            at: String::new(),
            before: String::new(),
            all: false,
            ..self.clone()
        }
    }

    /// What is saved of it. `None` if it has a mistake, except that its dates may be too far apart by now.
    pub fn kept(&self) -> Option<Kept> {
        let date = |typed: &str| match typed.trim() {
            "" => Some(String::new()),
            typed => time(typed).map(|time| time.to_string()),
        };
        let order = match self.view().ok()? {
            View::Patterns if self.is_newest_first().ok()? => NEWEST,
            _ => "",
        };
        Some(Kept {
            search: Search::parse(&self.q).ok()?,
            range: self.range().to_owned(),
            from: date(&self.from)?,
            until: date(&self.until)?,
            view: self.view.clone(),
            order: order.to_owned(),
        })
    }

    /// The page that goes on before `position`, if the one before it was opened at `now`.
    pub fn older(&self, position: Position, now: Timestamp) -> Self {
        let mut older = self.clone();
        if older.at.is_empty() {
            older.at = now.to_string();
        }
        older.before = position.to_string();
        older
    }

    pub fn in_range(&self, range: &str) -> Self {
        Self {
            q: self.q.clone(),
            range: range.to_owned(),
            view: self.view.clone(),
            order: self.order.clone(),
            ..Self::default()
        }
    }

    /// The same search, over a time that has `time` in it: the same if it can be, or one that is offered.
    pub fn around(&self, time: Timestamp, now: Timestamp) -> Self {
        let offered = RANGES.iter().map(|(name, ..)| self.in_range(name));
        let mut asked = [self.first()].into_iter().chain(offered);
        let has_it = |asked: &Self| {
            let period = asked.period(now);
            period.is_ok_and(|period| (period.since..period.until).contains(&time))
        };
        asked.find(has_it).unwrap_or_else(|| {
            let near = SignedDuration::from_mins(30);
            let write = |time: Result<Timestamp, _>| time.map(|it| in_field(&it));
            Self {
                from: write(time.checked_sub(near)).unwrap_or_default(),
                until: write(time.checked_add(near)).unwrap_or_default(),
                ..self.in_range("")
            }
        })
    }

    /// The address of `page` with all this in it.
    pub fn address(&self, page: &str) -> String {
        let range = Some(self.range()).filter(|range| *range != USUAL);
        let fields = [
            ("q", self.q.trim()),
            ("range", range.unwrap_or_default()),
            ("from", self.from.trim()),
            ("until", self.until.trim()),
            ("view", &self.view),
            ("order", &self.order),
            ("at", &self.at),
            ("before", &self.before),
            ("all", if self.all { "1" } else { "" }),
        ];
        let mut query = form_urlencoded::Serializer::new(String::new());
        query.extend_pairs(fields.into_iter().filter(|(_, value)| !value.is_empty()));
        match query.finish().as_str() {
            "" => page.to_owned(),
            query => format!("{page}?{query}"),
        }
    }

    /// The time that it covers, in words that follow "in".
    pub fn in_words(&self, period: &Period) -> String {
        let mut ranges = RANGES.iter();
        match ranges.find(|(name, ..)| *name == self.range()) {
            Some((USUAL, ..)) => "the last hour".to_owned(),
            Some((_, shown, _)) => format!("the last {shown}"),
            None => format!(
                "the time from {} to {}",
                date(&period.since),
                date(&period.until)
            ),
        }
    }
}

impl From<&Kept> for Asked {
    fn from(kept: &Kept) -> Self {
        Self {
            q: kept.search.text(),
            range: kept.range.clone(),
            from: kept.from.clone(),
            until: kept.until.clone(),
            view: kept.view.clone(),
            order: kept.order.clone(),
            ..Self::default()
        }
    }
}

fn time(typed: &str) -> Option<Timestamp> {
    events::time(&Value::from(typed.trim()))
}

/// What a field for dates shows for what was typed, which can come from an address in another form.
pub fn shown(typed: &str) -> String {
    time(typed).map_or_else(|| typed.to_owned(), |time| in_field(&time))
}

fn in_field(time: &Timestamp) -> String {
    time.strftime("%Y-%m-%dT%H:%M:%S").to_string()
}
