use axum::{
    Form,
    http::HeaderMap,
    response::{IntoResponse, Response},
};
use serde::Deserialize;

use super::{
    redirect,
    visit::{Visit, cookie, set_cookie},
};

const COOKIE: &str = "warder_theme";
/// 400 days, the longest that browsers keep a cookie.
const COOKIE_AGE: u64 = 400 * 24 * 60 * 60;

/// Light, dark, or whichever the device uses. A browser remembers it, signed in or not.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    System,
    Light,
    Dark,
}

impl Theme {
    pub fn of(headers: &HeaderMap) -> Self {
        match cookie(headers, COOKIE) {
            Some("light") => Self::Light,
            Some("dark") => Self::Dark,
            _ => Self::System,
        }
    }

    /// The value in the cookie and the form.
    pub fn name(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    /// The value of `data-ink-appearance` on the `html` element, by which InkFrame draws the page. Without the
    /// attribute, it follows the device.
    pub fn appearance(self) -> Option<&'static str> {
        (self != Self::System).then(|| self.name())
    }
}

#[derive(Deserialize)]
pub struct Choice {
    theme: Theme,
    #[serde(default)]
    back: String,
}

pub async fn choose(visit: Visit, Form(choice): Form<Choice>) -> Response {
    let back = visit.link_back(&choice.back);
    let mut response = redirect(&back).into_response();
    let (value, age) = match choice.theme {
        Theme::System => ("", 0),
        theme => (theme.name(), COOKIE_AGE),
    };
    set_cookie(&visit.links, &mut response, COOKIE, value, Some(age));
    response
}
