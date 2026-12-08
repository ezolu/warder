//! The Account of whoever is signed in: their own place in the Organisation, which they can leave.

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
    field::{Field, focus_on_problem},
    frames,
    members::PAGE as MEMBERS,
    redirect, sign_in,
    visit::{Visit, end_session},
};
use crate::people::{LeaveError, Member};

/// The address of the page.
pub const PAGE: &str = "/account";

/// Where the form to leave is sent to. It is about the Organisation, and not about the User alone.
pub const LEAVE: &str = "/members/leave";

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Proof {
    password: String,
}

#[derive(Template)]
#[template(path = "account.html")]
struct Account<'a> {
    visit: &'a Visit,
    member: &'a Member,
    is_last_owner: bool,
    problem: Option<&'static str>,
}

/// What the template uses.
impl Account<'_> {
    fn proof(&self) -> [Field<'_>; 1] {
        let field = Field::new("Your password", "password", "password", "current-password");
        focus_on_problem([field.problem(self.problem)])
    }
}

pub async fn page(
    State(app): State<App>,
    visit: Visit,
    member: Member,
) -> Result<Response, Failure> {
    draw(&app, &visit, &member, None).await
}

pub async fn leave(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    Form(Proof { password }): Form<Proof>,
) -> Result<Response, Failure> {
    let (status, problem) = match app.people.leave(&member, password).await {
        Ok(()) => {
            let mut response = redirect(&sign_in::after_leaving(&app.links));
            end_session(&app.links, &mut response);
            return Ok(response);
        }
        Err(LeaveError::WrongPassword) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Some("This password is wrong."),
        ),
        // The page says it.
        Err(LeaveError::LastOwner) => (StatusCode::CONFLICT, None),
        Err(LeaveError::Storage(error)) => return Err(error.into()),
    };
    let page = draw(&app, &visit, &member, problem).await?;
    Ok((status, page).into_response())
}

async fn draw(
    app: &App,
    visit: &Visit,
    member: &Member,
    problem: Option<&'static str>,
) -> Result<Response, Failure> {
    let middle = Account {
        visit,
        member,
        is_last_owner: app.people.is_last_owner(member).await?,
        problem,
    };
    frames::signed_in(visit, member, None, "Account", &middle)
}
