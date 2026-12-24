//! Setting a new password without the old one: the page to ask for a link by email, and the page that
//! such a link leads to, whoever made it.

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
    field::{Field, comfortable, focus_on_problem},
    frames, redirect, sign_in,
    visit::{Visit, start_session},
};
use crate::{
    links::{Link, Links},
    mailer::{Email, Of},
    people::{
        People, Purpose, SHORTEST_PASSWORD, SetPasswordError, Token, email_problem, normal_email,
    },
};

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Asked {
    email: String,
}

/// The page to ask for a link.
#[derive(Template)]
#[template(path = "forgot_password.html")]
struct ForgotForm<'a> {
    visit: &'a Visit,
    /// `None` if Warder cannot send email.
    fields: Option<[Field<'a>; 1]>,
}

#[derive(Template)]
#[template(path = "link_sent.html")]
struct LinkSent<'a> {
    visit: &'a Visit,
}

pub async fn forgot(State(app): State<App>, visit: Visit) -> Result<Response, Failure> {
    draw_forgot(&app, &visit, "", None)
}

/// Emails a link to the User with the address, if there is one. The answer is the same if there is none,
/// and takes as long: whether there is one is only looked up after it.
pub async fn send_link(
    State(app): State<App>,
    visit: Visit,
    Form(asked): Form<Asked>,
) -> Result<Response, Failure> {
    let Some(mailer) = &app.mailer else {
        return draw_forgot(&app, &visit, "", None);
    };
    let email = normal_email(&asked.email);
    if let Some(problem) = email_problem(&email) {
        let page = draw_forgot(&app, &visit, &asked.email, Some(problem))?;
        return Ok((StatusCode::UNPROCESSABLE_ENTITY, page).into_response());
    }
    let intro = format!(
        "If {email} has a sign-in here, a link is on its way. It works once, for one hour."
    );
    mailer.send(
        Of::User,
        write_reset(app.people.clone(), app.links.clone(), email),
    );
    frames::split(
        &visit,
        "Check your email",
        &intro,
        &LinkSent { visit: &visit },
    )
}

/// Makes a link for the User with the address `to`, and the email that brings it.
async fn write_reset(people: People, links: Links, to: String) -> Option<Email> {
    let token = match people.create_password_link(&to, Purpose::Reset).await {
        Ok(token) => token?,
        Err(error) => {
            tracing::error!(%error, "a link to reset a password was not made");
            return None;
        }
    };
    let warder = links.with_origin(&links.of_installation("/"));
    let link = links.with_origin(&links.set_password(&token));
    let text = format!(
        "Someone asked to reset the password of {to} for Warder at {warder}\n\n\
        Open this link within one hour to set a new password. It works once.\n\n\
        {link}\n\n\
        If it was not you, ignore this email. Your password stays as it is.\n"
    );
    let subject = "Reset your Warder password".to_owned();
    Some(Email { to, subject, text })
}

fn draw_forgot(
    app: &App,
    visit: &Visit,
    typed: &str,
    problem: Option<&'static str>,
) -> Result<Response, Failure> {
    let can_send = app.mailer.is_some();
    let field = Field::new("Email", "email", "email", "username").value(typed);
    let fields = can_send.then(|| focus_on_problem(comfortable([field.problem(problem)])));
    let intro = if can_send {
        "Warder emails you a link to set a new one."
    } else {
        "This server cannot send email."
    };
    let form = ForgotForm { visit, fields };
    frames::split(visit, "Reset your password", intro, &form)
}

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
        Ok(None) => Ok(redirect(&sign_in::after_reset(&app.links))),
        Ok(Some(token)) => {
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
    let found = app.people.password_link(link).await?;
    let found = found.ok_or(Failure::LinkEnded)?;
    let fields = focus_on_problem(comfortable([Field::new(
        "New password",
        "password",
        "password",
        "new-password",
    )
    .shortest(SHORTEST_PASSWORD)
    .help("At least 12 characters.")
    .problem(problem)]));
    let form = PasswordForm {
        visit,
        address: visit.links.set_password(link),
        fields,
    };
    let effect = match found.purpose {
        Purpose::Recovery if found.uses_2fa => {
            "This signs you in here, and out everywhere else. It also turns off your 2FA."
        }
        Purpose::Recovery => "This signs you in here, and out everywhere else.",
        Purpose::Reset => "This signs you out everywhere.",
    };
    let intro = format!("For {}. {effect}", found.email);
    frames::split(visit, "Set a new password", &intro, &form)
}
