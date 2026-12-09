//! The list of Projects, and each Project's settings with its DSN. Every Member can read them, and
//! Owners and Admins can change them.

mod snippets;
mod tabs;

use std::str::FromStr;

use askama::Template;
use axum::{
    Form,
    extract::{FromRequestParts, Query, RawPathParams, State},
    http::{StatusCode, request::Parts},
    response::{IntoResponse, Response},
};
use serde::Deserialize;

use self::snippets::Snippet;
pub use self::tabs::{Tab, Tabs};
use super::{
    App, date,
    failure::Failure,
    field::{Field, focus_on_problem},
    frames::{self, Section},
    number, redirect,
    visit::Visit,
};
use crate::{
    events::{EventId, hex_id},
    links::Link,
    losses::{DAYS_OF_DROPS, Loss, Reason, SdkReason},
    people::{LONGEST_NAME, Member, Role},
    projects::{Key, NameError, Project},
    storage::Day,
};

/// The Project in a page's address, as `{project}`. A handler that asks for it answers "not found"
/// if the Member's Organisation has no such Project. The route must ask for a Role.
pub struct OpenProject {
    pub project: Project,
    /// Every Project of the Organisation that is not archived, for the switcher.
    pub all: Vec<Project>,
    /// What Warder refused of it lately. The frame says so on each of its pages.
    pub refused: Vec<Loss<Reason>>,
}

impl FromRequestParts<App> for OpenProject {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Failure> {
        let id: i64 = id_in_address(parts, app, "project").await?;
        let member = Member::from_request_parts(parts, app).await?;
        let project = app.projects.find(&member.organisation, id).await?;
        let project = project.ok_or(Failure::NotFound)?;
        let all = app.projects.all(&member.organisation).await?;
        let refused = app.losses.refused_lately(&project).await?;
        Ok(Self {
            project,
            all,
            refused,
        })
    }
}

impl OpenProject {
    /// What a view across Projects shows from one of its pages, such as the Logs of a trace: those that are not archived,
    /// and this one, also if it is.
    pub fn and_others(&self) -> Vec<Project> {
        let mut all = self.all.clone();
        if self.project.archived.is_some() {
            all.push(self.project.clone());
        }
        all
    }
}

/// The id of a key in an address, as `{key}`. It can be any number.
pub struct KeyId(i64);

impl FromRequestParts<App> for KeyId {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Failure> {
        id_in_address(parts, app, "key").await.map(Self)
    }
}

/// The id of an Issue in an address, as `{issue}`. It can be any number.
pub struct IssueId(pub i64);

impl FromRequestParts<App> for IssueId {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Failure> {
        id_in_address(parts, app, "issue").await.map(Self)
    }
}

/// The id of an Event in an address, as `{event}`. There may be none with it.
pub struct OpenEventId(pub EventId);

impl FromRequestParts<App> for OpenEventId {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Failure> {
        let id: String = id_in_address(parts, app, "event").await?;
        hex_id(&id).map(Self).ok_or(Failure::NotFound)
    }
}

/// The id of a Cron Monitor in an address, as `{monitor}`. It can be any number.
pub struct CronMonitorId(pub i64);

impl FromRequestParts<App> for CronMonitorId {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Failure> {
        id_in_address(parts, app, "monitor").await.map(Self)
    }
}

/// The id of a saved search in an address, as `{saved}`. It can be any number.
pub struct SavedId(pub i64);

impl FromRequestParts<App> for SavedId {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Failure> {
        id_in_address(parts, app, "saved").await.map(Self)
    }
}

/// The id of a Label in an address, as `{label}`. It can be any number.
pub struct LabelId(pub i64);

impl FromRequestParts<App> for LabelId {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Failure> {
        id_in_address(parts, app, "label").await.map(Self)
    }
}

/// The id of an Invitation in an address, as `{invitation}`. It can be any number.
pub struct InvitationId(pub i64);

