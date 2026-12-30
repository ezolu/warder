//! The pages that an Extension adds (ADR 0019). It renders the middle of each, and the core does the rest: it checks who
//! may open it, puts the frame around it and builds its links.

use std::{fmt, future::Future, net::IpAddr, pin::Pin, sync::Arc};

use askama::filters::HtmlSafe;
use axum::http::HeaderMap;
use url::Url;

use super::{
    Core, Member, Role,
    people::{Browser, FoundOrganisation, Operator, SignIn},
};
use crate::{links, pages::failure::Failure, people};

/// What an Extension adds of pages: each with who may open it, one stylesheet and one file of icons, and the other sites
/// that its forms may lead to.
#[derive(Default)]
pub struct Pages {
    pub(crate) stylesheet: Option<&'static str>,
    pub(crate) icons: Option<&'static str>,
    pub(crate) sites: Vec<String>,
    pub(crate) link_sites: Vec<String>,
    pub(crate) pages: Vec<Page>,
}

/// Who may open a page. There is no default, on purpose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// Anyone, signed in or not.
    Anyone,
    /// Any User who is signed in.
    SignedIn,
    /// A Member with this Role or one above it.
    Member(Role),
    /// A Member who is an Operator, as [`super::Extension::is_operator`] says (ADR 0018).
    Operator,
    /// Another server, such as a payment provider. Nothing is checked, and the request has no session and needs no
    /// form token: the handler must make sure itself who sent it.
    OutsideCall,
}

/// How a page is asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// It must change nothing, as no form token is checked.
    Get,
    /// A form, which must carry [`Request::form_token`] unless it is an [`Access::OutsideCall`].
    Post,
}

impl Method {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
        }
    }
}

/// What the core calls for a page.
pub(crate) type Handler =
    Arc<dyn Fn(Request) -> Pin<Box<dyn Future<Output = Reply> + Send>> + Send + Sync>;

/// One page that an Extension adds.
#[derive(Clone)]
pub(crate) struct Page {
    pub method: Method,
    pub address: &'static str,
    pub access: Access,
    pub handler: Handler,
}

impl Pages {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a page at `address`, written as the core's are, such as `/billing/{invoice}`: a part in braces is a whole
    /// part, and the handler reads it with [`Request::parameter`]. The address may not be one of the core's, or the
    /// server does not start. One with `{project}` in it is closed while that Project is pending deletion, as the core's
    /// are, but the handler must check itself that the Project is one of the Member's Organisation.
    pub fn get<F, A>(self, address: &'static str, access: Access, handler: F) -> Self
    where
        F: Fn(Request) -> A + Send + Sync + 'static,
        A: Future<Output = Reply> + Send + 'static,
    {
        self.add(Method::Get, address, access, handler)
    }

    /// Adds what a form is sent to, in the same way. It must come from a page of Warder, in the same browser.
    pub fn post<F, A>(self, address: &'static str, access: Access, handler: F) -> Self
    where
        F: Fn(Request) -> A + Send + Sync + 'static,
        A: Future<Output = Reply> + Send + 'static,
    {
        self.add(Method::Post, address, access, handler)
    }

    fn add<F, A>(
        mut self,
        method: Method,
        address: &'static str,
        access: Access,
        handler: F,
    ) -> Self
    where
        F: Fn(Request) -> A + Send + Sync + 'static,
        A: Future<Output = Reply> + Send + 'static,
    {
        let handler: Handler = Arc::new(move |request| Box::pin(handler(request)));
        self.pages.push(Page {
            method,
            address,
            access,
            handler,
        });
        self
    }

    /// CSS that is loaded after the core's, on the Extension's own pages only.
    pub fn stylesheet(mut self, css: &'static str) -> Self {
        self.stylesheet = Some(css);
        self
    }

    /// An SVG file of symbols, as the core's `icons.svg` is, for [`Request::own_icon`].
    pub fn icons(mut self, svg: &'static str) -> Self {
        self.icons = Some(svg);
        self
    }

    /// Lets forms on the Extension's own pages lead to `site`, such as `https://pay.example.com`: whether they are sent
    /// there, or sent to Warder, which answers with [`Reply::to_site`]. It is a scheme, a host and perhaps a port, and
    /// nothing else. Every site that the browser is sent on to from there has to be listed too.
    pub fn forms_lead_to(mut self, site: &str) -> Self {
        self.sites.push(site.to_owned());
        self
    }
}

impl Pages {
    /// Lets a link in the places of the core's pages lead to `site`, written as for [`Pages::forms_lead_to`] (ADR 0019).
    /// It changes nothing else.
    pub fn links_lead_to(mut self, site: &str) -> Self {
        self.link_sites.push(site.to_owned());
        self
    }
}

/// The origins of the sites that an Extension lists, as a browser writes them.
#[derive(Debug, Default)]
pub(crate) struct Sites {
    /// Those that its forms may lead to.
    pub forms: Vec<String>,
    /// Those that links in the places may lead to: these, and those of the forms.
    pub links: Vec<String>,
}

/// Why the server does not start with an Extension's pages.
#[derive(Debug, thiserror::Error)]
pub enum PagesError {
    #[error(
        "the Extension's address {0:?} is not one: it starts with /, and a part in braces is a whole part, with a name of \
        a to z, 0 to 9 and _"
    )]
    Address(&'static str),
    #[error("the Extension's address {extension} is the core's {core}")]
    Clash { extension: String, core: String },
    #[error("the Extension adds {0} and {1}, which are the same address")]
    Twice(String, String),
    #[error(
        "the Extension's forms and links cannot lead to {0:?}: write a site as https://example.com, with no path, and perhaps a port"
    )]
    Site(String),
}

