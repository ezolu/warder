//! The Dashboard: what is new, what came back and how much there was, in every Project. It is the same for every
//! Member. Each figure opens the list of the Issues that it counts.

use std::cmp::Reverse;

use askama::Template;
use axum::{
    extract::{Query, State},
    response::Response,
};
use jiff::Timestamp;
use serde::Deserialize;

use super::{
    App,
    bars::{bars, most},
    date,
    failure::Failure,
    frames::{self, Section},
    issues::list::of_figure,
    number,
    projects::{self, FirstProject},
    self_health::{self, Warning},
    visit::Visit,
};
use crate::{
    events::{Counted, Had, Issue, Period, State as IssueState, Summary},
    links::Link,
    people::Member,
    projects::Project,
};

/// A time that can be chosen.
struct Range {
    /// Its name in the address.
    name: &'static str,
    /// In words that follow "the last".
    shown: &'static str,
    hours: i64,
    /// How many bars its charts have, and what each is.
    bars: usize,
    bar: &'static str,
}

/// The first is the one that the page opens with.
const RANGES: [Range; 3] = [
    Range {
        name: "24h",
        shown: "24 hours",
        hours: 24,
        bars: 24,
        bar: "hour",
    },
    Range {
        name: "7d",
        shown: "7 days",
        hours: 7 * 24,
        bars: 28,
        bar: "quarter of a day",
    },
    Range {
        name: "30d",
        shown: "30 days",
        hours: 30 * 24,
        bars: 30,
        bar: "day",
    },
];

#[derive(Deserialize)]
#[serde(default)]
pub struct Asked {
    range: String,
}

impl Default for Asked {
    fn default() -> Self {
        Self {
            range: RANGES[0].name.to_owned(),
        }
    }
}

#[derive(Template)]
#[template(path = "dashboard.html")]
struct Dashboard<'a> {
    visit: &'a Visit,
    member: &'a Member,
    range: &'a Range,
    period: Period,
    all: Figures<'a>,
    /// Those that need attention first come first.
    projects: Vec<Figures<'a>>,
    regressions: Vec<(Issue, Timestamp)>,
    newest: Vec<(Issue, Timestamp)>,
    /// For an Operator, when self-health needs attention.
    warning: Option<Warning>,
}

#[derive(Template)]
#[template(path = "dashboard_empty.html")]
struct Empty<'a> {
    organisation: &'a str,
    first_project: FirstProject<'a>,
    warning: Option<Warning>,
}

/// What is counted of one Project, or of all if it has none.
struct Figures<'a> {
    project: Option<&'a Project>,
    counted: Counted,
}

impl Figures<'_> {
    fn events(&self) -> i64 {
        self.counted.events.iter().sum()
    }

    /// Each with its name in the HTML, how many, what it counts, and what makes it count an Issue.
    fn each(&self) -> [(&'static str, i64, &'static str, Had); 3] {
        let Counted { new, regressed, .. } = self.counted;
        [
            ("new", new, "New Issues", Had::Start),
            ("regressed", regressed, "Regressed Issues", Had::Regression),
            ("events", self.events(), "Events", Had::Event),
        ]
    }

    /// The chart of its Events in words.
    fn described(&self, range: &Range) -> String {
        let Range { shown, bar, .. } = range;
        let (all, most) = (number(self.events()), number(most(&self.counted.events)));
        format!("Events in each {bar} of the last {shown}: {all} in all, at most {most} in one")
    }
}

/// What the template uses.
impl Dashboard<'_> {
    fn to(&self, address: &str) -> Link {
        let links = &self.visit.links;
        links.in_organisation(&self.member.organisation, address)
    }

    /// The Issues that the figure for `had` counts.
    fn list(&self, project: Option<&Project>, had: Had) -> Link {
        self.to(&of_figure(project, had, self.period))
    }

    /// The choices of a time, each with its link and whether it is this one.
    fn ranges(&self) -> impl Iterator<Item = (&'static str, Link, bool)> {
        RANGES.iter().map(|range| {
            let address = match range.name == RANGES[0].name {
                true => "/".to_owned(),
                false => format!("/?range={}", range.name),
            };
            (
                range.shown,
                self.to(&address),
                range.name == self.range.name,
            )
        })
    }

    fn issue(&self, issue: &Issue) -> Link {
        self.to(&format!(
            "/projects/{}/issues/{}",
            issue.project_id, issue.id
        ))
    }

    fn project_name(&self, issue: &Issue) -> &str {
        let mut projects = self.projects.iter().filter_map(|it| it.project);
        let project = projects.find(|project| project.id == issue.project_id);
        project.map_or("", |project| &project.name)
    }

    /// What has become of `issue`, if it is not open.
    fn state(issue: &Issue) -> Option<&'static str> {
        let state = issue.status.state();
        (state != IssueState::Open).then(|| state.shown())
    }
}

pub async fn page(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    Query(asked): Query<Asked>,
) -> Result<Response, Failure> {
    let range = RANGES.iter().find(|range| range.name == asked.range);
    let range = range.ok_or(Failure::NotFound)?;
    let projects = app.projects.all(&member.organisation).await?;
    let section = Some(Section::Dashboard);
    let warning = self_health::warning(&app, &member).await?;
    if projects.is_empty() {
        let middle = Empty {
            organisation: &member.organisation.name,
            first_project: projects::first(&visit, &member),
            warning,
        };
        return frames::signed_in(&visit, &member, section, "Dashboard", &middle);
    }
    let period = Period::last_hours(range.hours, app.clock.now()).ok_or(Failure::NotFound)?;
    let Summary {
        projects: counted,
        regressions,
        newest,
    } = app.issues.summary(&projects, period, range.bars).await?;
    let figures = projects.iter().zip(counted);
    let mut figures: Vec<_> = figures
        .map(|(project, counted)| Figures {
            project: Some(project),
            counted,
        })
        .collect();
    // Those with the same figures stay in the order of the Projects.
    figures.sort_by_key(|it| Reverse((it.counted.regressed, it.counted.new, it.events())));
    let middle = Dashboard {
        visit: &visit,
        member: &member,
        range,
        period,
        all: together(&figures, range.bars),
        projects: figures,
        regressions,
        newest,
        warning,
    };
    frames::signed_in(&visit, &member, section, "Dashboard", &middle)
}

/// An Issue belongs to one Project, so it is in only one of `figures`.
fn together(figures: &[Figures<'_>], bars: usize) -> Figures<'static> {
    let mut all = Counted {
        new: 0,
        regressed: 0,
        events: vec![0; bars],
        has_any: false,
    };
    for Figures { counted, .. } in figures {
        all.new += counted.new;
        all.regressed += counted.regressed;
        all.has_any |= counted.has_any;
        for (all, events) in all.events.iter_mut().zip(&counted.events) {
            *all += events;
        }
    }
    Figures {
        project: None,
        counted: all,
    }
}
