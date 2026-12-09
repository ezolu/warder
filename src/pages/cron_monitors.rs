//! The Cron Monitors of a Project, and each with its runs and settings. Every Member can read them.

use askama::Template;
use axum::{
    extract::{Query, State},
    response::Response,
};
use jiff::Timestamp;
use serde::Deserialize;
use url::form_urlencoded;

use super::{
    App, date,
    failure::Failure,
    frames::{self, Section},
    number,
    projects::{CronMonitorId, OpenProject},
    visit::Visit,
};
use crate::{
    cron_monitors::{
        CronMonitor, ENVIRONMENT, Environment, Listed, Outcome, Run, Runs, Schedule, SetByCode,
        State as RunState,
    },
    events::State as IssueState,
    links::Link,
    people::Member,
    projects::Project,
};

/// The page of a Project that has the list.
const PAGE: &str = "cron-monitors";

/// How many Environments the list shows of each. Its page has them all.
const ENVIRONMENTS_LISTED: usize = 5;

/// What the address of the list can have.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct AskedOfList {
    /// The page has those after this slug.
    after: String,
}

/// What the address of one can have. An empty field is the same as none.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Asked {
    environment: String,
    /// The page has the runs after this position.
    after: String,
}

#[derive(Template)]
#[template(path = "cron_monitors/list.html")]
struct List<'a> {
    visit: &'a Visit,
    member: &'a Member,
    project: &'a Project,
    listed: &'a Listed,
    is_first_page: bool,
}

#[derive(Template)]
#[template(path = "cron_monitors/monitor.html")]
struct Monitor<'a> {
    visit: &'a Visit,
    member: &'a Member,
    project: &'a Project,
    monitor: &'a CronMonitor,
    environments: &'a [Environment],
    /// The one whose runs show.
    environment: &'a Environment,
    runs: &'a Runs,
    /// `None` if the Project has no active key.
    without_sdk: Option<WithoutSdk>,
    now: Timestamp,
}

/// How the job can check in without an SDK.
struct WithoutSdk {
    /// For a run that succeeded.
    address: String,
    /// A line of a crontab that reports how each run ended.
    crontab: String,
    /// A script that also reports when the run starts.
    script: String,
}

impl WithoutSdk {
    /// `address` is that of the Cron Monitor, without a query.
    fn new(address: &str, monitor: &CronMonitor, environment: &str) -> Self {
        let environment = match environment {
            ENVIRONMENT => String::new(),
            name => {
                let mut query = form_urlencoded::Serializer::new(String::new());
                format!("&{}", query.append_pair("environment", name).finish())
            }
        };
        let with = |address: &str, status: &str| format!("{address}?status={status}{environment}");
        // In double quotes, nothing else in an address means something to a shell. It is silent unless it fails, as cron
        // sends an email with whatever a job prints.
        let in_shell = address.replace('$', "\\$");
        let curl = |status| {
            let address = with(&in_shell, status);
            format!("curl -fsS -m 30 -o /dev/null \"{address}\"")
        };
        let (start, end) = (curl("in_progress"), curl("$s"));
        let job = "/path/to/job && s=ok || s=error";
        let times = match &monitor.schedule {
            Schedule::Crontab(crontab) => crontab,
            Schedule::Interval { .. } => "SCHEDULE",
        };
        // To cron, a percent sign is the end of the command.
        let command = format!("{job}; {end}").replace('%', "\\%");
        Self {
            address: with(address, "ok"),
            crontab: format!("{times} {command}"),
            script: format!("{start}\n{job}\n{end}"),
        }
    }
}

/// What templates use.
impl List<'_> {
    fn to(&self, address: &str) -> Link {
        let address = self.project.address(address);
        let links = &self.visit.links;
        links.in_organisation(&self.member.organisation, &address)
    }

    fn open(&self, monitor: &CronMonitor) -> Link {
        self.to(&format!("{PAGE}/{}", monitor.id))
    }

    fn next(&self, after: &str) -> Link {
        self.to(&with(PAGE, &[("after", after)]))
    }
}