/// Checks `pages` against the core's addresses, which are written as `GET /projects/{project}`, and returns the sites
/// that it lists.
pub(crate) fn check(pages: &Pages, core: &[String]) -> Result<Sites, PagesError> {
    let mut checked: Vec<(&Page, Vec<Part>)> = Vec::new();
    for page in &pages.pages {
        let ours = parts(page.address).ok_or(PagesError::Address(page.address))?;
        let route = || format!("{} {}", page.method.name(), page.address);
        for core in core {
            let (_, address) = core.split_once(' ').expect("a method and an address");
            let theirs = parts(address).expect("the core's addresses are valid");
            if overlap(&ours, &theirs) {
                let extension = route();
                return Err(PagesError::Clash {
                    extension,
                    core: core.clone(),
                });
            }
        }
        for (other, its) in &checked {
            let same = other.method == page.method && other.address == page.address;
            if same || named_apart(&ours, its) {
                let other = format!("{} {}", other.method.name(), other.address);
                return Err(PagesError::Twice(other, route()));
            }
        }
        checked.push((page, ours));
    }
    let forms: Vec<String> = pages
        .sites
        .iter()
        .map(|site| origin(site))
        .collect::<Result<_, _>>()?;
    let links = pages.link_sites.iter().map(|site| origin(site));
    let links = forms
        .iter()
        .cloned()
        .map(Ok)
        .chain(links)
        .collect::<Result<_, _>>()?;
    Ok(Sites { forms, links })
}

/// Whether one of the forms in `pages` is sent to `address`, without its query, such as `/billing/pay` to the form at
/// `/billing/{action}`. A part that a browser could take for another address, such as `..`, `.`, or one with `%` or
/// `\`, is sent to none: the browser would send the form elsewhere, perhaps to one of the core's.
pub(crate) fn takes_form_at(pages: &[Page], address: &str) -> bool {
    let path = address.split(['?', '#']).next().unwrap_or_default();
    let Some(asked) = path.strip_prefix('/') else {
        return false;
    };
    let asked: Vec<&str> = asked.split('/').collect();
    if asked
        .iter()
        .any(|part| matches!(*part, "." | "..") || !is_plain(part))
    {
        return false;
    }
    let forms = pages.iter().filter(|page| page.method == Method::Post);
    forms.filter_map(|page| parts(page.address)).any(|parts| {
        for (at, part) in parts.iter().enumerate() {
            match (part, asked.get(at)) {
                (Part::Rest, _) => return true,
                (Part::Plain(plain), Some(asked)) if plain == asked => {}
                (Part::Named(_), Some(asked)) if !asked.is_empty() => {}
                _ => return false,
            }
        }
        parts.len() == asked.len()
    })
}

