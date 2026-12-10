use axum::{
    extract::FromRequestParts,
    http::{HeaderMap, HeaderValue, Method, Uri, header, request::Parts},
    response::Response,
};

use std::sync::Arc;

use super::{
    App,
    failure::Failure,
    places::{Filled, NOTHING},
    theme::Theme,
};
use crate::{
    links::{Link, Links},
    people::{Member, SESSION, Session, Token, User},
};

const SESSION_COOKIE: &str = "warder_session";

/// Which Organisation this browser opened last, where there are many (ADR 0019). A cookie, so that switching writes
/// nothing to disk.
pub const ORGANISATION_COOKIE: &str = "warder_organisation";

/// Where a page is, as the frame draws it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Area {
    /// In the one Organisation of an installation that holds one: every page, as there is nowhere else.
    One,
    /// In the Organisation in the address, where there are many.
    Organisation,
    /// Outside any Organisation, where there are many: the User's own pages, those for anyone and the Operator area.
    Outside,
}

/// The id of the Organisation that the address of a request starts with, which the step in front of the routes takes
/// off (ADR 0019), and the address as it was.
#[derive(Clone, Debug)]
pub struct InAddress {
    pub public_id: String,
    /// The path and query, with `/o/<id>` in front.
    pub address: String,
}
/// One request for a page: what the browser sent along, and who is signed in. A handler that asks
/// for it on a page for anyone looks up the session; on other pages the check already did.
#[derive(Clone)]
pub struct Visit {
    pub links: Links,
    pub theme: Theme,
    /// The address to come back to, as [`Links`] takes it. For a form that was sent it is `/`.
    pub here: String,
    /// This browser's token. If it had none, it is a new one.
    pub token: Token,
    has_token: bool,
    pub session: Option<Session>,
    pub area: Area,
    /// Whether the User is an Operator, as any of their Members, where there are many Organisations. It is only known
    /// there.
    pub is_operator: bool,
    /// What the Extension puts into the places of the page, once it was asked.
    places: Option<Arc<Filled>>,
}

impl Visit {
    /// What can be told without looking up the session.
    pub fn signed_out(app: &App, parts: &Parts) -> Self {
        let token = cookie(&parts.headers, SESSION_COOKIE).and_then(Token::parse);
        let in_address = parts.extensions.get::<InAddress>();
        let here = match (&parts.method, parts.uri.path_and_query(), in_address) {
            (&Method::GET | &Method::HEAD, _, Some(in_address)) => in_address.address.as_str(),
            (&Method::GET | &Method::HEAD, Some(address), None) => address.as_str(),
            _ => "/",
        };
        let area = match app.links.holds_many() {
            true => Area::Outside,
            false => Area::One,
        };
        Self {
            links: app.links.clone(),
            theme: Theme::of(&parts.headers),
            here: here.to_owned(),
            has_token: token.is_some(),
            token: token.unwrap_or_else(Token::random),
            session: None,
            area,
            is_operator: false,
            places: None,
        }
    }

    /// Asks the Extension what it puts into the places of the page at `uri`, for whoever is signed in.
    pub async fn fill_places(&mut self, app: &App, uri: &Uri) {
        let address = uri.path_and_query().map_or("/", |it| it.as_str());
        self.places = app.added.places.ask(app, self, address).await;
    }

    /// What the Extension puts into the places of the page.
    pub fn places(&self) -> &Filled {
        self.places.as_deref().unwrap_or(&NOTHING)
    }

    pub async fn load(app: &App, parts: &Parts) -> Result<Self, Failure> {
        let mut visit = Self::signed_out(app, parts);
        visit.look_up_session(app).await?;
        Ok(visit)
    }

    /// Who is signed in. Where there are many Organisations, the page is outside any until [`Visit::enter`].
    pub async fn look_up_session(&mut self, app: &App) -> Result<(), Failure> {
        if self.has_token {
            self.session = app.people.session(&self.token).await?;
        }
        if let (Area::Outside, Some(session)) = (self.area, &mut self.session) {
            session.member = None;
            let is_operator = |member: &Member| app.people.is_operator(member);
            self.is_operator = session.memberships.iter().any(is_operator);
        }
        Ok(())
    }

