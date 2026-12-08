//! What people do with an Issue, on its page and in the preview beside a list.

use askama::{Template, filters::HtmlSafe};
use axum::{
    Form,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;

use super::{Asked, list, query, short, show};
use crate::{
    events::{Action, Issue, Outcome, RELEASES_OFFERED, Release, Status, hex_id},
    links::Link,
    pages::{
        App,
        failure::Failure,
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

/// The names of the actions in the forms.
const OPEN: &str = "open";
const RESOLVE: &str = "resolve";
const RESOLVE_IN_NEXT: &str = "resolve_in_next";
const RESOLVE_IN: &str = "resolve_in";

impl Member {
    fn works_issues(&self) -> bool {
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
        is_stale: bool,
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
            is_stale,
        })
    }

    fn offers(&self, action: Action) -> bool {
        self.status.is_changed_by(action)
    }

    /// Whether the fix is in `release` as it is now.
    fn has_fix(&self, release: &Release) -> bool {
        !self.offers(Action::ResolveIn(release.id))
    }

    /// What will change the Issue by itself.
    fn outlook(&self) -> Option<String> {
        match &self.status {
            Status::Open | Status::Muted => None,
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
    action: String,
    /// That of the Issue when the page was drawn.
    revision: String,
    /// The id of the Release with the fix, for [`RESOLVE_IN`].
    fixed_in: String,
    /// [`LIST`].
    list: String,
    /// The id of the Event that the page of the Issue showed, unless it was the latest, and which frames.
    event: String,
    frames: String,
    /// What was asked of the list.
    #[serde(flatten)]
    asked: list::Asked,
}

impl Fields {
    fn action(&self) -> Option<Action> {
        Some(match self.action.as_str() {
            OPEN => Action::Open,
            RESOLVE => Action::Resolve,
            RESOLVE_IN_NEXT => Action::ResolveInNextRelease,
            RESOLVE_IN => Action::ResolveIn(self.fixed_in.parse().ok()?),
            _ => return None,
        })
    }
}

/// Does what the form says and leads back to where it was. If something else has changed the Issue since, it changes
/// nothing, and shows the Issue as it is now.
pub async fn act(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
    IssueId(id): IssueId,
    Form(fields): Form<Fields>,
) -> Result<Response, Failure> {
    let action = fields.action().ok_or(Failure::NotFound)?;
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
    let acting = app
        .issues
        .act(&open.project, (id, revision), action, &member);
    match acting.await? {
        Outcome::Gone => Err(Failure::NotFound),
        Outcome::Changed | Outcome::Unchanged => {
            let address = match (of, &fields.event[..]) {
                (Some(of), _) => {
                    let address = list.address(&list::page_of(of));
                    format!("{address}#{}", list::row_with(id))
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
        Outcome::Stale => {
            let page = match of {
                Some(of) => list::draw(&app, &visit, &member, of, &list, true).await?,
                None => show(&app, &visit, &member, &open, (id, event), &asked, true).await?,
            };
            Ok((StatusCode::CONFLICT, page).into_response())
        }
    }
}