/// One part of an address, between two slashes.
#[derive(PartialEq, Eq)]
enum Part<'a> {
    Plain(&'a str),
    Named(&'a str),
    /// Whatever is left, as in the core's `/api/{*address}`.
    Rest,
}

fn parts(address: &str) -> Option<Vec<Part<'_>>> {
    let rest = address.strip_prefix('/')?;
    let parts = rest.split('/').map(|part| {
        if let Some(name) = part.strip_prefix('{').and_then(|it| it.strip_suffix('}')) {
            if name.starts_with('*') {
                return Some(Part::Rest);
            }
            let is_name = !name.is_empty()
                && name
                    .bytes()
                    .all(|it| it.is_ascii_lowercase() || it.is_ascii_digit() || it == b'_');
            return is_name.then_some(Part::Named(name));
        }
        is_plain(part).then_some(Part::Plain(part))
    });
    let parts: Option<Vec<_>> = parts.collect();
    // Only the last part may be empty, as in `/` or `/billing/`.
    parts.filter(|parts| {
        let before_last = &parts[..parts.len() - 1];
        !before_last.contains(&Part::Plain(""))
    })
}

/// Whether `part` of an address is plain text, which a browser sends as it is.
fn is_plain(part: &str) -> bool {
    part.bytes()
        .all(|it| it.is_ascii_graphic() && !b"{}?#%\\".contains(&it))
}

/// Whether some address that a browser asks for is answered by both: then one of them would take the other's requests.
fn overlap(one: &[Part<'_>], other: &[Part<'_>]) -> bool {
    for at in 0..one.len().max(other.len()) {
        match (one.get(at), other.get(at)) {
            (Some(Part::Rest), Some(_)) | (Some(_), Some(Part::Rest)) => return true,
            (Some(Part::Plain(one)), Some(Part::Plain(other))) if one != other => return false,
            (Some(_), Some(_)) => {}
            _ => return false,
        }
    }
    true
}

/// Whether the two have a named part in the same place, after the same parts, with other names. The router cannot tell
/// them apart.
fn named_apart(one: &[Part<'_>], other: &[Part<'_>]) -> bool {
    for (one, other) in one.iter().zip(other) {
        match (one, other) {
            (Part::Named(one), Part::Named(other)) if one != other => return true,
            (Part::Named(_), Part::Named(_)) => {}
            (one, other) if one == other => {}
            _ => return false,
        }
    }
    false
}

/// `site` as a browser writes its origin, if it is only a scheme, a host and perhaps a port.
fn origin(site: &str) -> Result<String, PagesError> {
    let refused = || PagesError::Site(site.to_owned());
    let url = Url::parse(site).map_err(|_| refused())?;
    let is_plain = matches!(url.scheme(), "https" | "http")
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
        && !site.ends_with('/');
    if !is_plain {
        return Err(refused());
    }
    Ok(url.origin().ascii_serialization())
}

/// The origin of `address`, if it is an address on another site that a browser can be sent to.
pub(crate) fn origin_of(address: &str) -> Option<(Url, String)> {
    let url = Url::parse(address).ok()?;
    let is_plain = matches!(url.scheme(), "https" | "http")
        && url.username().is_empty()
        && url.password().is_none();
    is_plain.then(|| {
        let origin = url.origin().ascii_serialization();
        (url, origin)
    })
}

/// A request for one of the Extension's pages, once the core has checked it.
pub struct Request {
    pub(crate) method: Method,
    pub(crate) parameters: Vec<(String, String)>,
    pub(crate) query: Vec<(String, String)>,
    pub(crate) fields: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
    pub(crate) headers: HeaderMap,
    pub(crate) client: IpAddr,
    pub(crate) signed_in: bool,
    pub(crate) user: Option<people::User>,
    pub(crate) member: Option<people::Member>,
    pub(crate) is_operator: bool,
    pub(crate) links: links::Links,
    pub(crate) form_token: String,
    /// The browser's token.
    pub(crate) token: people::Token,
    pub(crate) icons: links::Link,
    pub(crate) own_icons: Option<links::Link>,
    /// The tabs of the Organisation's area, drawn for the Member.
    pub(crate) tabs: Option<String>,
    pub(crate) core: Core,
}

