//! The page that a link to set a new password leads to.

use askama::Template;
use axum::{
    Form,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;

use super::{
    App,
    failure::Failure,
    field::{Field, focus_on_problem},
    frames, redirect,
    visit::{Visit, start_session},
};
use crate::{
    links::Link,
    people::{SHORTEST_PASSWORD, SetPasswordError, Token},
};

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Fields {
    password: String,
}

#[derive(Template)]
#[template(path = "password.html")]
struct PasswordForm<'a> {
    visit: &'a Visit,
    address: Link,
    fields: [Field<'a>; 1],
}

pub async fn page(
    State(app): State<App>,
    visit: Visit,
    Path(link): Path<String>,
) -> Result<Response, Failure> {
    let link = Token::parse(&link).ok_or(Failure::LinkEnded)?;
    draw(&app, &visit, &link, None).await
}

pub async fn submit(
    State(app): State<App>,
    visit: Visit,
    Path(link): Path<String>,
    Form(fields): Form<Fields>,
) -> Result<Response, Failure> {
    let link = Token::parse(&link).ok_or(Failure::LinkEnded)?;
    let set = app
        .people
        .set_password(&link, fields.password, &visit.token);
    match set.await {
        Ok(token) => {
            let mut response = redirect(&app.links.of_installation("/"));
            start_session(&app.links, &mut response, &token);
            Ok(response)
        }
        Err(SetPasswordError::Problem(problem)) => {
            let page = draw(&app, &visit, &link, Some(problem)).await?;
            Ok((StatusCode::UNPROCESSABLE_ENTITY, page).into_response())
        }
        Err(SetPasswordError::LinkEnded) => Err(Failure::LinkEnded),
        Err(SetPasswordError::Storage(error)) => Err(error.into()),
    }
}

async fn draw(
    app: &App,
    visit: &Visit,
    link: &Token,
    problem: Option<&'static str>,
) -> Result<Response, Failure> {
    let email = app.people.password_link(link).await?;
    let email = email.ok_or(Failure::LinkEnded)?;
    let fields =
        focus_on_problem([
            Field::new("New password", "password", "password", "new-password")
                .shortest(SHORTEST_PASSWORD)
                .help("At least 12 characters.")
                .problem(problem),
        ]);
    let form = PasswordForm {
        visit,
        address: visit.links.set_password(link),
        fields,
    };
    let intro = format!("For {email}. This signs you in here, and out everywhere else.");
    frames::split(visit, "Set a new password", &intro, &form)
}
