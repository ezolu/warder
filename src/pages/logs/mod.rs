//! The Logs of one Project or of all, the search for them, and one Log.

mod asked;
mod counts;
pub mod live;
mod patterns;
mod rows;
pub mod saved;
pub mod trace;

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
    asked::{Asked, NoPeriod, RANGES, View},
    counts::Beside,
    live::Streamed,
    patterns::{Counted, Counts},
    rows::{Rows, has_days},
    saved::Refused,
    trace::OfTrace,
};
use super::{
    App, allow_script, assets, date,
    failure::Failure,
    field::{Field, focus_on_problem},
    frames::{self, Section},
    projects::{LogId, OpenProject},
    visit::Visit,
};
use crate::{
    links::Link,
    logs::{self, Found, Kept, Listed, Log, Rest, SavedSearch, Search, Severity, Terms},
    people::{LONGEST_NAME, Member, hex},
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
    /// The saved searches for these Logs.
    saved: &'a [SavedSearch],
    /// This search, as it would be saved. `None` if it has a mistake.
    kept: Option<Kept>,
    /// Whether the Member may save and delete searches here: not those of an Archived Project.
    saves_searches: bool,
    can_save: bool,
    /// For the name of one to save.
    name: [Field<'a>; 1],
    name_is_refused: bool,
    view: View,
    /// All are `None` if what was typed has a mistake. Otherwise there is the one for the view.
    result: Option<&'a Shown>,
    patterns: Option<&'a Counted<'a>>,
    stream: Option<&'a Streamed<'a>>,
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
    /// `None` if it has none.
    trace: Option<OfTrace>,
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

    fn rows<'a>(&'a self, result: &'a Shown) -> Rows<'a> {
        Rows {
            links: &self.visit.links,
            organisation: &self.member.organisation,
            project: self.project,
            projects: self.projects,
            asked: self.asked,
            logs: &result.logs,
            has_days: result.has_days,
            is_stream: false,
        }
    }

    fn shows(&self, view: View) -> bool {
        self.view == view
    }

    fn is_search(&self) -> bool {
        !self.asked.q.trim().is_empty()
    }

    /// Whether `saved` is the search that the page shows.
    fn is_open(&self, saved: &SavedSearch) -> bool {
        self.kept.as_ref() == Some(&saved.kept)
    }

    fn open(&self, saved: &SavedSearch) -> Link {
        self.to(&Asked::from(&saved.kept).address(self.page))
    }

    /// Where the form to save this search is sent.
    fn save(&self) -> Link {
        self.to(&format!("{}/saved", self.page))
    }

    fn delete(&self, saved: &SavedSearch) -> Link {
        self.to(&format!("{}/saved/{}/delete", self.page, saved.id))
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

/// The whole second from which on everything was searched.
fn to_the_second(time: &Timestamp) -> String {
    let after = *time + SignedDuration::from_nanos(999_999_999);
    after.strftime("%-d %b %Y, %H:%M:%S UTC").to_string()
}

impl Severity {
    /// Which colours its badge has, as InkFrame calls them. `None` if it is neutral.
    fn status(self) -> Option<&'static str> {
        match self.name() {
            "info" => Some("information"),
            "warn" => Some("warning"),
            "error" | "fatal" => Some("error"),
            _ => None,
        }
    }
}

/// A time to the microsecond, which is as much as is stored.
fn exact(time: &Timestamp) -> String {
    time.strftime("%-d %b %Y, %H:%M:%S%.6f UTC").to_string()
}

/// The value of an Attribute where it stands alone beside its key, on a Log's page. A text is shown without quotes.
fn bare(value: &Value) -> String {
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
    draw_list(&app, &visit, &member, Some(&open), &asked, None).await
}

pub async fn all(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    Query(asked): Query<Asked>,
) -> Result<Response, Failure> {
    draw_list(&app, &visit, &member, None, &asked, None).await
}

/// Puts what was typed into the address.
pub async fn search(
    State(app): State<App>,
    member: Member,
    open: OpenProject,
    Form(asked): Form<Asked>,
) -> Response {
    let address = asked.address(&open.project.address("logs"));
    app.redirect_in(&member.organisation, &address)
}

pub async fn search_all(
    State(app): State<App>,
    member: Member,
    Form(asked): Form<Asked>,
) -> Response {
    let address = asked.address("/logs");
    app.redirect_in(&member.organisation, &address)
}

/// The address of the Logs of one Project or of all, without what is asked.
fn page_of(open: Option<&OpenProject>) -> String {
    open.map_or_else(|| "/logs".to_owned(), |open| open.project.address("logs"))
}

async fn draw_list(
    app: &App,
    visit: &Visit,
    member: &Member,
    open: Option<&OpenProject>,
    asked: &Asked,
    refused: Option<Refused<'_>>,
) -> Result<Response, Failure> {
    let project = open.map(|open| &open.project);
    let projects = match project {
        Some(project) => vec![project.clone()],
        None => app.projects.all(&member.organisation).await?,
    };
    let saved = app.logs.saved(&member.organisation, project).await?;
    let page = page_of(open);
    let (title, section) = match open {
        Some(open) => (
            format!("{} Logs", open.project.name),
            Section::ProjectLogs(open),
        ),
        None => ("All Logs".to_owned(), Section::Logs),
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
    let view = asked.view()?;
    let newest_first = asked.is_newest_first()?;
    let to = |asked: &Asked| {
        let address = asked.address(&page);
        visit.links.in_organisation(&member.organisation, &address)
    };
    let is_complete = search.is_some() && period.is_some();
    let is_archived = project.is_some_and(|project| project.archived.is_some());
    let saves_searches = member.saves_searches() && !is_archived;
    let (mut result, mut patterns, mut stream) = (None, None, None);
    match (search, period) {
        (Some(search), Some(period)) if view == View::Patterns => {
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
                visit,
                orders: [order("Most Logs", false), order("Newest", true)],
                period: asked.in_words(&period),
                counts,
            });
        }
        (Some(search), Some(period)) if view == View::Stream => {
            let is_search = search.condition.is_some();
            let (logs, rest) = app.logs.newest(&projects, search, period).await?;
            let rows = Rows {
                links: &visit.links,
                organisation: &member.organisation,
                project,
                projects: &projects,
                asked,
                logs: &logs,
                has_days: has_days(&period),
                is_stream: true,
            };
            let live = asked.first().address(&live::address(&page));
            let live = visit.links.in_organisation(&member.organisation, &live);
            stream = Some(Streamed {
                visit,
                live: asked.goes_on(now).then_some(live),
                reload: to(&asked.first()),
                list: to(&asked.list()),
                script: visit.links.of_installation(assets::address("live.js")),
                is_search,
                is_empty: logs.is_empty(),
                period: asked.in_words(&period),
                searched_to: match rest {
                    Rest::NotSearched(position) => Some(position.happened_at()?),
                    _ => None,
                },
                rows: rows.render()?,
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
                has_days: has_days(&period),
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
        saved: &saved,
        kept: asked.kept(),
        saves_searches,
        can_save: is_complete && saves_searches,
        name: focus_on_problem([Field::new("Save this search as", "name", "text", "off")
            .value(refused.as_ref().map_or("", |refused| refused.name))
            .longest(LONGEST_NAME)
            .help("Everyone can open it. It keeps the time and the view, too.")
            .problem(refused.as_ref().map(|refused| refused.problem))]),
        name_is_refused: refused.is_some(),
        view,
        result: result.as_ref(),
        patterns: patterns.as_ref(),
        stream: stream.as_ref(),
    };
    let mut drawn = frames::signed_in(visit, member, Some(section), &title, &middle)?;
    if stream.as_ref().is_some_and(|stream| stream.live.is_some()) {
        allow_script(&mut drawn);
    }
    Ok(if is_complete {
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
        value: bare(value),
        add: add(terms.attribute(key)),
    });
    let trace = match log.trace_id {
        Some(trace) => {
            let projects = open.and_others();
            let found = app.issues.in_trace(&projects, trace).await?;
            let moment = log.happened_at;
            Some(OfTrace::new(
                &visit.links,
                &member,
                &projects,
                (trace, moment),
                found,
            ))
        }
        None => None,
    };
    let address = open.project.address(&format!("logs/{day}/{id}"));
    let json = serde_json::to_string_pretty(&copied);
    let middle = OneLog {
        log: &log,
        list: (link(&asked.address(&list)), &list_name),
        message: add(terms.message()),
        facts: facts.collect(),
        attributes: attributes.collect(),
        trace,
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