/// The User who is signed in, as a Member sees them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct User {
    pub id: i64,
    pub name: String,
    pub email: String,
}

impl Request {
    pub fn method(&self) -> Method {
        self.method
    }

    /// The part of the address that is called `name` in braces where the page was added.
    pub fn parameter(&self, name: &str) -> Option<&str> {
        find(&self.parameters, name)
    }

    /// The first value of `name` in the query of the address.
    pub fn query(&self, name: &str) -> Option<&str> {
        find(&self.query, name)
    }

    /// The first value of the field `name` of the form that was sent, without the form token.
    pub fn field(&self, name: &str) -> Option<&str> {
        find(&self.fields, name)
    }

    /// Every field of the form that was sent, in order, without the form token.
    pub fn fields(&self) -> &[(String, String)] {
        &self.fields
    }

    /// What was sent, as it was. For an [`Access::OutsideCall`] it has at most a megabyte.
    pub fn body(&self) -> &[u8] {
        &self.body
    }

    /// The first value of the header `name`, if it is text.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name)?.to_str().ok()
    }

    /// The IP address of the client that sent the request (ADR 0027). Where Warder serves TLS itself, it is the address
    /// that connected. Where it takes plain HTTP and the address that connected is one of the proxies that
    /// `TRUSTED_PROXIES` lists, it is the last address in their `X-Forwarded-For` that is not one of them: the address
    /// the proxy was called from. Anything before that in the header is never read, as anyone could have sent it. No
    /// proxy is trusted by default, and then it is always the address that connected.
    pub fn client_address(&self) -> IpAddr {
        self.client
    }

    /// Whether a User is signed in. On a page for [`Access::Anyone`], one who still has to set up the 2FA that their
    /// Organisation requires does not count, as they may open nothing else; an [`Access::OutsideCall`] has nobody.
    pub fn is_signed_in(&self) -> bool {
        self.signed_in
    }

    /// The Member who asked, if they are one. On a page for [`Access::Member`] or [`Access::Operator`] there always is.
    /// Where there are many Organisations, it is the Member of the Organisation in the address, and outside any, the one
    /// that makes an Operator one, on a page for [`Access::Operator`], and nobody on any other.
    pub fn member(&self) -> Option<Member> {
        self.member.as_ref().map(|member| Member {
            user_id: member.user.id,
            organisation_id: member.organisation.id,
            role: member.role,
        })
    }

    /// The User who asked, if one is signed in.
    pub fn user(&self) -> Option<User> {
        self.user.as_ref().map(|user| User {
            id: user.id,
            name: user.name.clone(),
            email: user.email.clone(),
        })
    }

    /// Whether the Member who asked is an Operator.
    pub fn is_operator(&self) -> bool {
        self.is_operator
    }

    /// That an Operator asked, for what only an Operator may do, such as [`super::Change::turn_off_two_factor`]; `None`
    /// if they are none.
    pub fn operator(&self) -> Option<Operator> {
        let user = self.user.as_ref().filter(|_| self.is_operator)?;
        Some(Operator { user_id: user.id })
    }

    /// The browser that asked, to sign a User in with [`super::Change::sign_in`].
    pub fn browser(&self) -> Browser {
        Browser(self.token.clone())
    }

    /// A link to `address`, which shows or changes the data of the Member's Organisation, such as `/billing?page=2`.
    /// Without a Member it is an address of the installation, as there is no Organisation to show.
    /// Where there are many Organisations, the address starts with that of the Organisation (ADR 0019).
    pub fn in_organisation(&self, address: &str) -> Link {
        Link(match &self.member {
            Some(member) => self.links.in_organisation(&member.organisation, address),
            None => self.links.of_installation(address),
        })
    }

    /// A link to `address`, which shows or changes the data of `organisation`, such as one that the User has just
    /// created or joined.
    pub fn in_organisation_at(&self, organisation: &FoundOrganisation, address: &str) -> Link {
        Link(
            self.links
                .in_organisation_at(&organisation.public_id, address),
        )
    }

    /// A link to `address`, which is outside any Organisation, such as `/plans`.
    pub fn of_installation(&self, address: &str) -> Link {
        Link(self.links.of_installation(address))
    }

    /// The hidden field that every form to Warder needs. Without it, the form is refused.
    pub fn form_token(&self) -> Markup {
        Markup(format!(
            r#"<input type="hidden" name="{}" value="{}">"#,
            crate::pages::FORM_TOKEN,
            self.form_token
        ))
    }

    /// One of the core's icons, such as `folder`. It says nothing to a screen reader, so words go beside it.
    pub fn icon(&self, name: &str) -> Markup {
        icon(&self.icons, name)
    }

    /// One of the icons in the file of [`Pages::icons`], or nothing if there is no such file.
    pub fn own_icon(&self, name: &str) -> Markup {
        match &self.own_icons {
            Some(icons) => icon(icons, name),
            None => Markup(String::new()),
        }
    }

    /// The tabs of the Organisation's area, with those that the Extension adds (ADR 0019), as the core's pages put them
    /// below their heading. One that leads to this page is marked, and so is the link to the area in the navigation.
    /// Nothing without a Member.
    pub fn tabs(&self) -> Markup {
        Markup(self.tabs.clone().unwrap_or_default())
    }

    pub fn core(&self) -> &Core {
        &self.core
    }
}

