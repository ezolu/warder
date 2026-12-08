//! The Logs of one Project or of all, the search for them, and one Log.

mod asked;
mod counts;
mod patterns;

use std::collections::BTreeMap;

use askama::Template;
use axum::{
    Form,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use jiff::{SignedDuration, Timestamp};
use serde::Serialize;
use serde_json::Value;

use self::{
    asked::{Asked, NoPeriod, RANGES},
    counts::Beside,
    patterns::{Counted, Counts},
};
use super::{
    App, date,
    failure::Failure,
    field::{Field, focus_on_problem},
    frames::{self, Section},
    projects::{LogId, OpenProject},
    redirect,
    visit::Visit,
};
use crate::{
    links::Link,
    logs::{self, Found, Listed, Log, Position, Rest, Search, Severity, Terms},
    people::{Member, hex},
    projects::Project,
};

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
    asked: &'a Asked,
    /// The address of this page without what is asked.
    page: &'a str,
    search: [Field<'a>; 1],
    dates: [Field<'a>; 2],
    is_patterns: bool,
    /// Both are `None` if what was typed has a mistake. Otherwise there is the one for the view.
    result: Option<&'a Shown>,
    patterns: Option<&'a Counted>,
}

/// What a search came to.
struct Shown {
    logs: Vec<Listed>,
    /// The time that was searched, in words.
    period: String,
    /// Whether the Logs can be of different days.
    has_days: bool,
    is_first_page: bool,
    older: Option<Asked>,
    /// If there was no time to search everything: how far back it went.
    searched_to: Option<Timestamp>,
    /// `None` if there is nothing to count.
    counts: Option<Beside>,
}

#[derive(Template)]
#[template(path = "logs/log.html")]
struct OneLog<'a> {
    log: &'a Log,
    /// The list to go back to, and its name.
    list: (Link, &'a str),
    /// The search with the message added.
    message: Option<Link>,
    facts: Vec<Fact<'a>>,
    attributes: Vec<Fact<'a>>,
    /// Of this page, for someone else to open.
    address: String,
    json: String,
}

/// A value of a Log.
struct Fact<'a> {
    name: &'a str,
    value: String,
    /// The search with this value added, or `None` if it is too long.
    add: Option<Link>,
}

/// What templates use.
impl List<'_> {
    fn to(&self, address: &str) -> Link {
        let links = &self.visit.links;
        links.in_organisation(&self.member.organisation, address)
    }

    fn link(&self, log: &Listed) -> Link {
        let Position {
            day,
            id,
            project_id,
        } = log.position;
        let asked = Asked {
            all: self.project.is_none(),
            ..self.asked.first()
        };
        self.to(&asked.address(&format!("/projects/{project_id}/logs/{day}/{id}")))
    }

    fn project_name(&self, log: &Listed) -> &str {
        let mut projects = self.projects.iter();
        let project = projects.find(|project| project.id == log.position.project_id);
        project.map_or("", |project| &project.name)
    }

    fn is_search(&self) -> bool {
        !self.asked.q.trim().is_empty()
    }

    fn dates_are_open(&self) -> bool {
        self.asked.has_dates()
    }

    /// The ranges, each with its link and whether it is this one.
    fn ranges(&self) -> Vec<(&'static str, Link, bool)> {
        let range = |(name, shown, _): &(&str, &'static str, _)| {
            let link = self.to(&self.asked.in_range(name).address(self.page));
            (*shown, link, *name == self.asked.range())
        };
        RANGES.iter().map(range).collect()
    }
}

impl Shown {
    fn time(&self, log: &Listed) -> String {
        let format = if self.has_days {
            "%-d %b %H:%M:%S%.3f"
        } else {
            "%H:%M:%S%.3f"
        };
        log.happened_at.strftime(format).to_string()
    }
}