impl FromRequestParts<App> for InvitationId {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Failure> {
        id_in_address(parts, app, "invitation").await.map(Self)
    }
}

/// The id of a Member in an address, as `{member}`. It can be any number.
pub struct MemberId(pub i64);

impl FromRequestParts<App> for MemberId {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Failure> {
        id_in_address(parts, app, "member").await.map(Self)
    }
}

/// The id of a Channel in an address, as `{channel}`. It can be any number.
pub struct ChannelId(pub i64);

impl FromRequestParts<App> for ChannelId {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Failure> {
        id_in_address(parts, app, "channel").await.map(Self)
    }
}

/// The Alert rule in an address, as `{rule}`. Whoever uses it has to check that it is the Project's.
pub struct RuleId(pub i64);

impl FromRequestParts<App> for RuleId {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Failure> {
        id_in_address(parts, app, "rule").await.map(Self)
    }
}

/// Which Log an address means, as `{day}` and `{log}`. There may be none.
pub struct LogId {
    pub day: Day,
    pub id: i64,
}

impl FromRequestParts<App> for LogId {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Failure> {
        Ok(Self {
            day: id_in_address(parts, app, "day").await?,
            id: id_in_address(parts, app, "log").await?,
        })
    }
}

async fn id_in_address<T: FromStr>(parts: &mut Parts, app: &App, name: &str) -> Result<T, Failure> {
    let parameters = RawPathParams::from_request_parts(parts, app).await;
    let parameters = parameters.map_err(|_| Failure::NotFound)?;
    let mut parameters = parameters.iter();
    let found = parameters.find(|(found, _)| *found == name);
    let id = found.and_then(|(_, id)| id.parse().ok());
    id.ok_or(Failure::NotFound)
}

/// What templates and redirects use.
impl Project {
    /// The address of one of its pages, for the functions that build links.
    pub fn address(&self, page: &str) -> String {
        format!("/projects/{}/{page}", self.id)
    }
}

impl<R> Loss<R> {
    /// How much it was: "1,234 Events".
    pub fn amount(&self) -> String {
        let (one, more) = self.kind.words();
        let kind = if self.quantity == 1 { one } else { more };
        format!("{} {kind}", number(self.quantity))
    }
}

impl Member {
    fn runs_projects(&self) -> bool {
        self.role >= Role::Admin
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Fields {
    name: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct LimitFields {
    rate_limit: String,
}

#[derive(Template)]
#[template(path = "projects/first.html")]
pub struct FirstProject<'a> {
    visit: &'a Visit,
    member: &'a Member,
    fields: [Field<'a>; 1],
}

impl askama::filters::HtmlSafe for FirstProject<'_> {}

/// What stands in for the Projects while there are none: how to create the first.
pub fn first<'a>(visit: &'a Visit, member: &'a Member) -> FirstProject<'a> {
    let fields = name_field("", None);
    FirstProject {
        visit,
        member,
        fields,
    }
}

/// Which Projects the list shows.
#[derive(Clone, Copy, PartialEq)]
enum Shown {
    Active,
    Archived,
}

/// The same, as `show` in the address of the list. Anything else than `archived` is the active ones.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Showing {
    show: String,
}

#[derive(Template)]
#[template(path = "projects/list.html")]
struct List<'a> {
    visit: &'a Visit,
    member: &'a Member,
    shown: Shown,
    /// Those that are shown.
    projects: &'a [Project],
    active: usize,
    archived: usize,
    fields: [Field<'a>; 1],
    /// Whether the form to create one is open from the start.
    is_creating: bool,
}

#[derive(Template)]
#[template(path = "projects/settings.html")]
struct Settings<'a> {
    visit: &'a Visit,
    member: &'a Member,
    project: &'a Project,
    tabs: Tabs<'a>,
    /// Whether the Member may change the settings now: not while the Project is archived.
    may_change: bool,
    fields: [Field<'a>; 1],
    limit_fields: [Field<'a>; 1],
    /// `None` without an active key.
    dsn: Option<&'a str>,
    snippets: Vec<Snippet>,
    keys: &'a [Key],
    dropped: &'a [Loss<SdkReason>],
}

fn name_field<'a>(typed: &'a str, problem: Option<&'a str>) -> [Field<'a>; 1] {
    focus_on_problem([Field::new("Project name", "name", "text", "off")
        .value(typed)
        .longest(LONGEST_NAME)
        .problem(problem)])
}

fn limit_field<'a>(typed: &'a str, problem: Option<&'a str>) -> [Field<'a>; 1] {
    focus_on_problem([Field::new("Events a minute", "rate_limit", "text", "off")
        .value(typed)
        .optional("No limit")
        .number()
        .problem(problem)])
}

/// What was typed into a form of the settings and not saved, with what is wrong with it.
enum Refused<'a> {
    Name(&'a str, &'a str),
    RateLimit(&'a str, &'a str),
}

