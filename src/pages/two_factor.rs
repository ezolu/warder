//! Setting up 2FA with an authenticator app, and the recovery codes, which are shown once.
//!
//! The form carries the key, so nothing is stored until a code shows that the app has it.

use std::fmt::Write;

use askama::Template;
use axum::{
    Form,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use qrcodegen::{QrCode, QrCodeEcc};
use serde::Deserialize;

use super::{
    App,
    account::{self, PAGE as ACCOUNT},
    failure::Failure,
    field::{Field, comfortable, focus_on_problem},
    frames, redirect, sign_in,
    visit::Visit,
};
use crate::{
    links::{Link, Links},
    people::{AccountError, Key, Member, Organisation, Unproved, User},
};

/// The address of the page to set it up, and where its form is sent to.
pub const PAGE: &str = "/account/2fa";

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Asked {
    /// Where to go afterwards.
    next: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Fields {
    next: String,
    key: String,
    password: String,
    code: String,
}

#[derive(Template)]
#[template(path = "two_factor/set_up.html")]
struct SetUp<'a> {
    visit: &'a Visit,
    /// The first of the User's Organisations that requires 2FA, which they do not use yet. Where there is one, they can do
    /// nothing else; where there are many, the others stay open to them.
    requiring: Option<&'a Organisation>,
    next: &'a str,
    key: String,
    qr: Qr,
    fields: [Field<'a>; 2],
}

#[derive(Template)]
#[template(path = "two_factor/codes.html")]
struct Codes<'a> {
    codes: &'a [String],
    next: Link,
}

/// A QR code, to be drawn as SVG.
struct Qr {
    /// How many squares it is wide and high, with the empty ones around it that a camera needs.
    size: i32,
    /// The dark squares, as a path.
    dark: String,
}

/// How many empty squares are on each side.
const QUIET: i32 = 4;

impl Qr {
    fn new(text: &str) -> Self {
        let code = QrCode::encode_text(text, QrCodeEcc::Medium);
        let code = code.expect("an email address is at most 254 bytes, and all of it fits");
        let mut dark = String::new();
        for y in 0..code.size() {
            for x in (0..code.size()).filter(|x| code.get_module(*x, y)) {
                let _ = write!(dark, "M{} {}h1v1h-1z", x + QUIET, y + QUIET);
            }
        }
        let size = code.size() + 2 * QUIET;
        Self { size, dark }
    }
}

/// What the template uses.
impl SetUp<'_> {
    /// The key in groups, for whoever types it.
    fn by_hand(&self) -> String {
        let letters: Vec<char> = self.key.chars().collect();
        let groups = letters.chunks(4).map(String::from_iter);
        groups.collect::<Vec<_>>().join(" ")
    }
}

/// The page, which leads on to `next`.
pub fn then(links: &Links, next: &str) -> Link {
    sign_in::leading_to(links, PAGE, &[("next", next)])
}

pub async fn page(
    State(app): State<App>,
    visit: Visit,
    user: User,
    Query(Asked { next }): Query<Asked>,
) -> Result<Response, Failure> {
    if app.people.two_factor(&user).await?.is_some() {
        return Ok(redirect(&app.links.of_installation(ACCOUNT)));
    }
    draw(&visit, &user, &next, &Key::random(), None)
}

pub async fn turn_on(
    State(app): State<App>,
    visit: Visit,
    user: User,
    Form(Fields {
        next,
        key,
        password,
        code,
    }): Form<Fields>,
) -> Result<Response, Failure> {
    let Some(key) = Key::parse(&key) else {
        // The page gives none like that.
        return Ok(redirect(&then(&app.links, &next)));
    };
    let text = key.text();
    let turning_on = app
        .people
        .turn_on_2fa(&user, password, key, &code, &visit.token);
    match turning_on.await {
        Ok(Some(codes)) => {
            // Whoever was sent here goes on to where they wanted, and others back to their Account.
            let memberships = visit.session.iter().flat_map(|it| &it.memberships);
            let start = if memberships.into_iter().any(Member::must_set_up_2fa) {
                "/"
            } else {
                ACCOUNT
            };
            let next = if next.is_empty() { start } else { &next };
            draw_codes(&visit, &codes, next)
        }
        Ok(None) => Ok(redirect(&app.links.of_installation(ACCOUNT))),
        Err(AccountError::Unproved(why)) => {
            let key = Key::parse(&text).expect("it was read before");
            let page = draw(&visit, &user, &next, &key, Some(why))?;
            Ok((StatusCode::UNPROCESSABLE_ENTITY, page).into_response())
        }
        Err(error) => account::otherwise(&app, error),
    }
}

fn draw(
    visit: &Visit,
    user: &User,
    next: &str,
    key: &Key,
    problem: Option<Unproved>,
) -> Result<Response, Failure> {
    let (wrong_password, wrong_code) = match problem {
        Some(Unproved::WrongPassword) => (problem, None),
        _ => (None, problem),
    };
    let password = Field::new("Your password", "password", "password", "current-password")
        .problem(wrong_password.map(Unproved::explained));
    let code = Field::new("Code from the app", "code", "text", "one-time-code")
        .number()
        .problem(wrong_code.map(Unproved::explained));
    let memberships = visit.session.iter().flat_map(|it| &it.memberships);
    let mut requiring = memberships.filter(|it| it.must_set_up_2fa());
    let middle = SetUp {
        visit,
        requiring: requiring.next().map(|it| &it.organisation),
        next,
        key: key.text(),
        qr: Qr::new(&key.address(&user.email)),
        fields: comfortable(focus_on_problem([password, code])),
    };
    let intro =
        "Scan this with an authenticator app, then enter your password and the code it shows.";
    frames::split(visit, "Set up 2FA", intro, &middle)
}

/// The page with new recovery codes, which leads on to `next`.
pub fn draw_codes(visit: &Visit, codes: &[String], next: &str) -> Result<Response, Failure> {
    let next = visit.link_back(next);
    let intro = "Each works once, if you lose your device. They are not shown again.";
    let middle = Codes { codes, next };
    frames::split(visit, "Save your recovery codes", intro, &middle)
}
