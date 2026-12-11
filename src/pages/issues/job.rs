//! What the Issue of a Cron Monitor is about, with the way to its runs.

use askama::{Template, filters::HtmlSafe};
use jiff::Timestamp;

use crate::{
    cron_monitors::Judgement,
    events::{Issue, Watched},
    links::Link,
    pages::{cron_monitors::runs_in, date, visit::Visit},
    people::Member,
    projects::Project,
};

#[derive(Template)]
#[template(path = "issues/job.html")]
pub struct About {
    /// The tag of its heading, which depends on what is above it.
    heading: &'static str,
    /// With the page that has its runs. `None` if it is deleted.
    watched: Option<(Watched, Link)>,
    last_failure: Judgement,
    last_seen_at: Timestamp,
}

impl HtmlSafe for About {}

impl About {
    /// For `issue`, which is one of `project`. Returns `None` if it is about Events.
    pub fn new(
        heading: &'static str,
        visit: &Visit,
        member: &Member,
        project: &Project,
        issue: &Issue,
    ) -> Option<Self> {
        let job = issue.job.as_ref()?;
        let watched = job.watched.clone().map(|watched| {
            let runs = project.address(&runs_in(watched.monitor, &watched.environment, ""));
            let runs = visit.links.in_organisation(&member.organisation, &runs);
            (watched, runs)
        });
        Some(Self {
            heading,
            watched,
            last_failure: job.last_failure,
            last_seen_at: issue.last_seen_at,
        })
    }
}