impl List<'_> {
    /// The choices of what to show, each with its name, how many there are, its link, and whether it is shown.
    fn choices(&self) -> [(&'static str, usize, Link, bool); 2] {
        let link = |address| {
            let links = &self.visit.links;
            links.in_organisation(&self.member.organisation, address)
        };
        [
            (
                "Active",
                self.active,
                link("/projects"),
                self.shown == Shown::Active,
            ),
            (
                "Archived",
                self.archived,
                link("/projects?show=archived"),
                self.shown == Shown::Archived,
            ),
        ]
    }
}

pub async fn list(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    Query(Showing { show }): Query<Showing>,
) -> Result<Response, Failure> {
    let shown = match show.as_str() {
        "archived" => Shown::Archived,
        _ => Shown::Active,
    };
    draw_list(&app, &visit, &member, shown, "", None).await
}

pub async fn create(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    Form(Fields { name }): Form<Fields>,
) -> Result<Response, Failure> {
    match app.projects.create(&member.organisation, &name).await {
        Ok(project) => {
            let address = format!("/projects/{project}/settings");
            let settings = app.links.in_organisation(&member.organisation, &address);
            Ok(redirect(&settings))
        }
        Err(NameError::Problem(problem)) => {
            let shown = Shown::Active;
            let page = draw_list(&app, &visit, &member, shown, &name, Some(problem)).await?;
            Ok((StatusCode::UNPROCESSABLE_ENTITY, page).into_response())
        }
        Err(NameError::Storage(error)) => Err(error.into()),
    }
}

async fn draw_list(
    app: &App,
    visit: &Visit,
    member: &Member,
    shown: Shown,
    typed: &str,
    problem: Option<&str>,
) -> Result<Response, Failure> {
    let all = app.projects.with_archived(&member.organisation).await?;
    let (archived, active): (Vec<_>, Vec<_>) = all
        .into_iter()
        .partition(|project| project.archived.is_some());
    let projects = match shown {
        Shown::Active => &active,
        Shown::Archived => &archived,
    };
    let list = List {
        visit,
        member,
        shown,
        projects,
        active: active.len(),
        archived: archived.len(),
        fields: name_field(typed, problem),
        is_creating: problem.is_some(),
    };
    frames::signed_in(visit, member, Some(Section::Projects), "Projects", &list)
}

pub async fn settings(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
) -> Result<Response, Failure> {
    draw_settings(&app, &visit, &member, &open, None).await
}

pub async fn rename(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
    Form(Fields { name }): Form<Fields>,
) -> Result<Response, Failure> {
    match app.projects.rename(&open.project, &name).await {
        Ok(()) => Ok(back_to_settings(&app, &member, &open)),
        Err(NameError::Problem(problem)) => {
            let refused = Some(Refused::Name(&name, problem));
            let page = draw_settings(&app, &visit, &member, &open, refused).await?;
            Ok((StatusCode::UNPROCESSABLE_ENTITY, page).into_response())
        }
        Err(NameError::Storage(error)) => Err(error.into()),
    }
}

