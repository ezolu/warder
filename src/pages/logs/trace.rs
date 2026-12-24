//! What belongs to the same trace: the Logs beside an Event, around the moment when it happened, and where the page
//! of a Log leads.

use askama::Template;
use jiff::Timestamp;

use super::{
    asked::Asked,
    rows::{Rows, time_in_list},
};
use crate::{
    events::InTrace,
    links::{Link, Links},
    logs::{Around, Listed},
    pages::{App, access::Staying, failure::Failure, projects::OpenProject, visit::Visit},
    people::Member,
    projects::Project,
    storage::Day,
};

/// What the page of a Log shows of its trace.
pub struct OfTrace {
    /// All of its Logs.
    pub logs: Link,
    pub issues: Vec<LinkedIssue>,
    pub has_more: bool,
}

/// An Issue with an Event in the trace.
pub struct LinkedIssue {
    pub title: String,
    pub project: String,
    pub state: &'static str,
    /// The latest of those Events.
    pub event: Link,
}

impl OfTrace {
    /// For a Log that was written at the second of `trace`, in the trace with the first as its id. `projects` are all
    /// of the Organisation.
    pub fn new(
        links: &Links,
        member: &Member,
        projects: &[Project],
        (trace, moment): ([u8; 16], Timestamp),
        found: InTrace,
    ) -> Self {
        let issues = found.issues.into_iter().filter_map(|(issue, event)| {
            let mut projects = projects.iter();
            let project = projects.find(|project| project.id == issue.project_id)?;
            let address = project.address(&format!("issues/{}/events/{event}", issue.id));
            Some(LinkedIssue {
                title: issue.title,
                project: project.name.clone(),
                state: issue.status.state().shown(),
                event: links.in_organisation(&member.organisation, &address),
            })
        });
        Self {
            logs: all_of_trace(links, member, &Asked::of_trace(&trace, moment)),
            issues: issues.collect(),
            has_more: found.has_more,
        }
    }
}

/// What is needed to read and draw the Logs beside an Event, once the rest of the page is on its way.
pub struct Beside {
    app: App,
    staying: Staying,
    member: Member,
    /// Those of the Organisation. A trace can pass through all of them.
    projects: Vec<Project>,
    /// That of the Event.
    project_id: i64,
    trace: [u8; 16],
    moment: Timestamp,
}

#[derive(Template)]
#[template(path = "logs/trace.html")]
struct Drawn<'a> {
    links: &'a Links,
    member: &'a Member,
    projects: &'a [Project],
    moment: Timestamp,
    /// The search for all Logs of the trace.
    asked: &'a Asked,
    /// `None` if nothing could be read.
    around: Option<&'a Around>,
}

/// What the template uses.
impl Drawn<'_> {
    fn all(&self) -> Link {
        all_of_trace(self.links, self.member, self.asked)
    }

    fn rows<'a>(&'a self, logs: &'a [Listed]) -> Rows<'a> {
        Rows {
            links: self.links,
            organisation: &self.member.organisation,
            project: None,
            projects: self.projects,
            asked: self.asked,
            logs,
            has_days: self.has_days(),
            is_stream: false,
        }
    }

    fn time(&self) -> String {
        time_in_list(self.moment, self.has_days())
    }

    /// Whether some are of another day than the Event.
    fn has_days(&self) -> bool {
        let day = Day::of(self.moment);
        let logs = self
            .around
            .iter()
            .flat_map(|it| it.after.iter().chain(&it.before));
        logs.into_iter().any(|log| log.position.day != day)
    }
}

/// The list of all Logs of a trace, in every Project.
fn all_of_trace(links: &Links, member: &Member, asked: &Asked) -> Link {
    links.in_organisation(&member.organisation, &asked.address("/logs"))
}

impl Beside {
    /// For an Event of the Project `open`, which happened at `moment` in the trace with the id `trace`.
    pub fn new(
        app: &App,
        visit: &Visit,
        member: &Member,
        open: &OpenProject,
        trace: [u8; 16],
        moment: Timestamp,
    ) -> Result<Self, Failure> {
        Ok(Self {
            app: app.clone(),
            staying: Staying::new(app, visit, member).ok_or(Failure::Forbidden)?,
            member: member.clone(),
            projects: open.and_others(),
            project_id: open.project.id,
            trace,
            moment,
        })
    }

    /// Reads them, and returns them as HTML. Whatever goes wrong, it says so there, as the rest of the page was sent
    /// already.
    pub async fn draw(mut self) -> String {
        let mut ids: Vec<_> = self.projects.iter().map(|project| project.id).collect();
        ids.sort_by_key(|id| *id != self.project_id);
        let reading = self.app.logs.around(ids, self.trace, self.moment);
        let around = tokio::select! {
            biased;
            () = self.staying.ended() => None,
            around = reading => Some(around),
        };
        // They may have lost access while it was read.
        let around = match around {
            Some(around) if self.staying.is_allowed().await => around,
            _ => {
                return "\n<p class=\"ink-text\" data-size=\"small\" data-tone=\"muted\">Open this page again to see them.</p>".to_owned();
            }
        };
        let around = around.inspect_err(|error| tracing::error!(%error, "Logs cannot be read"));
        let drawn = Drawn {
            links: &self.app.links,
            member: &self.member,
            projects: &self.projects,
            moment: self.moment,
            asked: &Asked::of_trace(&self.trace, self.moment),
            around: around.as_ref().ok(),
        };
        drawn.render().unwrap_or_else(|error| {
            tracing::error!(%error, "Logs cannot be drawn");
            String::new()
        })
    }
}
