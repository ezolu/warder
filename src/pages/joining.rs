//! The page that the link of an Invitation leads to, where someone joins with their name and a password. Someone who has
//! a User already, as where there are many Organisations, signs in with it instead, and joins with a button.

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
    field::{Field, comfortable, focus_on_problem},
    frames, redirect, sign_in,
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
    /// Empty for someone who has a User already.
    fields: Vec<Field<'a>>,
    /// For someone who has a User already: whether they are signed in with it, and where they would sign in.
    with_user: Option<WithUser<'a>>,
}

struct WithUser<'a> {
    email: &'a str,
    /// The address of whoever else is signed in, if anyone.
    signed_in_as: Option<&'a str>,
    is_signed_in: bool,
    sign_in: Link,
    /// The address of the page, to come back to after switching to that User.
    here: String,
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
    let offer = app.people.offer(&link).await?;
    let offer = offer.ok_or(Failure::InvitationEnded)?;
    if offer.has_user {
        let user = visit.session.as_ref().map(|it| &it.user);
        let Some(user) = user.filter(|it| it.email == offer.email) else {
            return Ok(redirect(&sign_in::then(&app.links, &here(&link))));
        };
        return match app.people.join_as(&link, user).await {
            Ok(organisation) => Ok(app.redirect_in(&organisation, "/")),
            Err(JoinError::Ended) => Err(Failure::InvitationEnded),
            Err(JoinError::Storage(error)) => Err(error.into()),
            // It was another User's meanwhile; the page says what to do.
            Err(_) => draw(&app, &visit, &link, "", JoinProblems::default()).await,
        };
    }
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
        // Someone has made a User with the address meanwhile.
        Err(JoinError::HasUser | JoinError::OtherUser) => {
            draw(&app, &visit, &link, "", JoinProblems::default()).await
        }
        Err(JoinError::Storage(error)) => Err(error.into()),
    }
}

/// The address of the page, as the page to sign in leads back to it.
fn here(link: &Token) -> String {
    format!("/invitations/{}", link.secret())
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
    let address = visit.links.join(link);
    let with_user = offer.has_user.then(|| {
        let signed_in_as = visit.session.as_ref().map(|it| it.user.email.as_str());
        WithUser {
            email: &offer.email,
            signed_in_as: signed_in_as.filter(|it| *it != offer.email),
            is_signed_in: signed_in_as == Some(offer.email.as_str()),
            sign_in: sign_in::then(&visit.links, &here(link)),
            here: here(link),
        }
    });
    let fields = match with_user {
        Some(_) => Vec::new(),
        None => focus_on_problem(comfortable(vec![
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
        ])),
    };
    let form = JoinForm {
        visit,
        address,
        organisation: &offer.organisation,
        expires_at: offer.expires_at,
        fields,
        with_user,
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
