//! The pages that an Extension adds (ADR 0019): the core checks each request as it checks its own, puts the frame around
//! the middle that the Extension renders, and serves its stylesheet and icons.

use std::sync::Arc;

use askama::Template;
use axum::{
    body::to_bytes,
    extract::{FromRequestParts, RawPathParams, Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use url::form_urlencoded;

use super::{
    App, CONTENT_SECURITY_POLICY, FORM_TOKEN,
    access::{self, Routes},
    assets::{Served, with_hash},
    failure::Failure,
    frames::{self, Section},
    organisation::Tabs,
    places::Filling,
    redirect,
    visit::{Area, Visit, start_session},
};
use crate::{
    client::Client,
    extension::{
        Core, Extension, Organisations,
        pages::{self, Frame, Page, Pages, Replying, Sites},
    },
    links::{Link, Links},
    people::Member,
};

/// The most that another server may send to one of the Extension's addresses, in bytes.
const LARGEST_CALL: usize = 1024 * 1024;

/// What the core's frames have around their body, for a whole page that the Extension draws itself: Cloudflare then leaves
/// the email addresses between them as they are. Its script that shows them again is not allowed by the policy.
const EMAIL_OFF: &[u8] = b"<!--email_off-->";
const EMAIL_ON: &[u8] = b"<!--/email_off-->";

/// The `body` of a plain reply as it is sent: a whole page of HTML for a browser has those two around it, and everything
/// else stays byte for byte.
fn plain_body(access: pages::Access, content_type: &str, body: Vec<u8>) -> Vec<u8> {
    if access == pages::Access::OutsideCall {
        return body;
    }
    let media_type = content_type.split(';').next().unwrap_or_default();
    // A byte order mark counts only as the very first thing, so it stays there.
    let (mark, page) = match body.strip_prefix(b"\xef\xbb\xbf") {
        Some(page) => (&body[..3], page),
        None => (&body[..0], &body[..]),
    };
    let start = page.trim_ascii_start();
    let is_whole = [&b"<!doctype html"[..], b"<html"].iter().any(|tag| {
        start
            .get(..tag.len())
            .is_some_and(|it| it.eq_ignore_ascii_case(tag))
    });
    match is_whole && media_type.trim().eq_ignore_ascii_case("text/html") {
        true => [mark, EMAIL_OFF, page, EMAIL_ON].concat(),
        false => body,
    }
}

/// What the Extension adds of pages, ready to answer.
pub struct Added {
    pages: Vec<Page>,
    stylesheet: Option<Asset>,
    icons: Option<Asset>,
    /// The origins of the sites that its forms may lead to.
    sites: Vec<String>,
    /// The content security policy of its pages, which lets forms lead there.
    policy: HeaderValue,
    /// `None` only where there are no pages.
    core: Option<Core>,
    /// What it puts into the places of the core's pages.
    pub places: Filling,
    /// Where `/` sends a User who belongs to no Organisation, where there are many.
    pub without_any: Option<&'static str>,
}

/// A file that the Extension passed, which is served as the core's are.
struct Asset {
    /// The last part of its address, with a hash of its content.
    name: String,
    served: Served,
}

impl Asset {
    fn new(stem: &str, extension: &str, content: &'static str) -> Self {
        Self {
            name: format!("{}.{extension}", with_hash(stem, [content.as_bytes()])),
            served: Served::new(extension, content.as_bytes()),
        }
    }
}

impl Added {
    /// No pages, for the tests of the check.
    #[cfg(test)]
    pub fn none() -> Self {
        Self {
            pages: Vec::new(),
            stylesheet: None,
            icons: None,
            sites: Vec::new(),
            policy: HeaderValue::from_static(CONTENT_SECURITY_POLICY),
            core: None,
            places: Filling::new(
                Arc::new(crate::extension::NoExtension),
                Vec::new(),
                Vec::new(),
                None,
            ),
            without_any: None,
        }
    }

    /// `pages` of `extension`, which lists `sites`, as [`pages::check`] gave them.
    pub(crate) fn new(
        pages: Pages,
        sites: Sites,
        core: Core,
        extension: Arc<dyn Extension>,
        links: &Links,
    ) -> Self {
        let form_action = ["form-action 'self'".to_owned()].into_iter();
        let form_action: Vec<_> = form_action.chain(sites.forms.iter().cloned()).collect();
        let icons = pages
            .icons
            .map(|svg| Asset::new("extension-icons", "svg", svg));
        let own_icons = icons
            .as_ref()
            .map(|icons| links.of_installation(&format!("/assets/{}", icons.name)));
        let policy = CONTENT_SECURITY_POLICY.replace("form-action 'self'", &form_action.join(" "));
        let without_any = match extension.organisations() {
            Organisations::One => None,
            Organisations::Many { without_any } => Some(without_any),
        };
        let places = Filling::new(extension, sites.links, pages.pages.clone(), own_icons);
        Self {
            pages: pages.pages,
            stylesheet: pages
                .stylesheet
                .map(|css| Asset::new("extension", "css", css)),
            icons,
            sites: sites.forms,
            policy: HeaderValue::try_from(policy).expect("checked sites are plain ASCII"),
            core: Some(core),
            places,
            without_any,
        }
    }

    /// The file that is served as `name`, if it is one of the Extension's.
    pub fn asset(&self, name: &str) -> Option<&Served> {
        let assets = [&self.stylesheet, &self.icons].into_iter().flatten();
        let mut assets = assets.filter(|asset| asset.name == name);
        assets.next().map(|asset| &asset.served)
    }

    fn link(app: &App, asset: Option<&Asset>) -> Option<Link> {
        asset.map(|asset| {
            app.links
                .of_installation(&format!("/assets/{}", asset.name))
        })
    }

    /// Adds the pages to `routes`, each with the core's check in front.
    pub fn route(self: &Arc<Self>, mut routes: Routes) -> Routes {
        for (index, page) in self.pages.iter().enumerate() {
            let added = self.clone();
            let handler = move |State(app): State<App>, request: Request| async move {
                added.answer(&app, &added.pages[index], request).await
            };
            let access = match page.access {
                pages::Access::Anyone => access::Access::Anyone,
                pages::Access::SignedIn => access::Access::SignedIn,
                pages::Access::Member(role) => access::Access::Member(role),
                pages::Access::Operator => access::Access::Operator,
                pages::Access::OutsideCall => access::Access::OutsideCall,
            };
            routes = match page.method {
                pages::Method::Get => routes.get(page.address, access, handler),
                pages::Method::Post => routes.post(page.address, access, handler),
            };
        }
        routes
    }

    async fn answer(&self, app: &App, page: &Page, request: Request) -> Response {
        let (mut parts, body) = request.into_parts();
        let is_outside = page.access == pages::Access::OutsideCall;
        let Ok(body) = to_bytes(body, LARGEST_CALL).await else {
            return match is_outside {
                true => StatusCode::PAYLOAD_TOO_LARGE.into_response(),
                false => Failure::FormTooLarge.into_response(),
            };
        };
        let parameters = RawPathParams::from_request_parts(&mut parts, app).await;
        let parameters = parameters.map(|parameters| {
            let pairs = parameters.iter();
            pairs
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .collect()
        });
        let query = parts.uri.query().unwrap_or_default();
        let query = form_urlencoded::parse(query.as_bytes())
            .into_owned()
            .collect();
        let is_form = parts.headers.get(header::CONTENT_TYPE).is_some_and(|it| {
            it.as_bytes()
                .starts_with(b"application/x-www-form-urlencoded")
        });
        let fields = match is_form && parts.method == Method::POST {
            true => form_urlencoded::parse(&body).into_owned(),
            false => form_urlencoded::parse(b"").into_owned(),
        };
        let fields = fields.filter(|(name, _)| name != FORM_TOKEN).collect();
        let visit = match (is_outside, parts.extensions.get::<Visit>()) {
            (true, _) => Visit::signed_out(app, &parts),
            (false, Some(visit)) => visit.clone(),
            (false, None) => match Visit::load(app, &parts).await {
                Ok(mut visit) => {
                    visit.fill_places(app, &parts.uri).await;
                    visit
                }
                Err(failure) => return failure.into_response(),
            },
        };
        // Whoever still has to set up 2FA may open nothing else, so to a page for anyone they are signed out.
        let must_set_up_2fa = visit.member().is_some_and(|it| it.must_set_up_2fa());
        // Outside any Organisation, where there are many, only an Operator's page has a Member: the one that makes them
        // an Operator, which the check found.
        let member = match (visit.area, page.access) {
            (Area::Outside, pages::Access::Operator) => parts.extensions.get::<Member>().cloned(),
            _ => visit.member().filter(|_| !must_set_up_2fa).cloned(),
        };
        let user = visit.session.as_ref().filter(|_| !must_set_up_2fa);
        let user = user.map(|session| session.user.clone());
        let core = self.core.clone().expect("a server with pages has the core");
        let Some(&Client(client)) = parts.extensions.get::<Client>() else {
            tracing::error!("a request without the address of its client");
            return Failure::Internal.into_response();
        };
        let is_operator = match visit.area {
            Area::Outside => visit.is_operator,
            Area::One | Area::Organisation => {
                member.as_ref().is_some_and(|it| app.people.is_operator(it))
            }
        };
        let tabs = match &member {
            Some(member) => {
                let tabs = Tabs {
                    visit: &visit,
                    member,
                    is_operator,
                    open: None,
                };
                match tabs.render() {
                    Ok(tabs) => Some(tabs),
                    Err(error) => return Failure::from(error).into_response(),
                }
            }
            None => None,
        };
        let asked = pages::Request {
            method: page.method,
            parameters: parameters.unwrap_or_default(),
            query,
            fields,
            body: body.to_vec(),
            headers: parts.headers.clone(),
            client,
            signed_in: visit.session.is_some() && !must_set_up_2fa,
            is_operator,
            user: user.clone(),
            member: member.clone(),
            links: app.links.clone(),
            form_token: visit.token.for_forms(),
            token: visit.token.clone(),
            icons: visit.asset("icons.svg"),
            own_icons: Self::link(app, self.icons.as_ref()),
            tabs,
            core,
        };
        let reply = (page.handler)(asked).await;
        let mut response = match reply.0 {
            Replying::Page {
                frame,
                title,
                middle,
                status,
            } => {
                let stylesheet = Self::link(app, self.stylesheet.as_ref());
                let stylesheet = stylesheet.as_ref();
                let drawn = match (frame, &member) {
                    (Frame::SignedIn, Some(member)) => {
                        // A page that one of the Extension's tabs leads to is in the Organisation's area.
                        let section = visit
                            .places()
                            .has_tab_here(is_operator)
                            .then_some(Section::Organisation);
                        frames::signed_in_around(
                            &visit, member, section, &title, &middle, stylesheet,
                        )
                    }
                    (Frame::SignedIn, None) => match &user {
                        // Outside any Organisation, where there are many.
                        Some(user) if visit.area == Area::Outside => {
                            frames::outside_around(&visit, user, &title, &middle, stylesheet)
                        }
                        _ => frames::split_around(&visit, &title, "", &middle, stylesheet),
                    },
                    (Frame::Split { intro }, _) => {
                        frames::split_around(&visit, &title, &intro, &middle, stylesheet)
                    }
                };
                let mut page = match drawn {
                    Ok(page) => page,
                    Err(failure) => return failure.into_response(),
                };
                *page.status_mut() =
                    StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
                let policy = self.policy.clone();
                page.headers_mut()
                    .insert(header::CONTENT_SECURITY_POLICY, policy);
                page
            }
            Replying::Redirect(link) => redirect(&link),
            Replying::ToSite(address) => self.to_site(&address),
            Replying::Failure(failure) => failure.into_response(),
            Replying::Plain {
                status,
                content_type,
                body,
            } => {
                let status = StatusCode::from_u16(status);
                let status = status.unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
                let body = plain_body(page.access, content_type, body);
                (status, [(header::CONTENT_TYPE, content_type)], body).into_response()
            }
        };
        if let Some(sign_in) = reply.1 {
            start_session(&app.links, &mut response, &sign_in.0);
        }
        response
    }

    /// Sends the browser on to `address`, if its site is one that the Extension's forms may lead to.
    fn to_site(&self, address: &str) -> Response {
        let Some((url, origin)) = pages::origin_of(address) else {
            tracing::error!("the Extension sent a browser to what is no address of a site");
            return Failure::Internal.into_response();
        };
        if !self.sites.contains(&origin) {
            tracing::error!(
                site = origin,
                "the Extension sent a browser to a site that its forms may not lead to"
            );
            return Failure::Internal.into_response();
        }
        let location = HeaderValue::try_from(url.as_str()).expect("an address is plain ASCII");
        (StatusCode::SEE_OTHER, [(header::LOCATION, location)]).into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::{pages::Access, plain_body};

    #[test]
    fn only_a_whole_html_page_for_a_browser_is_changed() {
        let html = "text/html; charset=utf-8";
        let sent = |access, content_type, body: &str| {
            String::from_utf8(plain_body(access, content_type, body.into())).unwrap()
        };
        for (mark, page) in [
            ("", "<!DOCTYPE html><p>a@example.com"),
            ("", "\n <HTML lang=en></HTML>\n"),
            ("\u{feff}", "\n<!doctype html>"),
        ] {
            assert_eq!(
                sent(Access::Anyone, html, &format!("{mark}{page}")),
                format!("{mark}<!--email_off-->{page}<!--/email_off-->")
            );
        }
        let page = "<!doctype html><p>a@example.com";
        for (access, content_type, body) in [
            (Access::Anyone, html, "<p>a@example.com</p>"),
            (Access::Anyone, html, "\u{feff}"),
            (Access::Anyone, "text/plain", page),
            (Access::OutsideCall, html, page),
        ] {
            assert_eq!(sent(access, content_type, body), body);
        }
    }
}
