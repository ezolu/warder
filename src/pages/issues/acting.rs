//! What people do with an Issue, on its page and in the preview beside a list.

use askama::{Template, filters::HtmlSafe};
use axum::{
    Form,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;
use serde_json::Value;

use super::{
    Asked,
    labels::Labels,
    list::{self, Said},
    query, short, show, span,
};
use crate::{
    events::{
        self, Action, EventId, Issue, Job, MOST_MUTED_EVENTS, Mute, Outcome, RELEASES_OFFERED,
        Release, Status, Volume, hex_id,
    },
    links::Link,
    pages::{
        App, date,
        failure::Failure,
        field::Field,
        number,
        projects::{IssueId, OpenProject},
        visit::Visit,
    },
    people::{Member, Role, hex},
    projects::Project,
};

/// The field that says beside which list the Issue was shown: [`OF_PROJECT`], [`OF_ALL`], or none on its own page.
pub const LIST: &str = "list";
pub const OF_PROJECT: &str = "project";
pub const OF_ALL: &str = "all";

/// The field with the id of the Issue whose row is shown if this one leaves the list.
pub const BELOW: &str = "below";

/// The names of the actions in the forms.
pub(super) const OPEN: &str = "open";
pub(super) const RESOLVE: &str = "resolve";
pub(super) const RESOLVE_IN_NEXT: &str = "resolve_in_next";
const RESOLVE_IN: &str = "resolve_in";
pub(super) const MUTE: &str = "mute";
pub(super) const MUTE_UNTIL: &str = "mute_until";
pub(super) const MUTE_UNTIL_VOLUME: &str = "mute_until_volume";

/// What the form for a Mute offers as the time within which so many Events arrive, in seconds.
pub(super) const WINDOWS: [i64; 5] = [
    60,
    60 * 60,
    24 * 60 * 60,
    7 * 24 * 60 * 60,
    30 * 24 * 60 * 60,
];

/// What the forms for a Mute start with.
const USUAL: Volume = Volume {
    events: 100,
    seconds: 60 * 60,
};

/// Why nothing was done.
pub enum Refused {
    /// Something else has changed the Issue since the person saw it.
    Stale,
    /// This is no time to mute it until.
    Until(String),
    /// This is no number of Events to mute it until.
    Volume { events: String, seconds: i64 },
    /// This is no name for a Label, or the Issue cannot have it.
    Label {
        typed: String,
        problem: &'static str,
    },
}

impl Refused {
    fn status(&self) -> StatusCode {
        match self {
            Self::Stale => StatusCode::CONFLICT,
            Self::Until(_) | Self::Volume { .. } | Self::Label { .. } => {
                StatusCode::UNPROCESSABLE_ENTITY
            }
        }
    }
}

/// What is counted for a Mute until a volume.
#[derive(Clone, Copy)]
pub(super) enum Counts {
    Events,
    /// Those of the job that the Issue is about.
    Failures,
    /// It depends on the Issue.
    Either,
}

/// What the forms for a Mute show.
pub(super) struct MuteForms {
    until: String,
    until_problem: Option<&'static str>,
    counts: Counts,
    events: String,
    events_problem: Option<String>,
    pub(super) seconds: i64,
    /// Whether they are shown before someone asks for them.
    pub(super) are_open: bool,
}

impl MuteForms {
    pub(super) fn new(
        status: &Status,
        counts: Counts,
        refused: Option<&Refused>,
        now: Timestamp,
    ) -> Self {
        let until = match status {
            Status::Muted(Mute::Until(time)) => Some(*time),
            _ => now.checked_add(SignedDuration::from_hours(24)).ok(),
        };
        let volume = match status {
            Status::Muted(Mute::UntilVolume(volume)) => *volume,
            _ => USUAL,
        };
        let mut forms = Self {
            until: until.map_or_else(String::new, |it| it.strftime("%Y-%m-%dT%H:%M").to_string()),
            until_problem: None,
            counts,
            events: volume.events.to_string(),
            events_problem: None,
            seconds: volume.seconds,
            are_open: matches!(refused, Some(Refused::Until(_) | Refused::Volume { .. })),
        };
        match refused {
            Some(Refused::Until(typed)) => {
                forms.until.clone_from(typed);
                forms.until_problem = Some("Enter a date and a time that are still to come.");
            }
            Some(Refused::Volume { events, seconds }) => {
                forms.events.clone_from(events);
                forms.seconds = *seconds;
                let most = number(MOST_MUTED_EVENTS);
                forms.events_problem = Some(format!("Enter a whole number from 1 to {most}."));
            }
            Some(Refused::Stale | Refused::Label { .. }) | None => {}
        }
        forms
    }

    /// The same with all that someone typed into `fields`, because they have to send them once more.
    pub(super) fn with_typed(mut self, fields: &Fields) -> Self {
        self.until.clone_from(&fields.until);
        self.events.clone_from(&fields.events);
        if let Some(seconds) = fields.window() {
            self.seconds = seconds;
        }
        let others = [RESOLVE, RESOLVE_IN_NEXT, OPEN];
        self.are_open |= !others.contains(&fields.action.as_str());
        self
    }

    pub(super) fn until(&self) -> Field<'_> {
        Field::new("Until, in UTC", "until", "datetime-local", "off")
            .value(&self.until)
            .problem(self.until_problem)
    }

    pub(super) fn events(&self) -> Field<'_> {
        let (label, help) = match self.counts {
            Counts::Events => ("Events", "Those count that arrive after you mute it."),
            Counts::Failures => ("Failures", "Those count that come after you mute it."),
            Counts::Either => (
                "Events",
                "Those count that arrive after you mute it. For a Cron Monitor, its failures count.",
            ),
        };
        Field::new(label, "events", "text", "off")
            .value(&self.events)
            .number()
            .help(help)
            .problem(self.events_problem.as_deref())
    }
}

