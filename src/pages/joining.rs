//! The page that the link of an Invitation leads to, where someone joins with their name and a password.

use askama::Template;
use axum::{
    Form,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use jiff::Timestamp;
use serde::Deserialize;

use super::{
    App, date,
    failure::Failure,
    field::{Field, focus_on_problem},
    frames, redirect,
    visit::{Visit, start_session},
};
use crate::{
    links::Link,
    people::{JoinError, JoinProblems, LONGEST_NAME, SHORTEST_PASSWORD, Token},
};

/// The form also shows the address, but the Invitation says which it is.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Fields {
    name: String,
    password: String,
}

#[derive(Template)]
#[template(path = "join.html")]
struct JoinForm<'a> {
    visit: &'a Visit,
    address: Link,
    organisation: &'a str,
    expires_at: Timestamp,
    fields: [Field<'a>; 3],
}

pub async fn page(
    State(app): State<App>,
    visit: Visit,
    Path(link): Path<String>,
) -> Result<Response, Failure> {
    let link = Token::parse(&link).ok_or(Failure::InvitationEnded)?;
    draw(&app, &visit, &link, "", JoinProblems::default()).await
}

pub async fn submit(
    State(app): State<App>,
    visit: Visit,
    Path(link): Path<String>,
    Form(Fields { name, password }): Form<Fields>,
) -> Result<Response, Failure> {
    let link = Token::parse(&link).ok_or(Failure::InvitationEnded)?;
    match app.people.join(&link, &name, password, &visit.token).await {
        Ok(token) => {
            let mut response = redirect(&app.links.of_installation("/"));
            start_session(&app.links, &mut response, &token);
            Ok(response)
        }
        Err(JoinError::Problems(problems)) => {
            let page = draw(&app, &visit, &link, &name, problems).await?;
            Ok((StatusCode::UNPROCESSABLE_ENTITY, page).into_response())
        }
        Err(JoinError::Ended) => Err(Failure::InvitationEnded),
        Err(JoinError::Storage(error)) => Err(error.into()),
    }
}

async fn draw(
    app: &App,
    visit: &Visit,
    link: &Token,
    name: &str,
    problems: JoinProblems,
) -> Result<Response, Failure> {
    let offer = app.people.offer(link).await?;
    let offer = offer.ok_or(Failure::InvitationEnded)?;
    let fields = focus_on_problem([
        Field::new("Email", "email", "email", "username")
            .value(&offer.email)
            .fixed(),
        Field::new("Your name", "name", "text", "name")
            .value(name)
            .longest(LONGEST_NAME)
            .problem(problems.name),
        Field::new("Password", "password", "password", "new-password")
            .shortest(SHORTEST_PASSWORD)
            .help("At least 12 characters.")
            .problem(problems.password),
    ]);
    let form = JoinForm {
        visit,
        address: visit.links.join(link),
        organisation: &offer.organisation,
        expires_at: offer.expires_at,
        fields,
    };
    let title = format!("Join {}", offer.organisation);
    let intro = format!(
        "{} invited you as {}. {}",
        offer.inviter,
        offer.role.with_article(),
        offer.role.explained()
    );
    frames::split(visit, &title, &intro, &form)
}
