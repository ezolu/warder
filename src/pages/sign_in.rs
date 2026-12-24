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
    field::{Field, comfortable, focus_on_problem},
    frames, redirect, sign_in_code,
    visit::{Visit, end_session, replace_token, start_session},
};
use crate::{
    links::{Link, Links},
    people::SigningIn,
};

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Asked {
    /// Where to go after signing in.
    next: String,
    /// What has just happened, if it is [`RESET`], [`LEFT`] or [`AGAIN`].
    after: String,
}

const PAGE: &str = "/sign-in";

const RESET: &str = "reset";
const LEFT: &str = "left";
const AGAIN: &str = "again";

/// Why the page to sign in is shown.
#[derive(Clone, Copy, PartialEq)]
enum Why {
    Opened,
    PasswordReset,
    Left,
    /// The code for 2FA came too late.
    Again,
    WrongPassword,
    /// There were too many wrong passwords for the address, so this one was not looked at.
    TooManyWrong,
    /// Too many were signing in at once.
    Busy,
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
    is_again: bool,
    can_reset: bool,
    fields: [Field<'a>; 2],
}

/// The page to sign in, which leads on to `address`.
pub fn then(links: &Links, address: &str) -> Link {
    leading_to(links, PAGE, &[("next", address)])
}

/// The same, for someone who gave the password but not the code for 2FA in time.
pub fn again(links: &Links, address: &str) -> Link {
    leading_to(links, PAGE, &[("next", address), ("after", AGAIN)])
}

/// `page` with what is `asked` of it. What is empty is left out, and so is `/`, where everything leads anyway.
pub fn leading_to(links: &Links, page: &str, asked: &[(&str, &str)]) -> Link {
    let asked = asked
        .iter()
        .filter(|(_, value)| !matches!(*value, "" | "/"));
    let mut query = form_urlencoded::Serializer::new(String::new());
    let query = query.extend_pairs(asked).finish();
    if query.is_empty() {
        return links.of_installation(page);
    }
    links.of_installation(&format!("{page}?{query}"))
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
        AGAIN => Why::Again,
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
    match signed_in.await? {
        SigningIn::Wrong => draw(&app, &visit, &fields, Why::WrongPassword).await,
        SigningIn::TooManyWrong => draw(&app, &visit, &fields, Why::TooManyWrong).await,
        SigningIn::Busy => draw(&app, &visit, &fields, Why::Busy).await,
        SigningIn::SignedIn(token) => {
            let mut response = redirect(&visit.link_back(&fields.next));
            start_session(&app.links, &mut response, &token);
            Ok(response)
        }
        SigningIn::NeedsCode(token) => {
            let mut response = redirect(&sign_in_code::then(&app.links, &fields.next));
            replace_token(&app.links, &mut response, &token);
            Ok(response)
        }
    }
}

async fn draw(app: &App, visit: &Visit, typed: &Fields, why: Why) -> Result<Response, Failure> {
    // Where there are many Organisations, nobody signs in to one of them in particular.
    let intro = match app.links.holds_many() {
        true => "Warder".to_owned(),
        false => match app.people.organisation().await? {
            Some(organisation) => organisation.name,
            None => return Ok(redirect(&app.links.of_installation("/setup"))),
        },
    };
    let (problem, status) = match why {
        Why::WrongPassword => (
            Some("Email or password is wrong."),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        Why::TooManyWrong => (
            Some(
                "There were too many wrong passwords for this email address. Try again in a few minutes.",
            ),
            StatusCode::TOO_MANY_REQUESTS,
        ),
        Why::Busy => (
            Some("Many are signing in at once. Try again in a moment."),
            StatusCode::TOO_MANY_REQUESTS,
        ),
        _ => (None, StatusCode::OK),
    };
    let form = SignInForm {
        visit,
        next: &typed.next,
        after_reset: why == Why::PasswordReset,
        after_leaving: why == Why::Left,
        is_again: why == Why::Again,
        can_reset: app.mailer.is_some(),
        fields: focus_on_problem(comfortable([
            Field::new("Email", "email", "email", "username").value(&typed.email),
            Field::new("Password", "password", "password", "current-password").problem(problem),
        ])),
    };
    let page = frames::split(visit, "Sign in", &intro, &form)?;
    Ok((status, page).into_response())
}

/// What a form to sign out may carry.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct SigningOut {
    /// Where to go after signing in again, for someone who switches to another User.
    next: String,
}

pub async fn sign_out(
    State(app): State<App>,
    visit: Visit,
    Form(SigningOut { next }): Form<SigningOut>,
) -> Result<Response, Failure> {
    app.people.sign_out(&visit.token).await?;
    let mut response = redirect(&then(&app.links, &next));
    end_session(&app.links, &mut response);
    Ok(response)
}