    /// Makes the page one of the Organisation in the address, where there are many, if the User is one of its Members.
    /// Returns whether they are.
    pub fn enter(&mut self, in_address: &InAddress) -> bool {
        let Some(session) = &mut self.session else {
            return false;
        };
        let mut memberships = session.memberships.iter();
        let found = memberships.find(|it| it.organisation.public_id == in_address.public_id);
        let Some(member) = found.cloned() else {
            return false;
        };
        session.member = Some(member);
        self.area = Area::Organisation;
        true
    }

    pub fn member(&self) -> Option<&Member> {
        self.session.as_ref()?.member.as_ref()
    }

    /// A link to an address that came with the request, or to the start if it leads elsewhere.
    pub fn link_back(&self, address: &str) -> Link {
        let stays_here = self.links.stays_here(address);
        self.links
            .of_installation(if stays_here { address } else { "/" })
    }

    /// Gives a browser without a token the one that the forms on this page were made for.
    pub fn keep_token(&self, response: &mut Response) {
        if !self.has_token {
            replace_token(&self.links, response, &self.token);
        }
    }
}

impl FromRequestParts<App> for Visit {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, Failure> {
        match parts.extensions.get::<Self>() {
            Some(visit) => Ok(visit.clone()),
            None => {
                let mut visit = Self::load(app, parts).await?;
                visit.fill_places(app, &parts.uri).await;
                Ok(visit)
            }
        }
    }
}

/// The Member who sent the request. There is always one where the route asks for a Role.
impl FromRequestParts<App> for Member {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, _: &App) -> Result<Self, Failure> {
        parts.extensions.get().cloned().ok_or(Failure::Forbidden)
    }
}

/// The User who sent the request, for what is about them alone. There is always one where the route needs someone
/// signed in.
impl FromRequestParts<App> for User {
    type Rejection = Failure;

    async fn from_request_parts(parts: &mut Parts, _: &App) -> Result<Self, Failure> {
        let visit = parts.extensions.get::<Visit>();
        let session = visit.and_then(|visit| visit.session.as_ref());
        session.map(|it| it.user.clone()).ok_or(Failure::Forbidden)
    }
}

/// Makes `token` this browser's, for as long as the session lasts.
pub fn start_session(links: &Links, response: &mut Response, token: &Token) {
    let age = Some(SESSION.as_secs());
    set_cookie(links, response, SESSION_COOKIE, token.secret(), age);
}

/// Makes `token` this browser's until it is closed, without a session.
pub fn replace_token(links: &Links, response: &mut Response, token: &Token) {
    set_cookie(links, response, SESSION_COOKIE, token.secret(), None);
}

pub fn end_session(links: &Links, response: &mut Response) {
    set_cookie(links, response, SESSION_COOKIE, "", Some(0));
}

pub fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let headers = headers.get_all(header::COOKIE).into_iter();
    let mut cookies = headers
        .filter_map(|header| header.to_str().ok())
        .flat_map(|header| header.split(';'))
        .filter_map(|cookie| cookie.trim().split_once('='));
    cookies.find_map(|(found, value)| (found == name).then_some(value))
}

/// Sets a cookie for Warder only, for `age` seconds or until the browser is closed. `value` must
/// need no escaping.
pub fn set_cookie(
    links: &Links,
    response: &mut Response,
    name: &str,
    value: &str,
    age: Option<u64>,
) {
    let path = match links.base().path() {
        "" => "/",
        path => path,
    };
    let mut cookie = format!("{name}={value}; Path={path}; HttpOnly; SameSite=Lax");
    if let Some(age) = age {
        cookie += &format!("; Max-Age={age}");
    }
    if links.base().is_https() {
        cookie += "; Secure";
    }
    let cookie = HeaderValue::try_from(cookie).expect("plain ASCII");
    response.headers_mut().append(header::SET_COOKIE, cookie);
}
