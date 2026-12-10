//! The pages behind the links in emails to an address that is no Member's, where there are many Organisations (ADR 0023):
//! to confirm that it may get an Organisation's Notifications, and to stop them and allow them again. They need no
//! sign-in, and opening one changes nothing, as mail scanners open links: only their buttons do.

use askama::Template;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};

use super::{App, failure::Failure, frames, visit::Visit};
use crate::{
    links::Link,
    notifications::recipients::{Reader, StopToken},
    people::Token,
};

/// What a page says.
#[derive(Clone, Copy, PartialEq)]
enum View {
    /// Whether the address may get the Notifications.
    Asking,
    Confirmed,
    /// Its reader stopped the emails before.
    StoppedBefore,
    /// Whether to stop the emails.
    StopAsking,
    /// They were just stopped.
    Stopped,
    Allowed,
    /// The link does not work.
    Ended,
}

#[derive(Template)]
#[template(path = "emails.html")]
struct Middle<'a> {
    visit: &'a Visit,
    view: View,
    reader: Option<&'a Reader>,
    /// Where the button to confirm sends its form.
    confirm: Option<Link>,
}

impl Middle<'_> {
    fn stop(&self) -> Option<Link> {
        let reader = self.reader?;
        Some(self.visit.links.stop_emails(reader.stop.secret()))
    }

    fn allow(&self) -> Option<Link> {
        let reader = self.reader?;
        Some(self.visit.links.allow_emails(reader.stop.secret()))
    }
}

fn draw(
    visit: &Visit,
    view: View,
    reader: Option<&Reader>,
    confirm: Option<Link>,
) -> Result<Response, Failure> {
    let organisation = reader.map_or("", |it| it.organisation.as_str());
    let title = match view {
        View::Asking => format!("Get Notifications from {organisation}?"),
        View::Confirmed => "You’re confirmed".to_owned(),
        View::StoppedBefore => "You stopped these emails".to_owned(),
        View::StopAsking => format!("Stop emails from {organisation}?"),
        View::Stopped => "Emails stopped".to_owned(),
        View::Allowed => "Emails allowed again".to_owned(),
        View::Ended => "This link no longer works".to_owned(),
    };
    let middle = Middle {
        visit,
        view,
        reader,
        confirm,
    };
    let page = frames::card(visit, &title, &middle)?;
    Ok(match view {
        View::Ended => (StatusCode::GONE, page).into_response(),
        _ => page,
    })
}

fn ended(visit: &Visit) -> Result<Response, Failure> {
    draw(visit, View::Ended, None, None)
}

pub async fn confirmation(
    State(app): State<App>,
    visit: Visit,
    Path(link): Path<String>,
) -> Result<Response, Failure> {
    let Some(token) = Token::parse(&link) else {
        return ended(&visit);
    };
    let Some(reader) = app.channels.confirmation(&token).await? else {
        return ended(&visit);
    };
    let view = match reader.is_stopped {
        true => View::StoppedBefore,
        false => View::Asking,
    };
    let confirm = Some(app.links.confirm_emails(&token));
    draw(&visit, view, Some(&reader), confirm)
}

pub async fn confirm(
    State(app): State<App>,
    visit: Visit,
    Path(link): Path<String>,
) -> Result<Response, Failure> {
    let Some(token) = Token::parse(&link) else {
        return ended(&visit);
    };
    match app.channels.confirm(&token).await? {
        Some(reader) => draw(&visit, View::Confirmed, Some(&reader), None),
        None => ended(&visit),
    }
}

pub async fn stopping(
    State(app): State<App>,
    visit: Visit,
    Path(link): Path<String>,
) -> Result<Response, Failure> {
    let Some(token) = StopToken::parse(&link) else {
        return ended(&visit);
    };
    let Some(reader) = app.channels.stopping(&token).await? else {
        return ended(&visit);
    };
    let view = match reader.is_stopped {
        true => View::StoppedBefore,
        false => View::StopAsking,
    };
    draw(&visit, view, Some(&reader), None)
}

pub async fn stop(
    State(app): State<App>,
    visit: Visit,
    Path(link): Path<String>,
) -> Result<Response, Failure> {
    let Some(token) = StopToken::parse(&link) else {
        return ended(&visit);
    };
    match app.channels.stop_emails(&token).await? {
        Some(reader) => draw(&visit, View::Stopped, Some(&reader), None),
        None => ended(&visit),
    }
}

pub async fn allow(
    State(app): State<App>,
    visit: Visit,
    Path(link): Path<String>,
) -> Result<Response, Failure> {
    let Some(token) = StopToken::parse(&link) else {
        return ended(&visit);
    };
    match app.channels.allow_emails(&token).await? {
        Some(reader) => draw(&visit, View::Allowed, Some(&reader), None),
        None => ended(&visit),
    }
}
