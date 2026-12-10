//! Who may open each address, and the checks on every request.
//!
//! `clippy.toml` refuses axum's own ways to add a route, so [`Routes`] is the only one, and it has
//! none without an [`Access`].

use std::mem;

use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::{FromRequestParts, RawPathParams, Request, State},
    handler::Handler,
    http::{HeaderMap, Method, Uri, header, request::Parts},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{self, MethodRouter},
};
use jiff::Timestamp;
use url::form_urlencoded;

use super::{App, failure::Failure, frames, projects, redirect, sign_in, two_factor, visit::Visit};
use crate::{
    Clock,
    people::{Member, People, Role, Token},
    projects::Closed,
};

/// The name of the field that holds each form's token.
pub const FORM_TOKEN: &str = "form_token";

/// The most a form may send, in bytes.
const LARGEST_FORM: usize = 64 * 1024;

/// Who may open an address. There is no default, on purpose.
#[derive(Clone, Copy, Debug)]
pub enum Access {
    /// Anyone, signed in or not.
    Anyone,
    /// Any User who is signed in, also one whose Organisation requires 2FA and who still has to set it up. Only for
    /// doing that and for signing out: every other rule sends them to set it up first.
    BeforeTwoFactor,
    /// Any User who is signed in. Whoever has to set up 2FA is sent to do that first.
    SignedIn,
    /// A Member with this Role or one above it. The handler can ask for the `Member`.
    Member(Role),
    /// The same, for what changes the Project named `{project}` in the address, or what it holds. It is refused while the
    /// Project is archived (ADR 0012).
    ChangesProject(Role),
    /// The same, for the addresses of the Project named `{project}` that stay open while it is pending deletion: those
    /// that restore it and that delete it permanently now. Every other address with a `{project}` answers with the page
    /// that says it is closed (ADR 0013).
    RestoresProject(Role),
    /// A Member who is an Operator, for what is the installation's (ADR 0018). [`People::is_operator`] says who is.
    Operator,
    /// An Owner or an Operator, for a page that has something for each, and shows each only theirs.
    OwnerOrOperator,
    /// A program that is not a browser with a page of Warder, such as an SDK. It has no session and
    /// no form token, and nothing is checked, so the handler must make sure itself who it is.
    OutsideCall,
}

/// The addresses Warder answers, each with who may open it.
pub struct Routes {
    /// `None` while the addresses are only listed.
    app: Option<App>,
    router: Router<App>,
    /// Each as `GET /projects/{project}/settings`.
    added: Vec<String>,
}

impl Routes {
    pub fn new(app: App) -> Self {
        Self {
            app: Some(app),
            router: Router::new(),
            added: Vec::new(),
        }
    }

    /// Lists what is added and answers nothing, to find out which addresses there are before a server starts.
    pub fn listing() -> Self {
        Self {
            app: None,
            router: Router::new(),
            added: Vec::new(),
        }
    }

    /// Adds a page. It must change nothing, because no form token is asked for.
    pub fn get<T: 'static>(
        self,
        address: &str,
        access: Access,
        handler: impl Handler<T, App>,
    ) -> Self {
        self.add("GET", address, |app| {
            let guard = middleware::from_fn_with_state((app, access), guard);
            routing::get(handler).route_layer(guard)
        })
    }

    /// Adds what a form is sent to. The form must carry this browser's token and come from Warder,
    /// unless it is an [`Access::OutsideCall`].
    pub fn post<T: 'static>(
        self,
        address: &str,
        access: Access,
        handler: impl Handler<T, App>,
    ) -> Self {
        self.add("POST", address, |app| {
            let guard = middleware::from_fn_with_state((app, access), guard);
            routing::post(handler).route_layer(guard)
        })
    }

    /// Adds an address whose handler answers every method itself, for programs that could not read
    /// the page about a wrong one.
    pub fn any<T: 'static>(
        self,
        address: &str,
        access: Access,
        handler: impl Handler<T, App>,
    ) -> Self {
        self.add("ANY", address, |app| {
            let guard = middleware::from_fn_with_state((app, access), guard);
            // A handler for any method is the fallback, which `route_layer` leaves out.
            routing::any(handler).layer(guard)
        })
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "this is the one place, and each caller puts a guard in front"
    )]
    fn add(
        mut self,
        method: &str,
        address: &str,
        guarded: impl FnOnce(App) -> MethodRouter<App>,
    ) -> Self {
        self.added.push(format!("{method} {address}"));
        if let Some(app) = &self.app {
            self.router = self.router.route(address, guarded(app.clone()));
        }
        self
    }

    /// Every address that was added, with its method in front, or `ANY`.
    pub fn added(&self) -> &[String] {
        &self.added
    }

    /// The finished router, which answers with and without the base URL's path in front: some
    /// proxies remove it and some do not.
    #[expect(
        clippy::disallowed_methods,
        reason = "these add no address of their own"
    )]
    pub fn into_router(self) -> Router {
        let app = self.app.expect("routes that answer");
        let routes = self
            .router
            .fallback(async || Failure::NotFound)
            .method_not_allowed_fallback(async || Failure::NotFound)
            // Around everything, so that it also draws the page for an unknown address.
            .layer(middleware::from_fn_with_state(app.clone(), draw_failure))
            .with_state(app.clone());
        // A layer runs after its own router has chosen a route, so the path is cut in an outer one.
        Router::new()
            .fallback_service(routes)
            .layer(middleware::from_fn_with_state(app, cut_base_path))
    }
}

