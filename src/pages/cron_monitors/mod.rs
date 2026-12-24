//! The Cron Monitors of a Project, and each with its runs and settings. Every Member can read them. `managing.rs` has
//! what Owners and Admins do with them.

mod charts;
mod fields;
pub mod managing;

use askama::Template;
use axum::{
    extract::{Query, State},
    response::Response,
};
use jiff::Timestamp;
use serde::Deserialize;
use url::form_urlencoded;

use self::{
    charts::{Durations, KINDS, Kind, Lane},
    fields::{CRONTAB, Fields, INTERVAL, Input, Problem, Typed},
};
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
        State as RunState, Timeline,
    },
    events::State as IssueState,
    links::Link,
    people::{Member, Role},
    projects::Project,
};

/// The page of a Project that has the list.
const PAGE: &str = "cron-monitors";

/// The one with the form for a new one.
const NEW: &str = "cron-monitors/new";

/// What the address of the list has as `only` for those with failures in the last 24 hours.
const FAILURES: &str = "failures";

/// What the address of the list can have.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct AskedOfList {
    /// The page has those after this slug.
    after: String,
    /// Which ones it has: [`FAILURES`], or else all.
    only: String,
    /// The id of one that was just deleted.
    deleted: String,
}

/// What the address of one can have. An empty field is the same as none.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Asked {
    environment: String,
    /// The page has the runs after this position.
    after: String,
}

impl Asked {
    /// The last runs in `environment`.
    fn about(environment: &str) -> Self {
        Self {
            environment: environment.to_owned(),
            after: String::new(),
        }
    }
}

#[derive(Template)]
#[template(path = "cron_monitors/list.html")]
struct List<'a> {
    visit: &'a Visit,
    member: &'a Member,
    project: &'a Project,
    listed: &'a Listed,
    is_first_page: bool,
    only_with_failures: bool,
    now: Timestamp,
    was_deleted: bool,
}

#[derive(Template)]
#[template(path = "cron_monitors/monitor.html")]
struct Monitor<'a> {
    visit: &'a Visit,
    member: &'a Member,
    project: &'a Project,
    monitor: &'a CronMonitor,
    environments: &'a [Environment],
    /// The one that shows, with its runs. `None` until the first Check-in.
    open: Option<(&'a Environment, &'a Runs)>,
    /// How long the last runs took. `None` if there are none, or if the page has older ones.
    durations: Option<Durations>,
    /// What the list shows of the same Environment, with that.
    timeline: Option<Timeline>,
    /// Whether the page has older runs than the last.
    is_older: bool,
    /// `None` if the Project has no active key.
    without_sdk: Option<WithoutSdk>,
    fields: Fields,
    /// Code sets what someone wanted to change.
    is_locked: bool,
    now: Timestamp,
}