impl Monitor<'_> {
    fn to(&self, address: &str) -> Link {
        let address = self.project.address(address);
        let links = &self.visit.links;
        links.in_organisation(&self.member.organisation, &address)
    }

    /// The same one with the runs in `environment`, from the last or from after `after`.
    fn runs_in(&self, environment: &Environment, after: &str) -> Link {
        self.to(&runs_in(self.monitor.id, &environment.name, after))
    }

    /// The page of the Issue with the id `issue`.
    fn issue(&self, issue: &i64) -> Link {
        self.to(&format!("issues/{issue}"))
    }

    fn is_open(&self, environment: &Environment) -> bool {
        environment.name == self.environment.name
    }

    /// The name of each setting with its value, and whether the last run sent it.
    fn settings(&self) -> Vec<(&'static str, String, bool)> {
        let monitor = self.monitor;
        let minutes = |minutes: u32| format!("{} min", number(minutes));
        let runs = |count: u32, one: &str, more: &str| match count {
            1 => format!("1 {one}"),
            count => format!("{} {more} in a row", number(count)),
        };
        let time_zone = match monitor.schedule {
            Schedule::Crontab(_) => Some(monitor.time_zone.clone()),
            Schedule::Interval { .. } => None,
        };
        let failures = runs(monitor.failures_to_open, "failure", "failures");
        let successes = runs(monitor.successes_to_resolve, "success", "successes");
        let late = minutes(monitor.may_start_late);
        let settings = [
            (
                "Schedule",
                Some(monitor.schedule.shown()),
                SetByCode::SCHEDULE,
            ),
            ("Time zone", time_zone, SetByCode::TIME_ZONE),
            ("May start late by", Some(late), SetByCode::MAY_START_LATE),
            (
                "May take up to",
                Some(minutes(monitor.may_take)),
                SetByCode::MAY_TAKE,
            ),
            (
                "Opens an Issue after",
                Some(failures),
                SetByCode::FAILURES_TO_OPEN,
            ),
            (
                "Resolves it after",
                Some(successes),
                SetByCode::SUCCESSES_TO_RESOLVE,
            ),
        ];
        let settings = settings.into_iter();
        settings
            .filter_map(|(name, value, setting)| {
                Some((name, value?, monitor.set_by_code.has(setting)))
            })
            .collect()
    }
}

/// The page of a Project with the runs of the Cron Monitor with the id `monitor` in `environment`, from the last or from
/// after `after`.
pub fn runs_in(monitor: i64, environment: &str, after: &str) -> String {
    let page = format!("{PAGE}/{monitor}");
    with(&page, &[("environment", environment), ("after", after)])
}

/// `page` with those of `fields` in its address that are not empty.
fn with(page: &str, fields: &[(&str, &str)]) -> String {
    let mut query = form_urlencoded::Serializer::new(String::new());
    query.extend_pairs(fields.iter().filter(|(_, value)| !value.is_empty()));
    match query.finish().as_str() {
        "" => page.to_owned(),
        query => format!("{page}?{query}"),
    }
}

impl Schedule {
    fn shown(&self) -> String {
        match self {
            Self::Crontab(crontab) => crontab.clone(),
            Self::Interval { every: 1, unit } => format!("Every {}", unit.name()),
            Self::Interval { every, unit } => format!("Every {} {}s", number(*every), unit.name()),
        }
    }
}

impl CronMonitor {
    /// When it runs, in one line.
    fn when(&self) -> String {
        match &self.schedule {
            Schedule::Crontab(crontab) => format!("{crontab}, {}", self.time_zone),
            schedule => schedule.shown(),
        }
    }
}