/// The whole second from which on everything was searched.
fn to_the_second(time: &Timestamp) -> String {
    let after = *time + SignedDuration::from_nanos(999_999_999);
    after.strftime("%-d %b %Y, %H:%M:%S UTC").to_string()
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

pub async fn list(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
    Query(asked): Query<Asked>,
) -> Result<Response, Failure> {
    draw_list(&app, &visit, &member, Some(&open), &asked).await
}

pub async fn all(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    Query(asked): Query<Asked>,
) -> Result<Response, Failure> {
    draw_list(&app, &visit, &member, None, &asked).await
}

/// Puts what was typed into the address.
pub async fn search(
    State(app): State<App>,
    member: Member,
    open: OpenProject,
    Form(asked): Form<Asked>,
) -> Response {
    let address = asked.address(&open.project.address("logs"));
    redirect(&app.links.in_organisation(&member.organisation, &address))
}

pub async fn search_all(
    State(app): State<App>,
    member: Member,
    Form(asked): Form<Asked>,
) -> Response {
    let address = asked.address("/logs");
    redirect(&app.links.in_organisation(&member.organisation, &address))
}

async fn draw_list(
    app: &App,
    visit: &Visit,
    member: &Member,
    open: Option<&OpenProject>,
    asked: &Asked,
) -> Result<Response, Failure> {
    let project = open.map(|open| &open.project);
    let projects = match project {
        Some(project) => vec![project.clone()],
        None => app.projects.all(&member.organisation).await?,
    };
    let (title, section, page) = match open {
        Some(open) => (
            format!("{} Logs", open.project.name),
            Section::ProjectLogs(open),
            open.project.address("logs"),
        ),
        None => ("All Logs".to_owned(), Section::Logs, "/logs".to_owned()),
    };
    let (mut of_search, mut of_from, mut of_until) = (None, None, None);
    let search = Search::parse(&asked.q);
    let search = search.map_err(|mistake| of_search = Some(mistake.0)).ok();
    let now = app.logs.now();
    let period = match asked.period(now) {
        Ok(period) => Some(period),
        Err(NoPeriod::Dates { from, until }) => {
            (of_from, of_until) = (from, until);
            None
        }
        Err(NoPeriod::Address) => return Err(Failure::NotFound),
    };
    let before = asked.before()?;
    let is_patterns = asked.is_patterns()?;
    let newest_first = asked.is_newest_first()?;
    let to = |asked: &Asked| {
        let address = asked.address(&page);
        visit.links.in_organisation(&member.organisation, &address)
    };
    let (mut result, mut patterns) = (None, None);
    match (search, period) {
        (Some(search), Some(period)) if is_patterns => {
            let counts = match app.logs.turn_to_count().await? {
                None => None,
                Some(turn) => {
                    // Time went by while others counted.
                    let now = app.logs.now();
                    let period = asked.period(now).unwrap_or(period);
                    let logs = &app.logs;
                    let counting = logs.count_patterns(turn, &projects, search, period, now);
                    let list = |term: Option<String>| {
                        let q = logs::add(&asked.q, &term?)?;
                        Some(to(&Asked { q, ..asked.list() }))
                    };
                    Some(Counts::new(counting.await?, newest_first, list))
                }
            };
            let order = |shown, is_newest| {
                let link = to(&asked.patterns(is_newest));
                (shown, link, is_newest == newest_first)
            };
            patterns = Some(Counted {
                orders: [order("Most Logs", false), order("Newest", true)],
                period: asked.in_words(&period),
                counts,
            });
        }
        (Some(search), Some(period)) => {
            let found = app
                .logs
                .search(&projects, search, period, before, now)
                .await?;
            let add = |term: Option<String>| {
                let q = logs::add(&asked.q, &term?)?;
                let is_added = q == asked.q.trim();
                Some((to(&Asked { q, ..asked.first() }), is_added))
            };
            let Found {
                logs,
                rest,
                counts,
                attributes,
            } = found;
            let (older, searched_to) = match rest {
                Rest::Nothing => (None, None),
                Rest::More(last) => (Some(last), None),
                Rest::NotSearched(last) => (Some(last), Some(last.happened_at()?)),
            };
            result = Some(Shown {
                logs,
                period: asked.in_words(&period),
                has_days: period.until.duration_since(period.since)
                    > SignedDuration::from_hours(25),
                is_first_page: before.is_none(),
                older: older.map(|position| asked.older(position, now)),
                searched_to,
                counts: Beside::new(&counts, &attributes, add),
            });
        }
        _ => {}
    }
    let [from, until] = [&asked.from, &asked.until].map(|typed| asked::shown(typed));
    let middle = List {
        visit,
        member,
        title: &title,
        project,
        projects: &projects,
        asked,
        page: &page,
        search: focus_on_problem([Field::new("Search", "q", "search", "off")
            .value(&asked.q)
            .optional("timeout severity>=warn")
            .problem(of_search.as_deref())]),
        dates: focus_on_problem([
            Field::new("From, in UTC", "from", "datetime-local", "off")
                .value(&from)
                .problem(of_from),
            Field::new("Until, in UTC", "until", "datetime-local", "off")
                .value(&until)
                .optional("Now")
                .help("Up to 31 days after the start. Leave it empty for now.")
                .problem(of_until),
        ]),
        is_patterns,
        result: result.as_ref(),
        patterns: patterns.as_ref(),
    };
    let drawn = frames::signed_in(visit, member, Some(section), &title, &middle)?;
    Ok(if result.is_some() || patterns.is_some() {
        drawn
    } else {
        (StatusCode::UNPROCESSABLE_ENTITY, drawn).into_response()
    })
}

pub async fn log(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
    LogId { day, id }: LogId,
    Query(asked): Query<Asked>,
) -> Result<Response, Failure> {
    let found = app.logs.find(&open.project, day, id).await?;
    let log = found.ok_or(Failure::NotFound)?;
    let link = |address: &str| visit.links.in_organisation(&member.organisation, address);
    let (list, list_name) = match asked.all {
        true => ("/logs".to_owned(), "All Logs".to_owned()),
        false => (
            open.project.address("logs"),
            format!("{} Logs", open.project.name),
        ),
    };
    let asked = asked.first();
    let near = asked.around(log.happened_at, app.logs.now());
    let add = |term: Option<String>| {
        let q = logs::add(&asked.q, &term?)?;
        Some(link(&Asked { q, ..near.clone() }.address(&list)))
    };
    let copied = Copied::new(&log);
    let terms = Terms(&log);
    let facts = [
        (
            "Severity",
            Some(copied.severity.to_owned()),
            terms.severity(),
        ),
        ("Environment", log.environment.clone(), terms.environment()),
        ("Release", log.release.clone(), terms.release()),
        ("Template", log.template.clone(), terms.pattern()),
        ("Trace id", copied.trace_id.clone(), terms.trace()),
        ("Span id", copied.span_id.clone(), terms.span()),
    ];
    let facts = facts.into_iter().filter_map(|(name, value, term)| {
        Some(Fact {
            name,
            value: value?,
            add: add(term),
        })
    });
    let attributes = log.attributes.iter().map(|(key, value)| Fact {
        name: key,
        value: shown(value),
        add: add(terms.attribute(key)),
    });
    let address = open.project.address(&format!("logs/{day}/{id}"));
    let json = serde_json::to_string_pretty(&copied);
    let middle = OneLog {
        log: &log,
        list: (link(&asked.address(&list)), &list_name),
        message: add(terms.message()),
        facts: facts.collect(),
        attributes: attributes.collect(),
        address: visit.links.with_origin(&link(&address)),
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
