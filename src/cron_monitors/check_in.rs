//! What a job says about one of its runs, and the settings of its Cron Monitor that it may send with it.

use std::time::Duration;

use jiff::tz::TimeZone;
use percent_encoding::percent_decode_str;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::form_urlencoded;

use super::schedule::{Schedule, Unit};
use crate::events::{hex_id, name, parse_payload};

/// The Environment of a job that names none. SDKs call it that, too.
pub const ENVIRONMENT: &str = "production";

/// The longest that a run can claim it took.
const LONGEST_RUN: Duration = Duration::from_secs(366 * 24 * 60 * 60);

/// The most minutes that a run may start late or take, which is a year.
pub const MOST_MINUTES: u32 = 366 * 24 * 60;

/// The most runs in a row that open or resolve an Issue.
pub const MOST_RUNS: u32 = 1000;

/// It waits in the Backlog in this form, with nothing else of what the SDK sent, so an older one must still be read.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct CheckIn {
    pub slug: String,
    pub environment: String,
    /// Which run it is. `None` is the latest one in progress, for a result.
    pub id: Option<[u8; 16]>,
    pub status: Status,
    /// How long the job says that the run took, in milliseconds.
    pub took: Option<i64>,
    pub settings: Settings,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub enum Status {
    InProgress,
    Ended(Outcome),
}

/// How a run ended.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub enum Outcome {
    Succeeded,
    Failed,
}

/// Those that were sent. One that Warder cannot use is left out, so that it never costs anyone the run.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Settings {
    pub schedule: Option<Schedule>,
    /// Its name in the IANA's database.
    pub time_zone: Option<String>,
    /// In minutes, as is the next.
    pub may_start_late: Option<u32>,
    pub may_take: Option<u32>,
    pub failures_to_open: Option<u32>,
    pub successes_to_resolve: Option<u32>,
}

/// It does not say which run of which job it is about.
#[derive(Debug)]
pub struct Malformed;

/// What is wrong in the address that a job without an SDK called.
#[derive(Clone, Copy, Debug)]
pub enum Mistake {
    Slug,
    Status,
    Environment,
    Id,
    Duration,
}

impl Outcome {
    /// As it is stored, and as SDKs write it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Succeeded => "ok",
            Self::Failed => "error",
        }
    }

    pub fn named(name: &str) -> Option<Self> {
        let mut all = [Self::Succeeded, Self::Failed].into_iter();
        all.find(|outcome| outcome.name() == name)
    }
}

impl Status {
    fn named(name: &str) -> Option<Self> {
        match name {
            "in_progress" => Some(Self::InProgress),
            name => Outcome::named(name).map(Self::Ended),
        }
    }
}

impl CheckIn {
    /// Reads what an SDK sent. `None` is one with a status that Warder has no use for, such as `missed`, which it finds
    /// out by itself.
    pub fn read(payload: &[u8]) -> Result<Option<Self>, Malformed> {
        let sent = parse_payload(payload).ok_or(Malformed)?;
        let slug = name(&sent["monitor_slug"]).ok_or(Malformed)?;
        let status = sent["status"].as_str().ok_or(Malformed)?;
        let Some(status) = Status::named(status) else {
            return Ok(None);
        };
        let id = match &sent["check_in_id"] {
            Value::Null => None,
            Value::String(id) => Some(hex_id(id).ok_or(Malformed)?),
            _ => return Err(Malformed),
        };
        Ok(Some(Self {
            slug,
            environment: name(&sent["environment"]).unwrap_or_else(|| ENVIRONMENT.to_owned()),
            id: id.filter(|id| *id != [0; 16]),
            status,
            took: sent["duration"].as_f64().and_then(milliseconds),
            settings: Settings::read(&sent["monitor_config"]),
        }))
    }

    /// As it waits in the Backlog.
    pub fn to_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("its keys are text")
    }

    /// Reads what a job without an SDK put into the address that it called: the slug, as the path has it, and the query.
    /// An empty field is the same as none, as a script may have nothing to put there.
    ///
    /// Unlike in what SDKs send, nothing that is wrong is left out: whoever wrote the script would never learn of it.
    pub fn in_address(slug: &str, query: &str) -> Result<Self, Mistake> {
        let field = |name: &str| {
            let mut fields = form_urlencoded::parse(query.as_bytes());
            let field = fields.find(|(it, _)| it == name)?;
            Some(field.1.trim().to_owned()).filter(|value| !value.is_empty())
        };
        let slug = percent_decode_str(slug).decode_utf8_lossy();
        let environment = match field("environment") {
            Some(environment) => name(&environment.into()).ok_or(Mistake::Environment)?,
            None => ENVIRONMENT.to_owned(),
        };
        let id = field("check_in_id").map(|id| hex_id(&id).ok_or(Mistake::Id));
        let took = field("duration").map(|seconds| {
            let seconds = seconds.parse().ok();
            seconds.and_then(milliseconds).ok_or(Mistake::Duration)
        });
        Ok(Self {
            slug: name(&slug.into()).ok_or(Mistake::Slug)?,
            status: field("status")
                .and_then(|status| Status::named(&status))
                .ok_or(Mistake::Status)?,
            environment,
            id: id.transpose()?.filter(|id| *id != [0; 16]),
            took: took.transpose()?,
            settings: Settings::default(),
        })
    }
}

fn milliseconds(seconds: f64) -> Option<i64> {
    let took = Duration::try_from_secs_f64(seconds).ok();
    let took = took.filter(|took| *took <= LONGEST_RUN)?;
    i64::try_from(took.as_millis()).ok()
}

impl Settings {
    fn read(sent: &Value) -> Self {
        Self {
            schedule: schedule(&sent["schedule"]),
            time_zone: sent["timezone"].as_str().and_then(time_zone),
            may_start_late: count(&sent["checkin_margin"], MOST_MINUTES),
            may_take: count(&sent["max_runtime"], MOST_MINUTES),
            failures_to_open: count(&sent["failure_issue_threshold"], MOST_RUNS),
            successes_to_resolve: count(&sent["recovery_threshold"], MOST_RUNS),
        }
    }
}

fn schedule(sent: &Value) -> Option<Schedule> {
    let value = &sent["value"];
    match sent["type"].as_str()? {
        "crontab" => Schedule::crontab(value.as_str()?),
        "interval" => {
            let unit = Unit::named(sent["unit"].as_str()?)?;
            Schedule::interval(whole(value)?, unit)
        }
        _ => None,
    }
}

/// The name of the time zone as the database writes it, if there is one.
pub fn time_zone(name: &str) -> Option<String> {
    let found = TimeZone::get(name).ok()?;
    found.iana_name().map(str::to_owned)
}

/// A number from 1 to `most`.
fn count(sent: &Value, most: u32) -> Option<u32> {
    let count = u32::try_from(whole(sent)?).ok();
    count.filter(|count| (1..=most).contains(count))
}

/// A whole number, which some languages write as `5.0`.
fn whole(sent: &Value) -> Option<i64> {
    let written = || {
        sent.as_f64()
            .filter(|it| it.fract() == 0.0 && it.abs() < 1e15)
    };
    sent.as_i64().or_else(|| written().map(|it| it as i64))
}
