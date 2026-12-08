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

/// Where to go after signing in.
#[derive(Deserialize)]
pub struct Next {
    #[serde(default)]
    next: String,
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

pub async fn page(
    State(app): State<App>,
    visit: Visit,
    Query(next): Query<Next>,
) -> Result<Response, Failure> {
    if visit.session.is_some() {
        return Ok(redirect(&visit.link_back(&next.next)));
    }
    let fields = Fields {
        next: next.next,
        ..Fields::default()
    };
    draw(&app, &visit, &fields, false).await
}

pub async fn submit(
    State(app): State<App>,
    visit: Visit,
    Form(mut fields): Form<Fields>,
) -> Result<Response, Failure> {
    let password = std::mem::take(&mut fields.password);
    let signed_in = app.people.sign_in(&fields.email, password, &visit.token);
    let Some(token) = signed_in.await? else {
        return draw(&app, &visit, &fields, true).await;
    };
    let mut response = redirect(&visit.link_back(&fields.next));
    start_session(&app.links, &mut response, &token);
    Ok(response)
}

async fn draw(
    app: &App,
    visit: &Visit,
    typed: &Fields,
    was_wrong: bool,
) -> Result<Response, Failure> {
    let Some(organisation) = app.people.organisation().await? else {
        return Ok(redirect(&app.links.of_installation("/setup")));
    };
    let problem = was_wrong.then_some("Email or password is wrong.");
    let form = SignInForm {
        visit,
        next: &typed.next,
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