impl Member {
    pub(in crate::pages) fn works_issues(&self) -> bool {
        self.role >= Role::Contributor
    }

    /// The same for the Issues of `project`, which nobody works while it is archived.
    pub(in crate::pages) fn works_issues_of(&self, project: &Project) -> bool {
        self.works_issues() && project.archived.is_none()
    }
}

/// What has become of an Issue, and the forms to change that. Those that would change nothing are not there.
#[derive(Template)]
#[template(path = "issues/actions.html")]
pub struct Actions {
    visit: Visit,
    to: Link,
    status: Status,
    /// As in [`Issue`].
    job: Option<Job>,
    revision: i64,
    /// What each form sends along, to come back to the same page.
    fields: Vec<(&'static str, String)>,
    /// `None` if the Member may only read.
    releases: Option<Vec<Release>>,
    mute: MuteForms,
    labels: Labels,
    is_stale: bool,
}

impl HtmlSafe for Actions {}

impl Actions {
    /// For `issue`, which is one of `project`. `fields` are those of [`Fields`] that lead back to this page.
    pub async fn new(
        app: &App,
        visit: &Visit,
        member: &Member,
        project: &Project,
        issue: &Issue,
        fields: Vec<(&'static str, String)>,
        refused: Option<&Refused>,
    ) -> Result<Self, Failure> {
        let to = project.address(&format!("issues/{}/state", issue.id));
        let releases = match member.works_issues_of(project) {
            true if issue.job.is_some() => Some(Vec::new()),
            true => Some(app.issues.releases(project.id).await?),
            false => None,
        };
        let counts = match issue.job {
            Some(_) => Counts::Failures,
            None => Counts::Events,
        };
        Ok(Self {
            visit: visit.clone(),
            to: visit.links.in_organisation(&member.organisation, &to),
            status: issue.status.clone(),
            job: issue.job.clone(),
            revision: issue.revision,
            labels: Labels::new(app, visit, member, project, issue, &fields, refused).await?,
            fields,
            releases,
            mute: MuteForms::new(&issue.status, counts, refused, app.clock.now()),
            is_stale: matches!(refused, Some(Refused::Stale)),
        })
    }

    /// Whether there is nothing to say or to do.
    pub(super) fn is_empty(&self) -> bool {
        !self.is_stale
            && self.releases.is_none()
            && self.labels.is_empty()
            && self.outlook().is_none()
    }

    fn offers(&self, action: Action) -> bool {
        let is_possible = self.job.is_none() || !action.is_about_release();
        is_possible && self.status.is_changed_by(action)
    }

    /// Whether the fix is in `release` as it is now.
    fn has_fix(&self, release: &Release) -> bool {
        !self.offers(Action::ResolveIn(release.id))
    }

    fn is_muted(&self) -> bool {
        matches!(self.status, Status::Muted(_))
    }

    /// What will change the Issue by itself.
    fn outlook(&self) -> Option<String> {
        match &self.status {
            Status::Open => self.job.as_ref()?.resolves(),
            Status::Muted(mute) => Some(match mute {
                Mute::Forever | Mute::UntilVolume(_)
                    if self.job.as_ref().is_some_and(|job| job.watched.is_none()) =>
                {
                    "Its Cron Monitor was deleted. It stays muted until someone ends that."
                        .to_owned()
                }
                Mute::Forever => "It stays muted until someone ends that.".to_owned(),
                Mute::Until(time) => format!("It is muted until {}.", date(time)),
                Mute::UntilVolume(volume) => {
                    let volume = volume.in_words(self.job.is_some(), false);
                    format!("It is muted until {volume}.")
                }
            }),
            Status::AwaitsRelease => {
                Some("It will be resolved when an Event comes from a newer Release.".to_owned())
            }
            Status::Resolved(Some(release)) => Some(format!(
                "An Event from Release {} or a later one will reopen it.",
                short(&release.name)
            )),
            Status::Resolved(None) if let Some(job) = &self.job => Some(job.reopens()),
            Status::Resolved(None) => Some("The next Event will reopen it.".to_owned()),
        }
    }
}

impl Job {
    /// What will resolve the Issue while it is open.
    fn resolves(&self) -> Option<String> {
        let watched = self.watched.as_ref()?;
        let runs = more(watched.successes, watched.successes_to_resolve, "success");
        Some(format!("{runs} will resolve it."))
    }