async fn cut_base_path(State(app): State<App>, mut request: Request, next: Next) -> Response {
    if let Some(uri) = below(app.links.base().path(), request.uri()) {
        *request.uri_mut() = uri;
    }
    next.run(request).await
}

/// `uri` without `base` at the start of its path, or `None` if it is not there.
fn below(base: &str, uri: &Uri) -> Option<Uri> {
    let rest = uri.path_and_query()?.as_str().strip_prefix(base)?;
    let address = match rest.chars().next() {
        Some('/') => rest.to_owned(),
        None | Some('?') => format!("/{rest}"),
        Some(_) => return None,
    };
    address.parse().ok()
}

/// Draws the page for a [`Failure`], whether a handler, a check or the router came to it.
async fn draw_failure(State(app): State<App>, request: Request, next: Next) -> Response {
    let (parts, body) = request.into_parts();
    let mut visit = Visit::signed_out(&app, &parts);
    let uri = parts.uri.clone();
    let mut response = next.run(Request::from_parts(parts, body)).await;
    let Some(failure) = response.extensions_mut().remove::<Failure>() else {
        return response;
    };
    if !matches!(failure, Failure::Internal) {
        // Only for the frame. If it fails, the page is drawn as for someone signed out.
        let _ = visit.look_up_session(&app).await;
        visit.fill_places(&app, &uri).await;
    }
    frames::failure(&visit, failure)
}

async fn guard(
    State((app, access)): State<(App, Access)>,
    request: Request,
    next: Next,
) -> Response {
    match check(&app, access, request).await {
        Ok(request) => next.run(request).await,
        Err(refused) => refused,
    }
}

/// Lets the request through, with what was found out about it, or says what to answer instead.
async fn check(app: &App, access: Access, request: Request) -> Result<Request, Response> {
    let (mut parts, mut body) = request.into_parts();
    if let Access::OutsideCall = access {
        // Any site can make a browser send one. The session in it must never count for anything.
        parts.headers.remove(header::COOKIE);
        return Ok(Request::from_parts(parts, body));
    }
    let is_form = !matches!(parts.method, Method::GET | Method::HEAD);
    // Before anything is checked: whoever sends a form slowly must not act with a session that has ended meanwhile, or a
    // Role that they no longer have.
    let sent = if is_form {
        let sent = to_bytes(mem::take(&mut body), LARGEST_FORM).await;
        Some(sent.map_err(|_| Failure::FormTooLarge))
    } else {
        None
    };
    if !matches!(access, Access::Anyone) {
        let mut visit = Visit::load(app, &parts)
            .await
            .map_err(IntoResponse::into_response)?;
        let Some(session) = &visit.session else {
            return Err(redirect(&sign_in::then(&app.links, &visit.here)));
        };
        let member = session.member.clone();
        let is_exempt = matches!(access, Access::BeforeTwoFactor);
        if !is_exempt && member.as_ref().is_some_and(Member::must_set_up_2fa) {
            return Err(redirect(&two_factor::then(&app.links, &visit.here)));
        }
        visit.fill_places(app, &parts.uri).await;
        let closed = match &member {
            Some(member) => closed_project(app, &mut parts, member).await,
            None => None,
        };
        // Whatever their Role, so that nobody learns of it more than that (ADR 0013).
        if let (Some((project, Closed::PendingDeletion)), Some(member)) = (closed, &member)
            && !matches!(access, Access::RestoresProject(_))
        {
            return Err(projects::closed(app, &visit, member, project).await);
        }
        if let Access::Member(needed)
        | Access::ChangesProject(needed)
        | Access::RestoresProject(needed) = access
            && member.as_ref().is_none_or(|member| member.role < needed)
        {
            return Err(Failure::Forbidden.into_response());
        }
        let is_operator = |member: &Member| app.people.is_operator(member);
        let is_owner = |member: &Member| member.role == Role::Owner;
        let may = match access {
            Access::Operator => member.as_ref().is_some_and(is_operator),
            Access::OwnerOrOperator => member
                .as_ref()
                .is_some_and(|it| is_owner(it) || is_operator(it)),
            _ => true,
        };
        if !may {
            return Err(Failure::Forbidden.into_response());
        }
        if let (Some((_, Closed::Archived)), Access::ChangesProject(_)) = (closed, access) {
            return Err(Failure::Archived.into_response());
        }
        if let Some(member) = member {
            parts.extensions.insert(member);
        }
        parts.extensions.insert(visit);
    }
    if let Some(sent) = sent {
        let form = check_form(app, &parts, sent).map_err(IntoResponse::into_response)?;
        body = Body::from(form);
    }
    Ok(Request::from_parts(parts, body))
}