/// Why the settings were not changed.
enum Refused {
    /// Something is wrong with what was typed.
    Typed(Box<Typed>, Vec<Problem>),
    /// Code sets one of them since the person saw the page.
    SetByCode,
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

impl Member {
    /// Whether they manage the Cron Monitors of `project`, which nobody does while it is archived.
    fn manages_cron_monitors(&self, project: &Project) -> bool {
        self.role >= Role::Admin && project.archived.is_none()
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

    /// The choices of which ones are listed, each with its name, how many there are, its link and whether it is this one.
    fn choices(&self) -> [(&'static str, i64, Link, bool); 2] {
        let Listed {
            all, with_failures, ..
        } = self.listed;
        let failures = self.to(&with(PAGE, &[("only", FAILURES)]));
        [
            ("All", *all, self.to(PAGE), !self.only_with_failures),
            (
                "With failures",
                *with_failures,
                failures,
                self.only_with_failures,
            ),
        ]
    }

    fn next(&self, after: &str) -> Link {
        let only = if self.only_with_failures {
            FAILURES
        } else {
            ""
        };
        self.to(&with(PAGE, &[("only", only), ("after", after)]))
    }

    /// The runs of `monitor` in `environment`, from the last or from after `after`.
    fn runs_in(&self, monitor: &CronMonitor, environment: &Environment, after: &str) -> Link {
        self.to(&runs_in(monitor.id, &environment.name, after))
    }

    /// The times below the timelines, each with its place in percent and how it stands there.
    fn times(&self) -> [(u32, &'static str, String); 5] {
        charts::times(self.now)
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
        self.open
            .is_some_and(|(open, _)| open.name == environment.name)
    }

    /// Whether the job creates it again if it is deleted.
    fn is_created_by_code(&self) -> bool {
        self.monitor.set_by_code.has(SetByCode::SCHEDULE)
    }

    /// The address for something that is done with this one.
    fn manage(&self, action: &str) -> Link {
        self.to(&format!("{PAGE}/{}/{action}", self.monitor.id))
    }

    fn settings(&self) -> Vec<Setting> {
        let monitor = self.monitor;
        let minutes = |minutes: u32| format!("{} min", number(minutes));
        let runs = |count: u32, one: &str, more: &str| match count {
            1 => format!("1 {one}"),
            count => format!("{} {more} in a row", number(count)),
        };
        let failures = runs(monitor.failures_to_open, "failure", "failures");
        let successes = runs(monitor.successes_to_resolve, "success", "successes");
        let late = minutes(monitor.may_start_late);
        let take = minutes(monitor.may_take);
        let when = monitor.schedule.shown();
        let setting = |name, value, code, (called, inputs): (_, &'static [Input])| {
            let is_set_by_code = monitor.set_by_code.has(code);
            let is_editable = self.member.manages_cron_monitors(self.project) && !is_set_by_code;
            Setting {
                name,
                value,
                is_set_by_code,
                form: is_editable.then(|| SettingForm {
                    called,
                    inputs,
                    is_open: self.fields.is_wrong(inputs),
                }),
            }
        };
        let schedule = ("schedule", &[Input::Crontab, Input::Every][..]);
        let mut settings = vec![
            setting(
                "Name",
                monitor.name.clone(),
                SetByCode::default(),
                ("name", &[Input::Name]),
            ),
            Setting {
                name: "Slug",
                value: monitor.slug.clone(),
                is_set_by_code: false,
                form: None,
            },
            setting("Schedule", when, SetByCode::SCHEDULE, schedule),
        ];
        if let Schedule::Crontab(_) = monitor.schedule {
            let zone = monitor.time_zone.clone();
            let form = ("time zone", &[Input::TimeZone][..]);
            settings.push(setting("Time zone", zone, SetByCode::TIME_ZONE, form));
        }
        settings.extend([
            setting(
                "May start late by",
                late,
                SetByCode::MAY_START_LATE,
                ("late start", &[Input::MayStartLate]),
            ),
            setting(
                "May take up to",
                take,
                SetByCode::MAY_TAKE,
                ("time limit", &[Input::MayTake]),
            ),
            setting(
                "Opens an Issue after",
                failures,
                SetByCode::FAILURES_TO_OPEN,
                ("failures", &[Input::FailuresToOpen]),
            ),
            setting(
                "Resolves it after",
                successes,
                SetByCode::SUCCESSES_TO_RESOLVE,
                ("successes", &[Input::SuccessesToResolve]),
            ),
        ]);
        settings
    }
}

/// One line of the settings.
struct Setting {
    name: &'static str,
    value: String,
    is_set_by_code: bool,
    /// `None` if the Member cannot change it.
    form: Option<SettingForm>,
}

struct SettingForm {
    /// What its buttons call the setting.
    called: &'static str,
    inputs: &'static [Input],
    /// Whether it is shown before someone asks for it, because of a mistake.
    is_open: bool,
}

/// What the template uses.
impl SettingForm {
    fn is_schedule(&self) -> bool {
        self.inputs.contains(&Input::Crontab)
    }
}

/// The page of a Project with the list, which says that the one with the id `monitor` was deleted.
fn just_deleted(monitor: i64) -> String {
    format!("{PAGE}?deleted={monitor}")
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

    /// Which of InkFrame's meanings the colour of its badge has.
    fn status(&self) -> &'static str {
        match self.state {
            RunState::InProgress => "information",
            RunState::NoResult => "warning",
            RunState::Ended(Outcome::Succeeded) => "success",
            RunState::Missed | RunState::TooLong | RunState::Ended(Outcome::Failed) => "error",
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
    let only_with_failures = asked.only == FAILURES;
    let cron_monitors = &app.cron_monitors;
    let listing = cron_monitors.list(&open.project, asked.after, only_with_failures);
    let listed = listing.await?;
    let was_deleted = match asked.deleted.parse().ok() {
        Some(id) => app.cron_monitors.open(&open.project, id).await?.is_none(),
        None => false,
    };
    let middle = List {
        visit: &visit,
        member: &member,
        project: &open.project,
        listed: &listed,
        is_first_page,
        only_with_failures,
        now: app.clock.now(),
        was_deleted,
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
    draw(&app, &visit, &member, &open, id, &asked, None).await
}

/// The page of the Cron Monitor with the id `id`.
async fn draw(
    app: &App,
    visit: &Visit,
    member: &Member,
    open: &OpenProject,
    id: i64,
    asked: &Asked,
    refused: Option<Refused>,
) -> Result<Response, Failure> {
    let found = app.cron_monitors.open(&open.project, id).await?;
    let (monitor, environments) = found.ok_or(Failure::NotFound)?;
    let named = |name: &str| environments.iter().find(|it| it.name == name);
    let environment = match asked.environment.as_str() {
        // The one of a job that names none shows first.
        "" => named(ENVIRONMENT).or(environments.first()),
        name => Some(named(name).ok_or(Failure::NotFound)?),
    };
    let after = Some(&asked.after).filter(|it| !it.is_empty());
    let after = after.map(|position| position.parse()).transpose();
    let after = after.map_err(|()| Failure::NotFound)?;
    let runs = match environment {
        Some(environment) => Some(app.cron_monitors.runs(environment, after).await?),
        None => None,
    };
    let is_older = after.is_some();
    let now = app.clock.now();
    let durations = runs.as_ref().filter(|_| !is_older);
    let durations = durations.and_then(|runs| Durations::new(&monitor, &runs.runs, now));
    let timeline = match environment.filter(|_| durations.is_some()) {
        Some(environment) => Some(app.cron_monitors.timeline(environment).await?),
        None => None,
    };
    let keys = app.projects.keys(&open.project).await?;
    let active = keys.iter().find(|key| key.revoked_at.is_none());
    let without_sdk = active.map(|key| {
        let links = &app.links;
        let address = links.check_in(open.project.id, &monitor.slug, &key.public_key);
        let environment = environment.map_or(ENVIRONMENT, |it| &it.name);
        WithoutSdk::new(&address, &monitor, environment)
    });
    let is_locked = matches!(refused, Some(Refused::SetByCode));
    let now_set = Typed::from(&monitor);
    let fields = match refused {
        Some(Refused::Typed(typed, problems)) => Fields::new(typed.or(now_set), problems),
        _ => Fields::new(now_set, Vec::new()),
    };
    let middle = Monitor {
        visit,
        member,
        project: &open.project,
        monitor: &monitor,
        environments: &environments,
        open: environment.zip(runs.as_ref()),
        durations,
        timeline,
        is_older,
        without_sdk,
        fields,
        is_locked,
        now,
    };
    let section = Some(Section::ProjectCronMonitors(open));
    frames::signed_in(visit, member, section, &monitor.name, &middle)
}
