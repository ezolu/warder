use askama::Template;
use axum::{
    Form,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use url::form_urlencoded;

use super::{
    App,
    failure::Failure,
    field::{Field, focus_on_problem},
    frames, redirect,
    visit::{Visit, end_session, start_session},
};
use crate::links::{Link, Links};

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Asked {
    /// Where to go after signing in.
    next: String,
    /// What has just happened, if it is [`RESET`] or [`LEFT`].
    after: String,
}

const RESET: &str = "reset";
const LEFT: &str = "left";

/// Why the page to sign in is shown.
#[derive(Clone, Copy, PartialEq)]
enum Why {
    Opened,
    PasswordReset,
    Left,
    WrongPassword,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Fields {
    next: String,
    email: String,
    password: String,
}

#[derive(Template)]
#[template(path = "sign_in.html")]
struct SignInForm<'a> {
    visit: &'a Visit,
    next: &'a str,
    after_reset: bool,
    after_leaving: bool,
    can_reset: bool,
    fields: [Field<'a>; 2],
}

/// The page to sign in, which leads on to `address`.
pub fn then(links: &Links, address: &str) -> Link {
    if address == "/" {
        return links.of_installation("/sign-in");
    }
    let next: String = form_urlencoded::byte_serialize(address.as_bytes()).collect();
    links.of_installation(&format!("/sign-in?next={next}"))
}

/// The page to sign in, for someone who has just set a new password.
pub fn after_reset(links: &Links) -> Link {
    links.of_installation(&format!("/sign-in?after={RESET}"))
}

/// The page to sign in, for someone who has just left their Organisation.
pub fn after_leaving(links: &Links) -> Link {
    links.of_installation(&format!("/sign-in?after={LEFT}"))
}

pub async fn page(
    State(app): State<App>,
    visit: Visit,
    Query(asked): Query<Asked>,
) -> Result<Response, Failure> {
    if visit.session.is_some() {
        return Ok(redirect(&visit.link_back(&asked.next)));
    }
    let why = match asked.after.as_str() {
        RESET => Why::PasswordReset,
        LEFT => Why::Left,
        _ => Why::Opened,
    };
    let fields = Fields {
        next: asked.next,
        ..Fields::default()
    };
    draw(&app, &visit, &fields, why).await
}

pub async fn submit(
    State(app): State<App>,
    visit: Visit,
    Form(mut fields): Form<Fields>,
) -> Result<Response, Failure> {
    let password = std::mem::take(&mut fields.password);
    let signed_in = app.people.sign_in(&fields.email, password, &visit.token);
    let Some(token) = signed_in.await? else {
        return draw(&app, &visit, &fields, Why::WrongPassword).await;
    };
    let mut response = redirect(&visit.link_back(&fields.next));
    start_session(&app.links, &mut response, &token);
    Ok(response)
}

async fn draw(app: &App, visit: &Visit, typed: &Fields, why: Why) -> Result<Response, Failure> {
    let Some(organisation) = app.people.organisation().await? else {
        return Ok(redirect(&app.links.of_installation("/setup")));
    };
    let was_wrong = why == Why::WrongPassword;
    let problem = was_wrong.then_some("Email or password is wrong.");
    let form = SignInForm {
        visit,
        next: &typed.next,
        after_reset: why == Why::PasswordReset,
        after_leaving: why == Why::Left,
        can_reset: app.mailer.is_some(),
        fields: focus_on_problem([
            Field::new("Email", "email", "email", "username").value(&typed.email),
            Field::new("Password", "password", "password", "current-password").problem(problem),
        ]),
    };
    let page = frames::split(visit, "Sign in", &organisation.name, &form)?;
    let status = if was_wrong {
        StatusCode::UNPROCESSABLE_ENTITY
    } else {
        StatusCode::OK
    };
    Ok((status, page).into_response())
}

pub async fn sign_out(State(app): State<App>, visit: Visit) -> Result<Response, Failure> {
    app.people.sign_out(&visit.token).await?;
    let mut response = redirect(&app.links.of_installation("/sign-in"));
    end_session(&app.links, &mut response);
    Ok(response)
}
