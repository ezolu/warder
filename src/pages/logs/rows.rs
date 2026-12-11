//! The Logs in a list, one on each line.

use askama::{Template, filters::HtmlSafe};
use jiff::{SignedDuration, Timestamp};

use super::asked::Asked;
use crate::{
    links::{Link, Links},
    logs::{Listed, Period, Position},
    people::Organisation,
    projects::Project,
};

#[derive(Template)]
#[template(path = "logs/rows.html")]
pub struct Rows<'a> {
    pub links: &'a Links,
    pub organisation: &'a Organisation,
    /// `None` if the list has those of all Projects.
    pub project: Option<&'a Project>,
    /// Those that the list can have Logs of.
    pub projects: &'a [Project],
    pub asked: &'a Asked,
    pub logs: &'a [Listed],
    /// Whether the Logs can be of different days.
    pub has_days: bool,
    /// In the Stream view, each says where it belongs.
    pub is_stream: bool,
}

impl HtmlSafe for Rows<'_> {}

/// Whether the Logs of `period` can be of different days.
pub fn has_days(period: &Period) -> bool {
    period.until.duration_since(period.since) > SignedDuration::from_hours(25)
}

/// A time as a list of Logs shows it.
pub fn time_in_list(time: Timestamp, has_days: bool) -> String {
    let format = if has_days {
        "%-d %b %H:%M:%S%.3f"
    } else {
        "%H:%M:%S%.3f"
    };
    time.strftime(format).to_string()
}

/// What the template uses.
impl Rows<'_> {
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
        let address = asked.address(&format!("/projects/{project_id}/logs/{day}/{id}"));
        self.links.in_organisation(self.organisation, &address)
    }

    fn project_name(&self, log: &Listed) -> &str {
        let mut projects = self.projects.iter();
        let project = projects.find(|project| project.id == log.position.project_id);
        project.map_or("", |project| &project.name)
    }

    fn time(&self, log: &Listed) -> String {
        time_in_list(log.happened_at, self.has_days)
    }

    /// The position as a text that is greater for a later Log.
    fn sortable(&self, log: &Listed) -> String {
        let Position {
            day,
            id,
            project_id,
        } = log.position;
        format!("{day}.{id:019}.{project_id:019}")
    }
}
