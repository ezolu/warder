//! The Logs of one Project or of all, and one Log.

use std::collections::BTreeMap;

use askama::Template;
use axum::{
    extract::{Query, State},
    response::Response,
};
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    App, date,
    failure::Failure,
    frames::{self, Section},
    projects::{LogId, OpenProject},
    visit::Visit,
};
use crate::{
    links::Link,
    logs::{LISTED, Listed, Log, Position, Severity},
    people::{Member, hex},
    projects::Project,
};

/// How far back a list goes.
const RANGE: SignedDuration = SignedDuration::from_hours(1);

/// How much of the message is in the title of a Log's page, in characters.
const LONGEST_TITLE: usize = 100;

#[derive(Template)]
#[template(path = "logs/list.html")]
struct List<'a> {
    visit: &'a Visit,
    member: &'a Member,
    title: &'a str,
    /// `None` if the list has those of all Projects.
    project: Option<&'a Project>,
    /// Those that the list can have Logs of.
    projects: &'a [Project],
    logs: &'a [Listed],
    is_first_page: bool,
    newest: Link,
    older: Option<Link>,
}

#[derive(Template)]
#[template(path = "logs/log.html")]
struct OneLog<'a> {
    visit: &'a Visit,
    member: &'a Member,
    project: &'a Project,
    log: &'a Log,
    copied: &'a Copied<'a>,
    /// Of this page, for someone else to open.
    address: String,
    json: String,
}

/// What templates use.
impl List<'_> {
    fn link(&self, log: &Listed) -> Link {
        let Position {
            day,
            id,
            project_id,
        } = log.position;
        let address = format!("/projects/{project_id}/logs/{day}/{id}");
        let links = &self.visit.links;
        links.in_organisation(&self.member.organisation, &address)
    }

    fn project_name(&self, log: &Listed) -> &str {
        let mut projects = self.projects.iter();
        let project = projects.find(|project| project.id == log.position.project_id);
        project.map_or("", |project| &project.name)
    }
}

impl Listed {
    fn time(&self) -> String {
        self.happened_at.strftime("%H:%M:%S%.3f").to_string()
    }
}

impl Severity {
    /// Which colours its badge has.
    fn variant(self) -> &'static str {
        match self.name() {
            "info" => "info",
            "warn" => "warning",
            "error" | "fatal" => "destructive",
            _ => "muted",
        }
    }
}

/// A time to the microsecond, which is as much as is stored.
fn exact(time: &Timestamp) -> String {
    time.strftime("%-d %b %Y, %H:%M:%S%.6f UTC").to_string()
}

/// The value of an Attribute. A text is shown without quotes.
fn shown(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// A Log as people copy it.
#[derive(Serialize)]
struct Copied<'a> {
    timestamp: String,
    severity: &'static str,
    message: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    template: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    environment: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    release: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trace_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    span_id: Option<String>,
    attributes: &'a BTreeMap<String, Value>,
}

impl<'a> Copied<'a> {
    fn new(log: &'a Log) -> Self {
        Self {
            timestamp: log.happened_at.to_string(),
            severity: log.severity.name(),
            message: &log.message,
            template: log.template.as_deref(),
            environment: log.environment.as_deref(),
            release: log.release.as_deref(),
            trace_id: log.trace_id.map(|id| hex(&id)),
            span_id: log.span_id.map(|id| hex(&id)),
            attributes: &log.attributes,
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Page {
    /// The last Log of the page before, as [`Position`] writes it.
    before: Option<String>,
}

pub async fn list(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
    Query(page): Query<Page>,
) -> Result<Response, Failure> {
    draw_list(&app, &visit, &member, Some(&open), page).await
}

pub async fn all(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    Query(page): Query<Page>,
) -> Result<Response, Failure> {
    draw_list(&app, &visit, &member, None, page).await
}

async fn draw_list(
    app: &App,
    visit: &Visit,
    member: &Member,
    open: Option<&OpenProject>,
    page: Page,
) -> Result<Response, Failure> {
    let before = page.before.map(|position| position.parse());
    let before: Option<Position> = before.transpose().map_err(|_| Failure::NotFound)?;
    let project = open.map(|open| &open.project);
    let projects = match project {
        Some(project) => vec![project.clone()],
        None => app.projects.all(&member.organisation).await?,
    };
    let mut logs = app.logs.latest(&projects, RANGE, before).await?;
    let (title, section, address) = match open {
        Some(open) => (
            format!("{} Logs", open.project.name),
            Section::ProjectLogs(open),
            open.project.address("logs"),
        ),
        None => ("All Logs".to_owned(), Section::Logs, "/logs".to_owned()),
    };
    let link = |address: &str| visit.links.in_organisation(&member.organisation, address);
    let has_more = logs.len() > LISTED;
    logs.truncate(LISTED);
    let last = logs.last().filter(|_| has_more);
    let older = last.map(|last| link(&format!("{address}?before={}", last.position)));
    let middle = List {
        visit,
        member,
        title: &title,
        project,
        projects: &projects,
        logs: &logs,
        is_first_page: before.is_none(),
        newest: link(&address),
        older,
    };
    frames::signed_in(visit, member, Some(section), &title, &middle)
}

pub async fn log(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
    LogId { day, id }: LogId,
) -> Result<Response, Failure> {
    let found = app.logs.find(&open.project, day, id).await?;
    let log = found.ok_or(Failure::NotFound)?;
    let address = open.project.address(&format!("logs/{day}/{id}"));
    let link = visit.links.in_organisation(&member.organisation, &address);
    let copied = Copied::new(&log);
    let json = serde_json::to_string_pretty(&copied);
    let middle = OneLog {
        visit: &visit,
        member: &member,
        project: &open.project,
        log: &log,
        copied: &copied,
        address: format!("{}{link}", visit.links.base().origin()),
        json: json.expect("it is made of text and JSON"),
    };
    let title: String = log.message.chars().take(LONGEST_TITLE).collect();
    let title = if title.trim().is_empty() {
        "Log"
    } else {
        &title
    };
    let section = Some(Section::ProjectLogs(&open));
    frames::signed_in(&visit, &member, section, title, &middle)
}
