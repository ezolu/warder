//! First-run setup: one page that makes the Organisation and its first Owner, and then closes.

use askama::Template;
use axum::{
    Form,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;

use super::{
    App,
    failure::Failure,
    field::{Field, of_sign_in},
    frames, redirect,
    visit::{Visit, start_session},
};
use crate::people::{LONGEST_NAME, SHORTEST_PASSWORD, Setup, SetupError, SetupProblems};

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Fields {
    setup_code: String,
    organisation: String,
    name: String,
    email: String,
    password: String,
}

#[derive(Template)]
#[template(path = "setup.html")]
struct SetupForm<'a> {
    visit: &'a Visit,
    fields: [Field<'a>; 5],
}

pub async fn page(State(app): State<App>, visit: Visit) -> Result<Response, Failure> {
    // An Extension creates the Organisations where there are many (ADR 0019).
    if app.links.holds_many() {
        return Err(Failure::NotFound);
    }
    if app.people.organisation().await?.is_some() {
        return Ok(redirect(&app.links.of_installation("/")));
    }
    draw(&visit, &Fields::default(), SetupProblems::default())
}

pub async fn submit(
    State(app): State<App>,
    visit: Visit,
    Form(fields): Form<Fields>,
) -> Result<Response, Failure> {
    if app.links.holds_many() {
        return Err(Failure::NotFound);
    }
    let setup = Setup {
        code: fields.setup_code.clone(),
        organisation: fields.organisation.clone(),
        name: fields.name.clone(),
        email: fields.email.clone(),
        password: fields.password.clone(),
    };
    match app.people.set_up(setup, &visit.token).await {
        Ok(token) => {
            let mut response = redirect(&app.links.of_installation("/"));
            start_session(&app.links, &mut response, &token);
            Ok(response)
        }
        Err(SetupError::Problems(problems)) => {
            let page = draw(&visit, &fields, problems)?;
            Ok((StatusCode::UNPROCESSABLE_ENTITY, page).into_response())
        }
        Err(SetupError::Closed) => Err(Failure::SetupClosed),
        Err(SetupError::Storage(error)) => Err(error.into()),
    }
}

fn draw(visit: &Visit, typed: &Fields, problems: SetupProblems) -> Result<Response, Failure> {
    let fields = of_sign_in([
        Field::new("Setup code", "setup_code", "text", "off")
            .value(&typed.setup_code)
            .help(
                "To see it, run “sudo warder setup-code” on the server, or “warder setup-code” in its container.",
            )
            .problem(problems.code),
        Field::new("Organisation name", "organisation", "text", "organization")
            .value(&typed.organisation)
            .longest(LONGEST_NAME)
            .help("Your Members will see it.")
            .problem(problems.organisation),
        Field::new("Your name", "name", "text", "name")
            .value(&typed.name)
            .longest(LONGEST_NAME)
            .problem(problems.name),
        Field::new("Email", "email", "email", "username")
            .value(&typed.email)
            .problem(problems.email),
        Field::new("Password", "password", "password", "new-password")
            .shortest(SHORTEST_PASSWORD)
            .help("At least 12 characters.")
            .problem(problems.password),
    ]);
    let form = SetupForm { visit, fields };
    let intro = "Name your Organisation and create its first Owner.";
    frames::split(visit, "Set up Warder", intro, &form)
}