pub async fn set_rate_limit(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
    Form(LimitFields { rate_limit }): Form<LimitFields>,
) -> Result<Response, Failure> {
    let limit = match rate_limit.trim() {
        "" => None,
        typed => match typed.parse() {
            Ok(limit @ 1..=1_000_000) => Some(limit),
            _ => {
                let problem = "Enter a whole number from 1 to 1,000,000, or nothing for no limit.";
                let refused = Some(Refused::RateLimit(&rate_limit, problem));
                let page = draw_settings(&app, &visit, &member, &open, refused).await?;
                return Ok((StatusCode::UNPROCESSABLE_ENTITY, page).into_response());
            }
        },
    };
    app.projects.set_rate_limit(&open.project, limit).await?;
    Ok(back_to_settings(&app, &member, &open))
}

pub async fn create_key(
    State(app): State<App>,
    member: Member,
    open: OpenProject,
) -> Result<Response, Failure> {
    app.projects.create_key(&open.project).await?;
    Ok(back_to_settings(&app, &member, &open))
}

pub async fn rotate_key(
    State(app): State<App>,
    member: Member,
    open: OpenProject,
    KeyId(key): KeyId,
) -> Result<Response, Failure> {
    app.projects.rotate_key(&open.project, key).await?;
    Ok(back_to_settings(&app, &member, &open))
}

pub async fn revoke_key(
    State(app): State<App>,
    member: Member,
    open: OpenProject,
    KeyId(key): KeyId,
) -> Result<Response, Failure> {
    app.projects.revoke_key(&open.project, key).await?;
    Ok(back_to_settings(&app, &member, &open))
}

pub async fn archive(
    State(app): State<App>,
    member: Member,
    open: OpenProject,
) -> Result<Response, Failure> {
    let (cron_monitors, channels) = (&app.cron_monitors, &app.channels);
    let archiving = app
        .projects
        .archive(&open.project, &member, cron_monitors, channels);
    archiving.await?;
    Ok(back_to_settings(&app, &member, &open))
}

pub async fn unarchive(
    State(app): State<App>,
    member: Member,
    open: OpenProject,
) -> Result<Response, Failure> {
    app.projects.unarchive(&open.project, &member).await?;
    Ok(back_to_settings(&app, &member, &open))
}

fn back_to_settings(app: &App, member: &Member, open: &OpenProject) -> Response {
    let address = open.project.address("settings");
    redirect(&app.links.in_organisation(&member.organisation, &address))
}

async fn draw_settings(
    app: &App,
    visit: &Visit,
    member: &Member,
    open: &OpenProject,
    refused: Option<Refused<'_>>,
) -> Result<Response, Failure> {
    let project = &open.project;
    let limit = project.rate_limit.map(|limit| limit.to_string());
    let mut fields = name_field(&project.name, None);
    let mut limit_fields = limit_field(limit.as_deref().unwrap_or_default(), None);
    match refused {
        Some(Refused::Name(typed, problem)) => fields = name_field(typed, Some(problem)),
        Some(Refused::RateLimit(typed, problem)) => {
            limit_fields = limit_field(typed, Some(problem));
        }
        None => {}
    }
    let keys = &app.projects.keys(project).await?;
    let active = keys.iter().find(|key| key.revoked_at.is_none());
    let dsn = active.map(|key| app.links.dsn(project.id, &key.public_key));
    let settings = Settings {
        visit,
        member,
        project,
        tabs: Tabs {
            visit,
            member,
            project,
            open: Tab::Settings,
        },
        may_change: member.runs_projects() && project.archived.is_none(),
        fields,
        limit_fields,
        dsn: dsn.as_deref(),
        snippets: dsn.as_deref().map(snippets::all).unwrap_or_default(),
        keys,
        dropped: &app.losses.dropped_lately(project).await?,
    };
    let title = format!("{} settings", project.name);
    let section = Some(Section::ProjectSettings(open));
    frames::signed_in(visit, member, section, &title, &settings)
}
