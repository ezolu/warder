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
    list::{self, Said},
    query, short, show, span,
};
use crate::{
    events::{
        self, Action, Issue, MOST_MUTED_EVENTS, Mute, Outcome, RELEASES_OFFERED, Release, Status,
        Volume, hex_id,
    },
    links::Link,
    pages::{
        App, date,
        failure::Failure,
        field::Field,
        number,
        projects::{IssueId, OpenProject},
        redirect,
        visit::Visit,
    },
    people::{Member, Role},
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
}

impl Refused {
    fn status(&self) -> StatusCode {
        match self {
            Self::Stale => StatusCode::CONFLICT,
            Self::Until(_) | Self::Volume { .. } => StatusCode::UNPROCESSABLE_ENTITY,
        }
    }
}

/// What the forms for a Mute show.
pub(super) struct MuteForms {
    until: String,
    until_problem: Option<&'static str>,
    events: String,
    events_problem: Option<String>,
    pub(super) seconds: i64,
    /// Whether they are shown before someone asks for them.
    pub(super) are_open: bool,
}

impl MuteForms {
    pub(super) fn new(status: &Status, refused: Option<&Refused>, now: Timestamp) -> Self {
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
            Some(Refused::Stale) | None => {}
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
        Field::new("Events", "events", "text", "off")
            .value(&self.events)
            .number()
            .help("Those count that arrive after you mute it.")
            .problem(self.events_problem.as_deref())
    }
}

impl Member {
    pub(super) fn works_issues(&self) -> bool {
        self.role >= Role::Contributor
    }
}

/// What has become of an Issue, and the forms to change that. Those that would change nothing are not there.
#[derive(Template)]
#[template(path = "issues/actions.html")]
pub struct Actions {
    visit: Visit,
    to: Link,
    status: Status,
    revision: i64,
    /// What each form sends along, to come back to the same page.
    fields: Vec<(&'static str, String)>,
    /// `None` if the Member may only read.
    releases: Option<Vec<Release>>,
    mute: MuteForms,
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
        let releases = match member.works_issues() {
            true => Some(app.issues.releases(project.id).await?),
            false => None,
        };
        Ok(Self {
            visit: visit.clone(),
            to: visit.links.in_organisation(&member.organisation, &to),
            status: issue.status.clone(),
            revision: issue.revision,
            fields,
            releases,
            mute: MuteForms::new(&issue.status, refused, app.clock.now()),
            is_stale: matches!(refused, Some(Refused::Stale)),
        })
    }

    fn offers(&self, action: Action) -> bool {
        self.status.is_changed_by(action)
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
            Status::Open => None,
            Status::Muted(mute) => Some(match mute {
                Mute::Forever => "It stays muted until someone ends that.".to_owned(),
                Mute::Until(time) => format!("It is muted until {}.", date(time)),
                Mute::UntilVolume(volume) => {
                    let events = volume.in_words("arrives", "arrive");
                    format!("It is muted until {events}.")
                }
            }),
            Status::AwaitsRelease => {
                Some("It will be resolved when an Event comes from a newer Release.".to_owned())
            }
            Status::Resolved(Some(release)) => Some(format!(
                "An Event from Release {} or a later one will reopen it.",
                short(&release.name)
            )),
            Status::Resolved(None) => Some("The next Event will reopen it.".to_owned()),
        }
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
    let of = match fields.list.as_str() {
        "" => None,
        OF_PROJECT => Some(Some(&open)),
        OF_ALL => Some(None),
        _ => return Err(Failure::NotFound),
    };
    let event = match fields.event.as_str() {
        "" => None,
        event => Some(hex_id(event).ok_or(Failure::NotFound)?),
    };
    let asked = Asked {
        frames: fields.frames,
        ..Asked::default()
    };
    asked.only_own()?;
    let list = fields.asked.with_preview(id);
    let row = match &action {
        Ok(action) if !list.keeps(*action)? => fields.below.parse().unwrap_or(id),
        _ => id,
    };
    let outcome = match action {
        Ok(action) => {
            let seen = (id, revision);
            let acting = app.issues.act(&open.project, seen, action, &member);
            match acting.await? {
                Outcome::Gone => return Err(Failure::NotFound),
                Outcome::Changed | Outcome::Unchanged => Ok(()),
                Outcome::Stale => Err(Refused::Stale),
            }
        }
        Err(refused) => Err(refused),
    };
    match outcome {
        Ok(()) => {
            let address = match (of, &fields.event[..]) {
                (Some(of), _) => {
                    let address = list.address(&list::page_of(of));
                    format!("{address}#{}", list::row_with(row))
                }
                (None, event) => {
                    let event = match event {
                        "" => String::new(),
                        event => format!("/events/{event}"),
                    };
                    let page = format!("issues/{id}{event}{}", query(&asked.frames));
                    open.project.address(&page)
                }
            };
            Ok(redirect(
                &app.links.in_organisation(&member.organisation, &address),
            ))
        }
        Err(refused) => {
            let page = match of {
                Some(of) => {
                    let said = Said::Refused(&refused);
                    list::draw(&app, &visit, &member, of, &list, said).await?
                }
                None => {
                    show(
                        &app,
                        &visit,
                        &member,
                        &open,
                        (id, event),
                        &asked,
                        Some(&refused),
                    )
                    .await?
                }
            };
            Ok((refused.status(), page).into_response())
        }
    }
}