impl Run {
    fn result(&self) -> &'static str {
        match self.state {
            RunState::InProgress => "In progress",
            RunState::NoResult => "No result",
            RunState::Missed => "Missed",
            RunState::TooLong => "Took too long",
            RunState::Ended(Outcome::Succeeded) => "Succeeded",
            RunState::Ended(Outcome::Failed) => "Failed",
        }
    }

    /// The colours of its badge.
    fn variant(&self) -> &'static str {
        match self.state {
            RunState::InProgress => "info",
            RunState::NoResult => "warning",
            RunState::Ended(Outcome::Succeeded) => "success",
            RunState::Missed | RunState::TooLong | RunState::Ended(Outcome::Failed) => {
                "destructive"
            }
        }
    }

    fn expected(&self) -> String {
        self.due_at
            .map_or_else(|| "Extra".to_owned(), |due| date(&due))
    }

    fn started(&self) -> String {
        match self.state {
            RunState::Missed => "Not started".to_owned(),
            _ => date(&self.started_at),
        }
    }

    fn took(&self, now: &Timestamp) -> String {
        match (self.state, self.took) {
            (RunState::Missed, _) => "–".to_owned(),
            (RunState::InProgress | RunState::TooLong, _) if !self.has_ended => {
                let so_far = now.as_millisecond() - self.started_at.as_millisecond();
                format!("{} so far", duration(so_far / 1000 * 1000))
            }
            (_, Some(took)) => duration(took),
            (_, None) => "Not reported".to_owned(),
        }
    }
}

/// So many milliseconds, in the two largest units that it has: `1.5 s`, `3 min 20 s`, `2 h 5 min`.
fn duration(milliseconds: i64) -> String {
    let milliseconds = milliseconds.max(0);
    let seconds = milliseconds / 1000;
    let (large, large_unit, small, small_unit) = match seconds {
        0..60 => {
            let tenths = milliseconds / 100 % 10;
            return match (seconds, tenths) {
                (0, 0) if milliseconds > 0 => format!("{milliseconds} ms"),
                (_, 0) => format!("{seconds} s"),
                _ => format!("{seconds}.{tenths} s"),
            };
        }
        60..3600 => (seconds / 60, "min", seconds % 60, "s"),
        3600..86_400 => (seconds / 3600, "h", seconds / 60 % 60, "min"),
        _ => (seconds / 86_400, "d", seconds / 3600 % 24, "h"),
    };
    match small {
        0 => format!("{large} {large_unit}"),
        _ => format!("{large} {large_unit} {small} {small_unit}"),
    }
}

pub async fn list(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
    Query(asked): Query<AskedOfList>,
) -> Result<Response, Failure> {
    let is_first_page = asked.after.is_empty();
    let listed = app.cron_monitors.list(&open.project, asked.after).await?;
    let middle = List {
        visit: &visit,
        member: &member,
        project: &open.project,
        listed: &listed,
        is_first_page,
    };
    let section = Some(Section::ProjectCronMonitors(&open));
    frames::signed_in(&visit, &member, section, "Cron Monitors", &middle)
}

pub async fn monitor(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
    CronMonitorId(id): CronMonitorId,
    Query(asked): Query<Asked>,
) -> Result<Response, Failure> {
    let found = app.cron_monitors.open(&open.project, id).await?;
    let (monitor, environments) = found.ok_or(Failure::NotFound)?;
    let named = |name: &str| environments.iter().find(|it| it.name == name);
    let environment = match asked.environment.as_str() {
        // The one of a job that names none shows first.
        "" => named(ENVIRONMENT).or(environments.first()),
        name => named(name),
    };
    let environment = environment.ok_or(Failure::NotFound)?;
    let after = Some(&asked.after).filter(|it| !it.is_empty());
    let after = after.map(|position| position.parse()).transpose();
    let after = after.map_err(|()| Failure::NotFound)?;
    let runs = app.cron_monitors.runs(environment, after).await?;
    let keys = app.projects.keys(&open.project).await?;
    let active = keys.iter().find(|key| key.revoked_at.is_none());
    let without_sdk = active.map(|key| {
        let links = &app.links;
        let address = links.check_in(open.project.id, &monitor.slug, &key.public_key);
        WithoutSdk::new(&address, &monitor, &environment.name)
    });
    let middle = Monitor {
        visit: &visit,
        member: &member,
        project: &open.project,
        monitor: &monitor,
        environments: &environments,
        environment,
        runs: &runs,
        without_sdk,
        now: app.clock.now(),
    };
    let section = Some(Section::ProjectCronMonitors(&open));
    frames::signed_in(&visit, &member, section, &monitor.name, &middle)
}
