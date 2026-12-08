//! The list of Projects, and each Project's settings with its DSN. Every Member can read them, and
//! Owners and Admins can change them.

mod snippets;

use askama::Template;
use axum::{
    Form,
    extract::{FromRequestParts, RawPathParams, State},
    http::{StatusCode, request::Parts},
    response::{IntoResponse, Response},
};
use serde::Deserialize;

use self::snippets::Snippet;
use super::{
    App, date,
    failure::Failure,
    field::{Field, focus_on_problem},
    frames::{self, Section},
    redirect,
    visit::Visit,
};
use crate::{
    people::{LONGEST_NAME, Member, Role},
    projects::{Key, NameError, Project},
};

/// The Project in a page's address, as `{project}`. A handler that asks for it answers "not found"
/// if the Member's Organisation has no such Project. The route must ask for a Role.
pub struct OpenProject {
    pub project: Project,
    /// Every Project of the Organisation, this one too, for the switcher.
    pub all: Vec<Project>,
}

impl FromRequestParts<App> for OpenProject {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Failure> {
        let id = id_in_address(parts, app, "project").await?;
        let member = Member::from_request_parts(parts, app).await?;
        let all = app.projects.all(&member.organisation).await?;
        let project = all.iter().find(|project| project.id == id).cloned();
        let project = project.ok_or(Failure::NotFound)?;
        Ok(Self { project, all })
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

async fn id_in_address(parts: &mut Parts, app: &App, name: &str) -> Result<i64, Failure> {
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

#[derive(Template)]
#[template(path = "projects/list.html")]
struct List<'a> {
    visit: &'a Visit,
    member: &'a Member,
    projects: &'a [Project],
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
    fields: [Field<'a>; 1],
    /// `None` without an active key.
    dsn: Option<&'a str>,
    snippets: Vec<Snippet>,
    keys: &'a [Key],
}

fn name_field<'a>(typed: &'a str, problem: Option<&'a str>) -> [Field<'a>; 1] {
    focus_on_problem([Field::new("Project name", "name", "text", "off")
        .value(typed)
        .longest(LONGEST_NAME)
        .problem(problem)])
}

pub async fn list(
    State(app): State<App>,
    visit: Visit,
    member: Member,
) -> Result<Response, Failure> {
    draw_list(&app, &visit, &member, "", None).await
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
            let page = draw_list(&app, &visit, &member, &name, Some(problem)).await?;
            Ok((StatusCode::UNPROCESSABLE_ENTITY, page).into_response())
        }
        Err(NameError::Storage(error)) => Err(error.into()),
    }
}

async fn draw_list(
    app: &App,
    visit: &Visit,
    member: &Member,
    typed: &str,
    problem: Option<&str>,
) -> Result<Response, Failure> {
    let projects = &app.projects.all(&member.organisation).await?;
    let list = List {
        visit,
        member,
        projects,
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
    draw_settings(&app, &visit, &member, &open, &open.project.name, None).await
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
            let page = draw_settings(&app, &visit, &member, &open, &name, Some(problem)).await?;
            Ok((StatusCode::UNPROCESSABLE_ENTITY, page).into_response())
        }
        Err(NameError::Storage(error)) => Err(error.into()),
    }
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

fn back_to_settings(app: &App, member: &Member, open: &OpenProject) -> Response {
    let address = open.project.address("settings");
    redirect(&app.links.in_organisation(&member.organisation, &address))
}

async fn draw_settings(
    app: &App,
    visit: &Visit,
    member: &Member,
    open: &OpenProject,
    typed: &str,
    problem: Option<&str>,
) -> Result<Response, Failure> {
    let project = &open.project;
    let keys = &app.projects.keys(project).await?;
    let active = keys.iter().find(|key| key.revoked_at.is_none());
    let dsn = active.map(|key| app.links.dsn(project.id, &key.public_key));
    let settings = Settings {
        visit,
        member,
        project,
        fields: name_field(typed, problem),
        dsn: dsn.as_deref(),
        snippets: dsn.as_deref().map(snippets::all).unwrap_or_default(),
        keys,
    };
    let title = format!("{} settings", project.name);
    let section = Some(Section::ProjectSettings(open));
    frames::signed_in(visit, member, section, &title, &settings)
}
