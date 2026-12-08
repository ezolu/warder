//! The Issues of a Project, and one Issue with one of its Events.

mod carried;

use askama::Template;
use axum::{
    extract::{Query, State},
    http::header,
    response::{IntoResponse, Response},
};
use serde::Deserialize;

use self::carried::Carried;

use super::{
    App, date,
    failure::Failure,
    frames::{self, Section},
    number,
    projects::{IssueId, OpenEventId, OpenProject},
    visit::Visit,
};
use crate::{
    events::{EventId, Issue, LISTED, OpenEvent, Steps},
    links::Link,
    people::Member,
    projects::Project,
};

#[derive(Template)]
#[template(path = "issues/list.html")]
struct List<'a> {
    visit: &'a Visit,
    member: &'a Member,
    project: &'a Project,
    issues: &'a [Issue],
}

#[derive(Template)]
#[template(path = "issues/issue.html")]
struct OneIssue<'a> {
    visit: &'a Visit,
    member: &'a Member,
    project: &'a Project,
    issue: &'a Issue,
    open: Option<&'a OpenEvent>,
    /// `None` if the payload of the Event cannot be read.
    carried: Option<&'a Carried>,
    asked: &'a Asked,
    /// Whether the address is that of the Issue, which shows whatever Event is the latest.
    is_latest: bool,
}

/// Which frames of the stack traces to show: empty for all, or [`OWN`].
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Asked {
    frames: String,
}

/// Only those of the application's own code.
const OWN: &str = "own";

impl Asked {
    fn only_own(&self) -> Result<bool, Failure> {
        match self.frames.as_str() {
            "" => Ok(false),
            OWN => Ok(true),
            _ => Err(Failure::NotFound),
        }
    }
}

/// What the template uses.
impl OneIssue<'_> {
    fn count(&self, count: &usize) -> String {
        number(i64::try_from(*count).unwrap_or(i64::MAX))
    }

    /// The Event with the id `event`, with the same frames.
    fn event_link(&self, event: &str) -> Link {
        self.link(&format!("/events/{event}{}", query(&self.asked.frames)))
    }

    /// The same page with other frames.
    fn frames_link(&self, event: &str, frames: &str) -> Link {
        let event = match self.is_latest {
            true => String::new(),
            false => format!("/events/{event}"),
        };
        self.link(&format!("{event}{}#stack", query(frames)))
    }

    fn payload_link(&self, event: &str) -> Link {
        self.link(&format!("/events/{event}/payload"))
    }

    /// An address below that of the Issue.
    fn link(&self, below: &str) -> Link {
        let page = format!("issues/{}{below}", self.issue.id);
        let address = self.project.address(&page);
        let organisation = &self.member.organisation;
        self.visit.links.in_organisation(organisation, &address)
    }
}

/// The part of an address that asks for `frames`, which must be one that [`Asked::only_own`] knows.
fn query(frames: &str) -> String {
    match frames {
        "" => String::new(),
        _ => format!("?frames={frames}"),
    }
}

impl Steps {
    fn named(&self) -> [(&'static str, &Option<String>); 4] {
        [
            ("First", &self.first),
            ("Older", &self.older),
            ("Newer", &self.newer),
            ("Latest", &self.latest),
        ]
    }
}

/// What templates use.
impl Issue {
    fn events(&self) -> String {
        match self.event_count {
            1 => "1 Event".to_owned(),
            count => format!("{count} Events"),
        }
    }
}

pub async fn list(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
) -> Result<Response, Failure> {
    let issues = app.issues.latest(&open.project).await?;
    let middle = List {
        visit: &visit,
        member: &member,
        project: &open.project,
        issues: &issues,
    };
    let title = format!("{} Issues", open.project.name);
    let section = Some(Section::ProjectIssues(&open));
    frames::signed_in(&visit, &member, section, &title, &middle)
}

pub async fn issue(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
    IssueId(id): IssueId,
    Query(asked): Query<Asked>,
) -> Result<Response, Failure> {
    show(&app, &visit, &member, &open, (id, None), &asked).await
}

pub async fn event(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
    IssueId(id): IssueId,
    OpenEventId(event): OpenEventId,
    Query(asked): Query<Asked>,
) -> Result<Response, Failure> {
    show(&app, &visit, &member, &open, (id, Some(event)), &asked).await
}

/// The page of an Issue, with its Event `event` or else the latest.
async fn show(
    app: &App,
    visit: &Visit,
    member: &Member,
    open: &OpenProject,
    (id, event): (i64, Option<EventId>),
    asked: &Asked,
) -> Result<Response, Failure> {
    let only_own = asked.only_own()?;
    let found = app.issues.find(&open.project, id, event).await?;
    let (issue, found) = found.ok_or(Failure::NotFound)?;
    let carried = found.as_ref().and_then(|OpenEvent { event, .. }| {
        Carried::read(event.payload.as_ref()?, event.happened_at, only_own)
    });
    let middle = OneIssue {
        visit,
        member,
        project: &open.project,
        issue: &issue,
        open: found.as_ref(),
        carried: carried.as_ref(),
        asked,
        is_latest: event.is_none(),
    };
    let section = Some(Section::ProjectIssues(open));
    frames::signed_in(visit, member, section, &issue.title, &middle)
}

/// What the SDK sent, byte for byte. It can hold anything, and is only ever JSON to a browser.
pub async fn payload(
    State(app): State<App>,
    open: OpenProject,
    IssueId(id): IssueId,
    OpenEventId(event): OpenEventId,
) -> Result<Response, Failure> {
    let found = app.issues.find(&open.project, id, Some(event)).await?;
    let found = found.and_then(|(_, found)| found?.event.payload);
    let payload = found.ok_or(Failure::NotFound)?;
    Ok(([(header::CONTENT_TYPE, "application/json")], payload).into_response())
}
