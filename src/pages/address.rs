//! How a User changes their email address: asking for it on their Account, and the page that the link in the email
//! leads to.

use askama::Template;
use axum::{
    Form,
    extract::{Path, State},
    response::Response,
};
use serde::Deserialize;

use super::{
    App,
    account::{self, Asking, News, PAGE as ACCOUNT},
    failure::Failure,
    frames, redirect,
    visit::Visit,
    wait_to_see,
};
use crate::{
    links::{Link, Links},
    mailer::{Email, Of},
    people::{AccountError, AddressChange, MoveError, People, Token, Typed, User},
};

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Fields {
    email: String,
    password: String,
    code: String,
}

#[derive(Template)]
#[template(path = "address.html")]
struct Confirm<'a> {
    visit: &'a Visit,
    address: Link,
    change: &'a AddressChange,
}

/// Emails a link to the new address. The answer is the same whether another User has that or not, and takes as long:
/// there is an email either way, and which one it is is only looked up when it is written.
pub async fn ask(
    State(app): State<App>,
    visit: Visit,
    user: User,
    Form(typed): Form<Fields>,
) -> Result<Response, Failure> {
    let Some(mailer) = app.mailer.on() else {
        // The page says why.
        return Ok(redirect(&app.links.of_installation(ACCOUNT)));
    };
    let Fields {
        email,
        password,
        code,
    } = typed;
    let mut news = News {
        email: Some(&email),
        ..News::default()
    };
    let typed = Typed { password, code };
    match app.people.ask_to_move(&user, &email, typed).await {
        Ok((token, mut being_sent)) => {
            let settled = being_sent.settled();
            let people = app.people.clone();
            let writing = write_confirmation(people.clone(), app.links.clone(), token);
            // Dropped without running if the email is not sent, and `being_sent` with it.
            let sent = async move { people.address_change_was_sent(being_sent).await };
            mailer.send_then(Of::User, writing, sent);
            wait_to_see(&app, settled).await;
            return Ok(redirect(&app.links.of_installation(ACCOUNT)));
        }
        Err(AccountError::Problem(problem)) => news.email_problem = Some(problem),
        Err(AccountError::Unproved(why)) => news.unproved = Some((Asking::Address, why)),
        Err(error) => return account::otherwise(&app, error),
    }
    account::refuse(&app, &visit, &user, news).await
}

/// The email to the new address, unless the link has ended while it waited. It may go to a stranger, so it has nothing
/// in it that the User can choose freely, such as their name.
async fn write_confirmation(people: People, links: Links, token: Token) -> Option<Email> {
    let change = match people.address_change(&token, None).await {
        Ok(change) => change?,
        Err(error) => {
            tracing::error!(%error, "a change of address could not be read, so no link was sent");
            return None;
        }
    };
    let AddressChange {
        from, to, is_taken, ..
    } = change;
    let warder = links.with_origin(&links.of_installation("/"));
    let asked = format!("{from} asked to sign in with {to} instead, to Warder at {warder}");
    let (subject, text) = if is_taken {
        let text = format!(
            "{asked}\n\n\
            Nothing was changed, because {to} has a sign-in there already.\n\n\
            If it was you, sign in with {to}, or choose another address. If it was not you, ignore \
            this email.\n"
        );
        ("This address has a Warder sign-in already", text)
    } else {
        let link = links.with_origin(&links.change_address(&token));
        let text = format!(
            "{asked}\n\n\
            Open this link within one hour to confirm it, signed in as {from}. It works once.\n\n\
            {link}\n\n\
            If it was not you, ignore this email. Nothing changes then.\n"
        );
        ("Confirm your new address for Warder", text)
    };
    let subject = subject.to_owned();
    Some(Email { to, subject, text })
}

pub async fn page(
    State(app): State<App>,
    visit: Visit,
    user: User,
    Path(link): Path<String>,
) -> Result<Response, Failure> {
    let link = Token::parse(&link).ok_or(Failure::AddressLinkEnded)?;
    let change = app.people.address_change(&link, Some(&user)).await?;
    let change = change.ok_or(Failure::AddressLinkEnded)?;
    if !app.mailer.is_on() {
        return Err(Failure::AddressLinkEnded);
    }
    if change.is_taken {
        return Err(Failure::AddressTaken);
    }
    let middle = Confirm {
        visit: &visit,
        address: app.links.change_address(&link),
        change: &change,
    };
    frames::of_user(&visit, &user, "Change your address", &middle)
}

pub async fn submit(
    State(app): State<App>,
    user: User,
    Path(link): Path<String>,
) -> Result<Response, Failure> {
    let link = Token::parse(&link).ok_or(Failure::AddressLinkEnded)?;
    // Without one, the old address could not be told.
    let mailer = app.mailer.on().cloned().ok_or(Failure::AddressLinkEnded)?;
    let links = app.links.clone();
    let tell = move |change: &AddressChange| {
        let notice = write_notice(&links, change);
        mailer.send(Of::User, async { Some(notice) });
    };
    match app.people.move_address(&link, &user, tell).await {
        Ok(()) => Ok(redirect(&account::after(&app.links, "email"))),
        Err(MoveError::Ended) => Err(Failure::AddressLinkEnded),
        Err(MoveError::Taken) => Err(Failure::AddressTaken),
        Err(MoveError::Storage(error)) => Err(error.into()),
    }
}

/// The email that tells the old address. It names the new one, because that is what `warder recover` needs.
fn write_notice(links: &Links, AddressChange { from, to, .. }: &AddressChange) -> Email {
    let warder = links.with_origin(&links.of_installation("/"));
    let text = format!(
        "The sign-in of {from} to Warder at {warder}\n\
        now has the address {to}\n\n\
        {from} does not work there any more, neither to sign in nor to reset the password.\n\n\
        If it was not you, tell an Owner of your Organisation at once, or whoever runs the server.\n"
    );
    Email {
        to: from.clone(),
        subject: "Your address for Warder was changed".to_owned(),
        text,
    }
}