fn find<'a>(pairs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    let mut pairs = pairs.iter();
    pairs.find_map(|(found, value)| (found == name).then_some(value.as_str()))
}

fn icon(file: &links::Link, name: &str) -> Markup {
    Markup(format!(
        r##"<svg class="ink-icon" aria-hidden="true"><use href="{file}#{name}"/></svg>"##
    ))
}

/// An address within Warder, which only [`Request`] makes. A template writes it as it is, escaped.
#[derive(Clone, Debug)]
pub struct Link(pub(crate) links::Link);

impl fmt::Display for Link {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, formatter)
    }
}

/// HTML that the core made, which a template puts in as it is: askama does so by itself.
#[derive(Clone, Debug)]
pub struct Markup(String);

impl HtmlSafe for Markup {}

impl fmt::Display for Markup {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// What a page answers.
pub struct Reply(pub(crate) Replying, pub(crate) Option<SignIn>);

pub(crate) enum Replying {
    Page {
        frame: Frame,
        title: String,
        middle: String,
        status: u16,
    },
    Redirect(links::Link),
    ToSite(String),
    Failure(Failure),
    Plain {
        status: u16,
        content_type: &'static str,
        body: Vec<u8>,
    },
}

pub(crate) enum Frame {
    SignedIn,
    Split { intro: String },
}

impl Reply {
    /// A page with the navigation, for a Member. `middle` is HTML, the Extension's own, and brings its heading. Anyone who
    /// is not a Member gets it in the split frame.
    pub fn signed_in(title: &str, middle: String) -> Self {
        Self(
            Replying::Page {
                frame: Frame::SignedIn,
                title: title.to_owned(),
                middle,
                status: 200,
            },
            None,
        )
    }

    /// A page in the split frame of the page to sign in, which shows `title` as the heading and `intro` below it.
    /// `middle` is HTML, the Extension's own, and follows.
    pub fn split(title: &str, intro: &str, middle: String) -> Self {
        Self(
            Replying::Page {
                frame: Frame::Split {
                    intro: intro.to_owned(),
                },
                title: title.to_owned(),
                middle,
                status: 200,
            },
            None,
        )
    }

    /// The same, and the browser is signed in with `sign_in`, which [`super::Change::sign_in`] started.
    pub fn signing_in(mut self, sign_in: SignIn) -> Self {
        self.1 = Some(sign_in);
        self
    }

    /// The same page with another status, such as 422 for a form with mistakes. One that is no status is 500.
    pub fn with_status(mut self, new: u16) -> Self {
        if let Replying::Page { status, .. } | Replying::Plain { status, .. } = &mut self.0 {
            *status = new;
        }
        self
    }

    /// Sends the browser on to another page of Warder.
    pub fn redirect(to: Link) -> Self {
        Self(Replying::Redirect(to.0), None)
    }

