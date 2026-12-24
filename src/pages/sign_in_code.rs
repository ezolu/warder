//! The second step of signing in, for whoever uses 2FA: a code from their app, or a recovery code.

use askama::Template;
use axum::{
    Form,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;

use super::{
    App,
    failure::Failure,
    field::{Field, comfortable, focus_on_problem},
    frames, redirect, sign_in,
    visit::{Area, Visit, start_session},
};
use crate::{
    links::{Link, Links},
    people::{CodeError, Unproved},
};

pub const PAGE: &str = "/sign-in/code";

/// Asks for a recovery code. Either kind is taken, whichever was asked for.
const RECOVERY: &str = "recovery";

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Fields {
    /// Where to go after signing in.
    next: String,
    /// [`RECOVERY`], or else the app.
    with: String,
    code: String,
}

#[derive(Template)]
#[template(path = "two_factor/sign_in.html")]
struct CodeForm<'a> {
    visit: &'a Visit,
    next: &'a str,
    with: &'a str,
    other_way: Link,
    fields: [Field<'a>; 1],
}

/// The page, which leads on to `next`.
pub fn then(links: &Links, next: &str) -> Link {
    sign_in::leading_to(links, PAGE, &[("next", next)])
}

pub async fn page(
    State(app): State<App>,
    visit: Visit,
    Query(asked): Query<Fields>,
) -> Result<Response, Failure> {
    if visit.session.is_some() {
        return Ok(redirect(&visit.link_back(&asked.next)));
    }
    if !app.people.awaits_code(&visit.token) {
        return Ok(redirect(&sign_in::then(&app.links, &asked.next)));
    }
    draw(&visit, &asked, None)
}

pub async fn submit(
    State(app): State<App>,
    visit: Visit,
    Form(typed): Form<Fields>,
) -> Result<Response, Failure> {
    let signing_in = app.people.sign_in_with_code(&typed.code, &visit.token);
    match signing_in.await {
        Ok(token) => {
            let mut response = redirect(&visit.link_back(&typed.next));
            start_session(&app.links, &mut response, &token);
            Ok(response)
        }
        Err(CodeError::Unproved(why)) => {
            let page = draw(&visit, &typed, Some(why))?;
            Ok((StatusCode::UNPROCESSABLE_ENTITY, page).into_response())
        }
        Err(CodeError::Ended) => Ok(redirect(&sign_in::again(&app.links, &typed.next))),
        Err(CodeError::Storage(error)) => Err(error.into()),
    }
}

fn draw(visit: &Visit, asked: &Fields, problem: Option<Unproved>) -> Result<Response, Failure> {
    let with_recovery = asked.with == RECOVERY;
    let (title, intro, field, other) = if with_recovery {
        let field = Field::new("Recovery code", "code", "text", "off");
        let intro = "One of the ten you saved. Each works once.";
        ("Use a recovery code", intro, field, "")
    } else {
        let field = Field::new("2FA code", "code", "text", "one-time-code").number();
        let intro = "From your authenticator app.";
        ("Enter your 2FA code", intro, field, RECOVERY)
    };
    let other_way = [("next", asked.next.as_str()), ("with", other)];
    let form = CodeForm {
        visit,
        next: &asked.next,
        with: if with_recovery { RECOVERY } else { "" },
        other_way: sign_in::leading_to(&visit.links, PAGE, &other_way),
        fields: focus_on_problem(comfortable([field
            .focused()
            .problem(problem.map(Unproved::explained))])),
    };
    frames::split(visit, title, intro, &form)
}