    /// What will reopen the Issue while it is resolved.
    fn reopens(&self) -> String {
        match &self.watched {
            Some(watched) => {
                let runs = more(watched.failures, watched.failures_to_open, "failure");
                format!("{runs} will reopen it.")
            }
            None => "Its Cron Monitor was deleted, so nothing will reopen it.".to_owned(),
        }
    }
}

/// How many more runs it takes, after `count` in a row, until there are `enough`. `what` is how each of them ends.
fn more(count: u32, enough: u32, what: &str) -> String {
    let plural = match what {
        "success" => "successes",
        _ => "failures",
    };
    match (count, enough.saturating_sub(count)) {
        (_, 0 | 1) => format!("The next {what}"),
        (0, missing) => format!("{} {plural} in a row", number(missing)),
        (_, missing) => format!("{} more {plural} in a row", number(missing)),
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Fields {
    pub(super) action: String,
    /// That of the Issue when the page was drawn.
    revision: String,
    /// The id of the Release with the fix, for [`RESOLVE_IN`].
    fixed_in: String,
    /// What was typed as the name of a Label.
    pub(super) name: String,
    /// For [`MUTE_UNTIL`].
    until: String,
    /// For [`MUTE_UNTIL_VOLUME`], with the time in seconds.
    events: String,
    within: String,
    /// [`LIST`].
    list: String,
    /// [`BELOW`].
    below: String,
    /// The id of the Event that the page of the Issue showed, unless it was the latest, and which frames.
    event: String,
    frames: String,
    /// What was asked of the list.
    #[serde(flatten)]
    pub(super) asked: list::Asked,
}

impl Fields {
    /// The time for [`MUTE_UNTIL_VOLUME`], if the form offers it.
    fn window(&self) -> Option<i64> {
        let seconds = self.within.parse().ok();
        seconds.filter(|seconds| WINDOWS.contains(seconds))
    }

    /// What to do, or why that cannot be done at `now`. `None` if no form sends this.
    pub(super) fn action(&self, now: Timestamp) -> Option<Result<Action, Refused>> {
        Some(Ok(match self.action.as_str() {
            OPEN => Action::Open,
            RESOLVE => Action::Resolve,
            RESOLVE_IN_NEXT => Action::ResolveInNextRelease,
            RESOLVE_IN => Action::ResolveIn(self.fixed_in.parse().ok()?),
            MUTE => Action::Mute(Mute::Forever),
            MUTE_UNTIL => match events::time(&Value::from(self.until.trim())) {
                Some(time) if time > now => Action::Mute(Mute::Until(time)),
                _ => return Some(Err(Refused::Until(self.until.clone()))),
            },
            MUTE_UNTIL_VOLUME => {
                let seconds = self.window()?;
                match self.events.trim().parse() {
                    Ok(events @ 1..=MOST_MUTED_EVENTS) => {
                        Action::Mute(Mute::UntilVolume(Volume { events, seconds }))
                    }
                    _ => {
                        let events = self.events.clone();
                        return Some(Err(Refused::Volume { events, seconds }));
                    }
                }
            }
            _ => return None,
        }))
    }
}

/// Where a form about one Issue was: on its page, or in the preview beside a list.
pub(super) struct Back<'a> {
    open: &'a OpenProject,
    issue: i64,
    /// The list, as [`list::draw`] takes it, or `None` on the page of the Issue.
    of: Option<Option<&'a OpenProject>>,
    /// What was asked of that list, with the preview.
    pub(super) list: list::Asked,
    /// [`BELOW`].
    below: Option<i64>,
    /// The Event that the page of the Issue showed, unless it was the latest, and what was asked of it.
    event: Option<EventId>,
    asked: Asked,
}

impl<'a> Back<'a> {
    pub(super) fn new(fields: &Fields, open: &'a OpenProject, issue: i64) -> Result<Self, Failure> {
        let asked = Asked {
            frames: fields.frames.clone(),
            ..Asked::default()
        };
        asked.only_own()?;
        Ok(Self {
            open,
            issue,
            of: match fields.list.as_str() {
                "" => None,
                OF_PROJECT => Some(Some(open)),
                OF_ALL => Some(None),
                _ => return Err(Failure::NotFound),
            },
            list: fields.asked.with_preview(issue),
            below: fields.below.parse().ok(),
            event: match fields.event.as_str() {
                "" => None,
                event => Some(hex_id(event).ok_or(Failure::NotFound)?),
            },
            asked,
        })
    }

    /// Leads there. `is_kept` says whether the list still has the Issue.
    pub(super) fn lead(&self, app: &App, member: &Member, is_kept: bool) -> Response {
        let address = match self.of {
            Some(of) => {
                let row = self.below.filter(|_| !is_kept).unwrap_or(self.issue);
                let address = self.list.address(&list::page_of(of));
                format!("{address}#{}", list::row_with(row))
            }
            None => {
                let event = self.event.map(|event| format!("/events/{}", hex(&event)));
                let event = event.unwrap_or_default();
                let page = format!("issues/{}{event}{}", self.issue, query(&self.asked.frames));
                self.open.project.address(&page)
            }
        };
        app.redirect_in(&member.organisation, &address)
    }

    /// Shows the Issue there as it is now, and why nothing was done.
    pub(super) async fn refuse(
        &self,
        app: &App,
        visit: &Visit,
        member: &Member,
        refused: &Refused,
    ) -> Result<Response, Failure> {
        let page = match self.of {
            Some(of) => {
                let said = Said::Refused(refused);
                list::draw(app, visit, member, of, &self.list, said).await?
            }
            None => {
                let shown = (self.issue, self.event);
                let refused = Some(refused);
                show(app, visit, member, self.open, shown, &self.asked, refused).await?
            }
        };
        Ok((refused.status(), page).into_response())
    }
}

/// Does what the form says and leads back to where it was. If that cannot be done, or something else has changed the
/// Issue since, it changes nothing, and shows the Issue as it is now.
pub async fn act(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
    IssueId(id): IssueId,
    Form(fields): Form<Fields>,
) -> Result<Response, Failure> {
    let action = fields.action(app.clock.now()).ok_or(Failure::NotFound)?;
    let revision = fields.revision.parse().map_err(|_| Failure::NotFound)?;
    let back = Back::new(&fields, &open, id)?;
    let action = match action {
        Ok(action) => action,
        Err(refused) => return back.refuse(&app, &visit, &member, &refused).await,
    };
    let is_kept = back.list.keeps(action)?;
    let acting = app
        .issues
        .act(&open.project, (id, revision), action, &member);
    match acting.await? {
        // No page offers the second.
        Outcome::Gone | Outcome::HasNoReleases => Err(Failure::NotFound),
        Outcome::Changed | Outcome::Unchanged => Ok(back.lead(&app, &member, is_kept)),
        Outcome::Stale => back.refuse(&app, &visit, &member, &Refused::Stale).await,
    }
}