    /// Sends the browser on to `address` on another site, after a form on one of the Extension's pages. Its site has to
    /// be one of [`Pages::forms_lead_to`], or the person gets the page that something went wrong.
    pub fn to_site(address: &str) -> Self {
        Self(Replying::ToSite(address.to_owned()), None)
    }

    /// The core's page that nothing is there.
    pub fn not_found() -> Self {
        Self(Replying::Failure(Failure::NotFound), None)
    }

    /// The core's page that the Member's Role does not allow it.
    pub fn forbidden() -> Self {
        Self(Replying::Failure(Failure::Forbidden), None)
    }

    /// The core's page that something went wrong. Say what in the Extension's own log.
    pub fn failed() -> Self {
        Self(Replying::Failure(Failure::Internal), None)
    }

    /// `body` as it is, such as an answer to an [`Access::OutsideCall`], a file to download or a part of a page. Only a
    /// whole page of `text/html` for a browser, which starts with `<!doctype html` or `<html`, gets a comment before and
    /// after it, which asks Cloudflare to leave email addresses alone.
    pub fn plain(status: u16, content_type: &'static str, body: impl Into<Vec<u8>>) -> Self {
        Self(
            Replying::Plain {
                status,
                content_type,
                body: body.into(),
            },
            None,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{Pages, PagesError, check, origin};

    async fn nothing(_: super::Request) -> super::Reply {
        super::Reply::not_found()
    }

    fn core() -> Vec<String> {
        [
            "GET /",
            "GET /projects/{project}/issues",
            "POST /labels/{label}",
            "ANY /api/{*address}",
        ]
        .map(str::to_owned)
        .to_vec()
    }

    fn checked(pages: Pages) -> Result<super::Sites, PagesError> {
        check(&pages, &core())
    }

    #[test]
    fn an_address_that_the_core_answers_is_refused_whatever_its_method() {
        use super::Access::Anyone;
        for clash in [
            "/",
            "/projects/1/issues",
            "/projects/{id}/issues",
            "/labels/new",
            "/api/hooks",
        ] {
            let pages = Pages::new().get(clash, Anyone, nothing);
            assert!(
                matches!(checked(pages), Err(PagesError::Clash { .. })),
                "{clash}"
            );
        }
        let pages = Pages::new()
            .get("/projects/{project}/billing", Anyone, nothing)
            .post("/projects/{project}/billing", Anyone, nothing)
            .get("/labels", Anyone, nothing)
            .get("/api", Anyone, nothing)
            .get("/billing/new", Anyone, nothing)
            .get("/billing/{invoice}", Anyone, nothing);
        assert!(checked(pages).is_ok());
    }

    #[test]
    fn an_address_that_the_router_cannot_tell_apart_is_refused() {
        use super::Access::Anyone;
        let twice = Pages::new()
            .get("/billing", Anyone, nothing)
            .get("/billing", Anyone, nothing);
        assert!(matches!(checked(twice), Err(PagesError::Twice(..))));
        let renamed = Pages::new()
            .get("/billing/{invoice}", Anyone, nothing)
            .post("/billing/{id}/pay", Anyone, nothing);
        assert!(matches!(checked(renamed), Err(PagesError::Twice(..))));
        for wrong in [
            "billing",
            "/bill{ing}",
            "/{}",
            "/a//b",
            "/a b",
            "/{Invoice}",
            "/a?b=1",
        ] {
            let pages = Pages::new().get(wrong, Anyone, nothing);
            assert!(
                matches!(checked(pages), Err(PagesError::Address(_))),
                "{wrong}"
            );
        }
    }

    #[test]
    fn a_site_is_only_a_scheme_a_host_and_a_port() {
        assert_eq!(
            origin("https://Pay.Example.com").unwrap(),
            "https://pay.example.com"
        );
        assert_eq!(
            origin("http://127.0.0.1:8080").unwrap(),
            "http://127.0.0.1:8080"
        );
        for wrong in [
            "https://pay.example.com/",
            "https://pay.example.com/checkout",
            "https://pay.example.com; script-src *",
            "https://a@pay.example.com",
            "https://pay.example.com?a",
            "javascript:alert(1)",
            "pay.example.com",
            "*",
        ] {
            assert!(origin(wrong).is_err(), "{wrong}");
        }
    }
}