/// The Project in the address, if it is one of the Member's Organisation and archived or pending deletion. It is answered
/// from memory.
async fn closed_project(app: &App, parts: &mut Parts, member: &Member) -> Option<(i64, Closed)> {
    let parameters = RawPathParams::from_request_parts(parts, app).await.ok()?;
    let mut parameters = parameters.iter();
    let project = parameters.find(|(name, _)| *name == "project");
    let project = project.and_then(|(_, id)| id.parse().ok())?;
    let closed = app.projects.closed_in(&member.organisation, project)?;
    Some((project, closed))
}

/// Asks again whether a Member may see what they opened. An answer that goes on needs this, because the check
/// in front of the handler ran once, when it began.
pub struct Staying {
    people: People,
    clock: Clock,
    token: Token,
    member: Member,
    expires_at: Timestamp,
    /// At which number of [`People::changes`] they were last allowed.
    allowed_at: Option<u64>,
}

impl Staying {
    /// Returns `None` if nobody is signed in.
    pub fn new(app: &App, visit: &Visit, member: &Member) -> Option<Self> {
        Some(Self {
            people: app.people.clone(),
            clock: app.clock.clone(),
            token: visit.token.clone(),
            member: member.clone(),
            expires_at: visit.session.as_ref()?.expires_at,
            // Something may have changed since the check, so the first answer is asked for at once.
            allowed_at: None,
        })
    }

    /// Returns once the session has ended, or they are no longer a Member with the same Role, or have to set
    /// up 2FA first. With another Role, the browser has to ask anew. This sleeps until there was a change, or the session expires.
    pub async fn ended(&mut self) {
        let expires_at = self.expires_at;
        let clock = self.clock.clone();
        let is_refused = async {
            let mut changes = self.people.changes();
            loop {
                let allowed_at = self.allowed_at;
                // Cannot fail: `self` holds the sender.
                let _ = changes.wait_for(|count| Some(*count) != allowed_at).await;
                if !self.is_allowed().await {
                    return;
                }
            }
        };
        tokio::select! {
            () = is_refused => {}
            () = clock.sleep_until(expires_at) => {}
        }
    }

    /// Whether they may see it now.
    pub async fn is_allowed(&mut self) -> bool {
        // Before it is read, so that a change meanwhile counts as a new one.
        let count = *self.people.changes().borrow();
        let session = match self.people.session(&self.token).await {
            Ok(session) => session,
            Err(error) => {
                tracing::error!(%error, "a session could not be read, so what it had open was ended");
                return false;
            }
        };
        let member = session.and_then(|session| session.member);
        let is_same = member.is_some_and(|member| {
            member.organisation.id == self.member.organisation.id
                && member.role == self.member.role
                && !member.must_set_up_2fa()
        });
        if is_same {
            self.allowed_at = Some(count);
        }
        is_same
    }
}

/// Makes sure that a form was sent from a page of Warder, opened in the same browser.
fn check_form(app: &App, parts: &Parts, sent: Result<Bytes, Failure>) -> Result<Bytes, Failure> {
    if !sent_from_here(app.links.base().origin(), &parts.headers) {
        return Err(Failure::WrongOrigin);
    }
    let form = sent?;
    let visit = Visit::signed_out(app, parts);
    let mut fields = form_urlencoded::parse(&form);
    match fields.find(|(name, _)| name == FORM_TOKEN) {
        Some((_, token)) if visit.token.is_for_forms(&token) => Ok(form),
        _ => Err(Failure::StaleForm),
    }
}

/// What the browser itself says about where a request comes from. It is a second protection beside
/// the token, so a browser that says nothing is let through.
fn sent_from_here(origin: &str, headers: &HeaderMap) -> bool {
    // The browser compared the two addresses as it sees them, so a wrong base URL does not matter.
    // It says this only over HTTPS or to the same machine.
    if let Some(site) = headers.get("sec-fetch-site") {
        return site == "same-origin" || site == "none";
    }
    headers
        .get(header::ORIGIN)
        .is_none_or(|sent_from| sent_from == origin)
}

#[cfg(test)]
mod tests;
