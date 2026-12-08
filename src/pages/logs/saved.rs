//! Saved searches: their list above the Logs, and the forms to save and delete one.

use axum::{
    Form,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;

use super::{asked::Asked, draw_list, page_of};
use crate::{
    pages::{
        App,
        failure::Failure,
        projects::{OpenProject, SavedId},
        redirect,
        visit::Visit,
    },
    people::{Member, Role},
    projects::NameError,
};

/// A name that was typed and not saved, with what is wrong with it.
pub struct Refused<'a> {
    pub name: &'a str,
    pub problem: &'a str,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Fields {
    name: String,
    /// The search that the page showed.
    #[serde(flatten)]
    asked: Asked,
}

impl Member {
    pub(super) fn saves_searches(&self) -> bool {
        self.role >= Role::Contributor
    }
}

pub async fn save(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    open: OpenProject,
    Form(fields): Form<Fields>,
) -> Result<Response, Failure> {
    save_for(&app, &visit, &member, Some(&open), &fields).await
}

pub async fn save_all(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    Form(fields): Form<Fields>,
) -> Result<Response, Failure> {
    save_for(&app, &visit, &member, None, &fields).await
}

async fn save_for(
    app: &App,
    visit: &Visit,
    member: &Member,
    open: Option<&OpenProject>,
    Fields { name, asked }: &Fields,
) -> Result<Response, Failure> {
    let asked = asked.first();
    let has_period = asked.period(app.logs.now()).is_ok();
    let Some(kept) = asked.kept().filter(|_| has_period) else {
        // The page says what is wrong, and does not offer to save it.
        return Ok(back(app, member, open, &asked));
    };
    let saved = Asked::from(&kept);
    let project = open.map(|open| &open.project);
    match app
        .logs
        .save(&member.organisation, project, name, kept)
        .await
    {
        Ok(()) => Ok(back(app, member, open, &saved)),
        Err(NameError::Problem(problem)) => {
            let refused = Some(Refused { name, problem });
            let page = draw_list(app, visit, member, open, &asked, refused).await?;
            Ok((StatusCode::UNPROCESSABLE_ENTITY, page).into_response())
        }
        Err(NameError::Storage(error)) => Err(error.into()),
    }
}

pub async fn delete(
    State(app): State<App>,
    member: Member,
    open: OpenProject,
    SavedId(saved): SavedId,
    Form(asked): Form<Asked>,
) -> Result<Response, Failure> {
    let project = Some(&open.project);
    let deleting = app.logs.delete_saved(&member.organisation, project, saved);
    deleting.await?;
    Ok(back(&app, &member, Some(&open), &asked))
}

pub async fn delete_all(
    State(app): State<App>,
    member: Member,
    SavedId(saved): SavedId,
    Form(asked): Form<Asked>,
) -> Result<Response, Failure> {
    let deleting = app.logs.delete_saved(&member.organisation, None, saved);
    deleting.await?;
    Ok(back(&app, &member, None, &asked))
}

/// To the Logs that `asked` finds.
fn back(app: &App, member: &Member, open: Option<&OpenProject>, asked: &Asked) -> Response {
    let address = asked.first().address(&page_of(open));
    redirect(&app.links.in_organisation(&member.organisation, &address))
}
