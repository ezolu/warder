//! The Account of whoever is signed in: their name, password and email address, and
//! their own place in the Organisation, which they can leave. How the address changes is in `address.rs`.

use askama::Template;
use axum::{
    Form,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;

use super::{
    App, date,
    failure::Failure,
    field::{Field, focus_on_problem},
    frames,
    members::PAGE as MEMBERS,
    redirect, sign_in,
    visit::{Visit, end_session, start_session},
};
use crate::{
    links::{Link, Links},
    people::{
        AccountError, AwaitedChange, Delivery, LONGEST_NAME, LeaveError, Member, SHORTEST_PASSWORD,
    },
};

/// The address of the page.
pub const PAGE: &str = "/account";

/// Where the form to leave is sent to. It is about the Organisation, and not about the User alone.
pub const LEAVE: &str = "/members/leave";

pub const WRONG_PASSWORD: &str = "This password is wrong.";

/// Where the form with the name is sent to.
pub const NAME: &str = "/account/name";

/// Where the form with the password is sent to.
pub const PASSWORD: &str = "/account/password";

/// Where the form with the email address is sent to.
pub const EMAIL: &str = "/account/email";

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Asked {
    /// What was just changed, such as `name`.
    changed: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct NewName {
    name: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct NewPassword {
    current_password: String,
    new_password: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Proof {
    password: String,
}

/// What the page shows beside what is stored: what was just done, or why it was not.
#[derive(Default)]
pub struct News<'a> {
    pub changed: &'a str,
    /// The name that was typed, and what is wrong with it.
    pub name: Option<(&'a str, &'static str)>,
    pub current_password: Option<&'static str>,
    pub new_password: Option<&'static str>,
    /// The email address that was typed, if nothing came of it.
    pub email: Option<&'a str>,
    pub email_problem: Option<&'static str>,
    pub password_to_move: Option<&'static str>,
    pub leaving: Option<&'static str>,
}

#[derive(Template)]
#[template(path = "account.html")]
struct Account<'a> {
    visit: &'a Visit,
    member: &'a Member,
    is_last_owner: bool,
    can_email: bool,
    awaited: Option<AwaitedChange>,
    news: News<'a>,
}

/// What the template uses.
impl Account<'_> {
    fn name(&self) -> [Field<'_>; 1] {
        let (value, problem) = match self.news.name {
            Some((typed, problem)) => (typed, Some(problem)),
            None => (self.member.user.name.as_str(), None),
        };
        focus_on_problem([Field::new("Your name", "name", "text", "name")
            .value(value)
            .longest(LONGEST_NAME)
            .problem(problem)])
    }

    fn passwords(&self) -> [Field<'_>; 2] {
        let current = "current_password";
        let new = "new_password";
        focus_on_problem([
            Field::new("Current password", current, "password", "current-password")
                .problem(self.news.current_password),
            Field::new("New password", new, "password", "new-password")
                .shortest(SHORTEST_PASSWORD)
                .help("At least 12 characters.")
                .problem(self.news.new_password),
        ])
    }

    fn address(&self) -> [Field<'_>; 2] {
        let password = Field::new("Your password", "password", "password", "current-password");
        focus_on_problem([
            Field::new("New email address", "email", "email", "email")
                .value(self.news.email.unwrap_or_default())
                .problem(self.news.email_problem),
            password
                .id("password-to-move")
                .problem(self.news.password_to_move),
        ])
    }

    fn proof_to_leave(&self) -> [Field<'_>; 1] {
        let field = Field::new("Your password", "password", "password", "current-password");
        focus_on_problem([field.id("password-to-leave").problem(self.news.leaving)])
    }
}

pub async fn page(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    Query(asked): Query<Asked>,
) -> Result<Response, Failure> {
    let news = News {
        changed: &asked.changed,
        ..News::default()
    };
    draw(&app, &visit, &member, news).await
}

pub async fn rename(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    Form(NewName { name }): Form<NewName>,
) -> Result<Response, Failure> {
    let problem = match app.people.rename(&member, &name).await {
        Ok(()) => return Ok(redirect(&after(&app.links, "name"))),
        Err(AccountError::Problem(problem)) => problem,
        Err(error) => return otherwise(&app, error),
    };
    let news = News {
        name: Some((&name, problem)),
        ..News::default()
    };
    refuse(&app, &visit, &member, news).await
}

pub async fn change_password(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    Form(typed): Form<NewPassword>,
) -> Result<Response, Failure> {
    let (current, new) = (typed.current_password, typed.new_password);
    let people = &app.people;
    let changing = people.change_password(&member, current, new, &visit.token);
    let mut news = News::default();
    match changing.await {
        Ok(token) => {
            let mut response = redirect(&after(&app.links, "password"));
            start_session(&app.links, &mut response, &token);
            return Ok(response);
        }
        Err(AccountError::Problem(problem)) => news.new_password = Some(problem),
        Err(AccountError::WrongPassword) => news.current_password = Some(WRONG_PASSWORD),
        Err(error) => return otherwise(&app, error),
    }
    refuse(&app, &visit, &member, news).await
}

pub async fn leave(
    State(app): State<App>,
    visit: Visit,
    member: Member,
    Form(Proof { password }): Form<Proof>,
) -> Result<Response, Failure> {
    match app.people.leave(&member, password).await {
        // Someone has just removed them, which comes to the same.
        Ok(()) | Err(LeaveError::Gone) => {
            let mut response = redirect(&sign_in::after_leaving(&app.links));
            end_session(&app.links, &mut response);
            Ok(response)
        }
        Err(LeaveError::WrongPassword) => {
            let news = News {
                leaving: Some(WRONG_PASSWORD),
                ..News::default()
            };
            refuse(&app, &visit, &member, news).await
        }
        // The page says it.
        Err(LeaveError::LastOwner) => {
            let page = draw(&app, &visit, &member, News::default()).await?;
            Ok((StatusCode::CONFLICT, page).into_response())
        }
        Err(LeaveError::Storage(error)) => Err(error.into()),
    }
}

/// The answer to an error that is about nothing in the form.
pub fn otherwise(app: &App, error: AccountError) -> Result<Response, Failure> {
    match error {
        AccountError::Storage(error) => Err(error.into()),
        // They were signed out with that, so this leads to the page to sign in.
        _ => Ok(redirect(&app.links.of_installation(PAGE))),
    }
}

/// The page, which says that `what` was changed.
pub fn after(links: &Links, what: &str) -> Link {
    links.of_installation(&format!("{PAGE}?changed={what}"))
}

/// The page, with what is wrong with something that was typed.
pub async fn refuse(
    app: &App,
    visit: &Visit,
    member: &Member,
    news: News<'_>,
) -> Result<Response, Failure> {
    let page = draw(app, visit, member, news).await?;
    Ok((StatusCode::UNPROCESSABLE_ENTITY, page).into_response())
}

async fn draw(
    app: &App,
    visit: &Visit,
    member: &Member,
    news: News<'_>,
) -> Result<Response, Failure> {
    let can_email = app.mailer.is_some();
    let awaited = if can_email {
        app.people.awaited_address_change(member).await?
    } else {
        None
    };
    let middle = Account {
        visit,
        member,
        is_last_owner: app.people.is_last_owner(member).await?,
        can_email,
        awaited,
        news,
    };
    frames::signed_in(visit, member, None, "Account", &middle)
}
