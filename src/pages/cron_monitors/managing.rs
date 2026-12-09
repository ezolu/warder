//! What Owners and Admins do with Cron Monitors.

use askama::Template;
use axum::{
    Form,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;

use super::{
    Asked, PAGE, Refused, draw,
    fields::{CRONTAB, Fields, INTERVAL, Input, Problem, Typed, Wanted},
    just_deleted, runs_in,
};
use crate::{
    cron_monitors::Edited,
    links::Link,
    pages::{
        App,
        failure::Failure,
        frames::{self, Section},
        projects::{CronMonitorId, OpenProject},
        redirect,
        visit::Visit,
    },
    people::Member,
    projects::Project,
};

#[derive(Template)]
#[template(path = "cron_monitors/new.html")]
struct New<'a> {
    visit: &'a Visit,
    member: &'a Member,
    project: &'a Project,
    fields: Fields,
}

/// What the template uses.
impl New<'_> {
    fn to(&self, address: &str) -> Link {
        let address = self.project.address(address);
        let links = &self.visit.links;
        links.in_organisation(&self.member.organisation, &address)
    }
}

pub async fn form(visit: Visit, member: Member, open: OpenProject) -> Result<Response, Failure> {
    draw_form(&visit, &member, &open, Typed::defaults(), Vec::new())
}

fn draw_form(
    visit: &Visit,
    member: &Member,
    open: &OpenProject,
    typed: Typed,
    problems: Vec<Problem>,
) -> Result<Response, Failure> {
    let middle = New {
        visit,
        member,
        project: &open.project,
        fields: Fields::new(typed, problems),
    };
    let section = Some(Section::ProjectCronMonitors(open));
    frames::signed_in(visit, member, section, "New Cron Monitor", &middle)
}

pub async fn create(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
    Form(typed): Form<Typed>,
) -> Result<Response, Failure> {
    let typed = typed.or(Typed::defaults());
    let refuse = |typed, problems| {
        let page = draw_form(&visit, &member, &open, typed, problems)?;
        Ok((StatusCode::UNPROCESSABLE_ENTITY, page).into_response())
    };
    let wanted = match typed.read() {
        Ok(wanted) => wanted,
        Err(problems) => return refuse(typed, problems),
    };
    let created = match (wanted.slug, wanted.name, wanted.settings.schedule.clone()) {
        (Some(slug), Some(name), Some(schedule)) => {
            let others = wanted.settings;
            let cron_monitors = &app.cron_monitors;
            let creating = cron_monitors.create(&open.project, slug, name, schedule, others);
            creating.await?
        }
        // The defaults have them all.
        _ => return Err(Failure::NotFound),
    };
    match created {
        Some(id) => {
            let address = open.project.address(&format!("{PAGE}/{id}"));
            let page = app.links.in_organisation(&member.organisation, &address);
            Ok(redirect(&page))
        }
        None => {
            let problem = "This Project already has a Cron Monitor with this slug.";
            refuse(typed, vec![(Input::Slug, problem.to_owned())])
        }
    }
}

/// Which Environment the page showed with the form. Empty if there is none.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Shown {
    environment: String,
}

/// What a form for a setting sends.
#[derive(Deserialize)]
pub struct Change {
    #[serde(flatten)]
    shown: Shown,
    #[serde(flatten)]
    typed: Typed,
}

pub async fn edit(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
    CronMonitorId(id): CronMonitorId,
    Form(Change { shown, typed }): Form<Change>,
) -> Result<Response, Failure> {
    let (status, refused) = match typed.read() {
        Ok(Wanted { name, settings, .. }) => {
            let editing = app.cron_monitors.edit(&open.project, id, name, settings);
            match editing.await? {
                Edited::Saved => return Ok(back(&app, &member, &open, id, &shown)),
                Edited::Gone => return Err(Failure::NotFound),
                Edited::SetByCode => (StatusCode::CONFLICT, Refused::SetByCode),
            }
        }
        Err(problems) => {
            let refused = Refused::Typed(Box::new(typed), problems);
            (StatusCode::UNPROCESSABLE_ENTITY, refused)
        }
    };
    let asked = Asked::about(&shown.environment);
    let page = draw(&app, &visit, &member, &open, id, &asked, Some(refused)).await?;
    Ok((status, page).into_response())
}

pub async fn stop(
    State(app): State<App>,
    member: Member,
    open: OpenProject,
    CronMonitorId(id): CronMonitorId,
    Form(shown): Form<Shown>,
) -> Result<Response, Failure> {
    let environment = shown.environment.clone();
    let stopping = app
        .cron_monitors
        .stop(&open.project, id, environment, &member);
    match stopping.await? {
        true => Ok(back(&app, &member, &open, id, &shown)),
        false => Err(Failure::NotFound),
    }
}

pub async fn delete(
    State(app): State<App>,
    member: Member,
    open: OpenProject,
    CronMonitorId(id): CronMonitorId,
) -> Result<Response, Failure> {
    if !app.cron_monitors.delete(&open.project, id, &member).await? {
        return Err(Failure::NotFound);
    }
    let list = open.project.address(&just_deleted(id));
    Ok(redirect(
        &app.links.in_organisation(&member.organisation, &list),
    ))
}

/// Leads to the page of the Cron Monitor with the id `id`, with the same Environment.
fn back(app: &App, member: &Member, open: &OpenProject, id: i64, shown: &Shown) -> Response {
    let address = open.project.address(&runs_in(id, &shown.environment, ""));
    redirect(&app.links.in_organisation(&member.organisation, &address))
}
