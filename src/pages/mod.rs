//! The pages people open, and everything they share: who may open them, the two frames, forms,
//! links and styles.
//!
//! A page is a handler and a template of its middle. [`access::Routes`] asks who may open it, and a
//! function in [`frames`] puts the frame around the middle.

mod access;
mod assets;
mod dashboard;
mod failure;
mod field;
mod frames;
mod setup;
mod sign_in;
mod theme;
mod visit;

use axum::{
    Router,
    http::{HeaderValue, header},
    middleware,
    response::{IntoResponse, Response},
};

use self::access::{Access, Routes};
use crate::{
    links::{Link, Links},
    people::{People, Role},
};

/// What every page can use. Cloning it is cheap.
#[derive(Clone)]
struct App {
    links: Links,
    people: People,
}

pub fn router(links: Links, people: People) -> Router {
    let routes = Routes::new(App { links, people })
        .get("/up", Access::Anyone, async || "ok\n")
        .get("/assets/{name}", Access::Anyone, assets::serve)
        .get("/", Access::Member(Role::Viewer), dashboard::page)
        .get("/setup", Access::Anyone, setup::page)
        .post("/setup", Access::Anyone, setup::submit)
        .get("/sign-in", Access::Anyone, sign_in::page)
        .post("/sign-in", Access::Anyone, sign_in::submit)
        .post("/sign-out", Access::SignedIn, sign_in::sign_out)
        .post("/theme", Access::Anyone, theme::choose);
    routes
        .into_router()
        .layer(middleware::map_response(protect))
}

/// The browser may load styles and images from Warder, and send forms to it. Nothing else.
const CONTENT_SECURITY_POLICY: &str = "default-src 'none'; style-src 'self'; img-src 'self'; \
    form-action 'self'; frame-ancestors 'none'; base-uri 'none'";

async fn protect(mut response: Response) -> Response {
    let headers = response.headers_mut();
    // Files that never change say so themselves.
    headers
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    for (name, value) in [
        (header::CONTENT_SECURITY_POLICY, CONTENT_SECURITY_POLICY),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        // With `no-referrer`, browsers would not say where a form was sent from.
        (header::REFERRER_POLICY, "same-origin"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

/// Sends the browser on to another page of Warder.
fn redirect(to: &Link) -> Response {
    #[expect(
        clippy::disallowed_methods,
        reason = "this is the one place, and takes a Link"
    )]
    let redirect = axum::response::Redirect::to(to.as_str());
    redirect.into_response()
}
