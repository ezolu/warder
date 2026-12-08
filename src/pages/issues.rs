//! The Issues of a Project, and one Issue with its latest Event.

use askama::Template;
use axum::{extract::State, response::Response};
use serde_json::Value;

use super::{
    App, date,
    failure::Failure,
    frames::{self, Section},
    projects::{IssueId, OpenProject},
    visit::Visit,
};
use crate::{
    events::{Event, Issue, LISTED},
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
    event: Option<&'a Event>,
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

impl Event {
    /// The payload with a line for each value.
    fn readable_payload(&self) -> Option<String> {
        let payload: Value = serde_json::from_slice(self.payload.as_ref()?).ok()?;
        serde_json::to_string_pretty(&payload).ok()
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
) -> Result<Response, Failure> {
    let found = app.issues.find(&open.project, id).await?;
    let (issue, event) = found.ok_or(Failure::NotFound)?;
    let middle = OneIssue {
        visit: &visit,
        member: &member,
        project: &open.project,
        issue: &issue,
        event: event.as_ref(),
    };
    let section = Some(Section::ProjectIssues(&open));
    frames::signed_in(&visit, &member, section, &issue.title, &middle)
}
