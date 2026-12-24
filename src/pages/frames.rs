//! The frames around a page's own middle: the signed-in one with the navigation, the split one of the page to sign in,
//! and the plain card. All work without JavaScript.

use std::{convert::Infallible, fmt};

use askama::{Template, filters::HtmlSafe};
use axum::{
    body::Body,
    http::{HeaderName, HeaderValue, header},
    response::{Html, IntoResponse, Response},
};
use futures_util::{StreamExt, stream};

use super::{
    access::FORM_TOKEN,
    account::PAGE as ACCOUNT,
    assets, date,
    failure::Failure,
    members::PAGE as MEMBERS,
    projects::OpenProject,
    self_health::{PAGE as SELF_HEALTH, Warning},
    theme::Theme,
    visit::{Area, Visit},
};
use crate::{
    links::Link,
    people::{Member, Role, User},
};

/// The link in the navigation that the page belongs to.
#[derive(Clone, Copy)]
pub enum Section<'a> {
    Dashboard,
    Projects,
    /// Those of all Projects.
    Issues,
    /// Those of all Projects.
    Logs,
    /// Any of its tabs.
    Organisation,
    ProjectIssues(&'a OpenProject),
    ProjectLogs(&'a OpenProject),
    ProjectCronMonitors(&'a OpenProject),
    ProjectSettings(&'a OpenProject),
}

impl<'a> Section<'a> {
    /// The Project that the page belongs to. The navigation shows its links and the switcher.
    fn project(self) -> Option<&'a OpenProject> {
        match self {
            Self::Dashboard | Self::Projects | Self::Issues | Self::Logs | Self::Organisation => {
                None
            }
            Self::ProjectIssues(open)
            | Self::ProjectLogs(open)
            | Self::ProjectCronMonitors(open)
            | Self::ProjectSettings(open) => Some(open),
        }
    }

    /// The page of another Project that the switcher leads to.
    fn same_page(self) -> &'static str {
        match self {
            Self::ProjectLogs(_) => "logs",
            Self::ProjectCronMonitors(_) => "cron-monitors",
            Self::ProjectSettings(_) => "settings",
            _ => "issues",
        }
    }
}

#[derive(Template)]
#[template(path = "frames/signed_in.html")]
struct SignedIn<'a> {
    visit: &'a Visit,
    user: &'a User,
    /// `None` outside any Organisation, where there are many.
    member: Option<&'a Member>,
    section: Option<Section<'a>>,
    title: &'a str,
    middle: &'a str,
    /// The Extension's, on its own pages.
    stylesheet: Option<&'a Link>,
    /// For an Operator on the Dashboard, when self-health needs attention.
    warning: Option<Warning>,
}

/// A link in the navigation.
struct SectionLink {
    icon: &'static str,
    name: &'static str,
    link: Link,
    /// Whether the page belongs to it.
    is_here: bool,
}

/// What the template uses. The navigation of a computer and that of a phone show the same links in different places.
impl<'a> SignedIn<'a> {
    fn new(
        visit: &'a Visit,
        user: &'a User,
        member: Option<&'a Member>,
        section: Option<Section<'a>>,
        title: &'a str,
        middle: &'a str,
    ) -> Self {
        Self {
            visit,
            user,
            member,
            section,
            title,
            middle,
            stylesheet: None,
            warning: None,
        }
    }

    fn to(
        &self,
        member: &Member,
        (icon, name, address): (&'static str, &'static str, &str),
        is_here: bool,
    ) -> SectionLink {
        SectionLink {
            icon,
            name,
            link: (self.visit.links).in_organisation(&member.organisation, address),
            is_here,
        }
    }

    fn dashboard(&self, member: &Member) -> SectionLink {
        let is_here = matches!(self.section, Some(Section::Dashboard));
        self.to(member, ("layout-dashboard", "Dashboard", "/"), is_here)
    }

    /// Those of the open Project, but for its settings, which the dock leaves out.
    fn of_project(&self, member: &Member, open: &OpenProject) -> [SectionLink; 3] {
        let to = |icon, name, page: &str, is_here| {
            self.to(member, (icon, name, &open.project.address(page)), is_here)
        };
        let here = self.section;
        [
            to(
                "triangle-alert",
                "Issues",
                "issues",
                matches!(here, Some(Section::ProjectIssues(_))),
            ),
            to(
                "scroll-text",
                "Logs",
                "logs",
                matches!(here, Some(Section::ProjectLogs(_))),
            ),
            to(
                "clock",
                "Cron Monitors",
                "cron-monitors",
                matches!(here, Some(Section::ProjectCronMonitors(_))),
            ),
        ]
    }

    fn settings_of_project(&self, member: &Member, open: &OpenProject) -> SectionLink {
        let is_here = matches!(self.section, Some(Section::ProjectSettings(_)));
        let address = open.project.address("settings");
        self.to(member, ("settings", "Settings", &address), is_here)
    }

    /// Those of every Project together.
    fn of_all(&self, member: &Member) -> [SectionLink; 3] {
        let here = self.section;
        [
            self.to(
                member,
                ("folder", "All Projects", "/projects"),
                matches!(here, Some(Section::Projects)),
            ),
            self.to(
                member,
                ("triangle-alert", "All Issues", "/issues"),
                matches!(here, Some(Section::Issues)),
            ),
            self.to(
                member,
                ("scroll-text", "All Logs", "/logs"),
                matches!(here, Some(Section::Logs)),
            ),
        ]
    }

    fn organisation(&self, member: &Member) -> SectionLink {
        let is_here = matches!(self.section, Some(Section::Organisation));
        self.to(member, ("users", "Organisation", MEMBERS), is_here)
    }

    /// Whether the page belongs to a section that is not in the dock.
    fn is_behind_more(&self) -> bool {
        matches!(
            self.section,
            Some(Section::ProjectSettings(_) | Section::Organisation)
        )
    }

    fn open(&self) -> Option<&'a OpenProject> {
        self.section.and_then(Section::project)
    }

    fn same_page(&self) -> &'static str {
        self.section.map_or("issues", Section::same_page)
    }

    fn role(&self) -> Option<Role> {
        self.member.map(|member| member.role)
    }
}

#[derive(Template)]
#[template(path = "frames/split.html")]
struct Split<'a> {
    visit: &'a Visit,
    title: &'a str,
    intro: &'a str,
    middle: &'a str,
    /// The Extension's, on its own pages.
    stylesheet: Option<&'a Link>,
}

#[derive(Template)]
#[template(path = "frames/card.html")]
struct Card<'a> {
    visit: &'a Visit,
    title: &'a str,
    middle: &'a str,
    stylesheet: Option<&'a Link>,
}

#[derive(Template)]
#[template(path = "failure.html")]
struct FailureText<'a> {
    visit: &'a Visit,
    /// The title and the explanation, where the frame does not show them.
    heading: Option<(&'a str, &'a str)>,
}

/// A page for a Member, with the navigation. `middle` brings its own heading.
pub fn signed_in(
    visit: &Visit,
    member: &Member,
    section: Option<Section<'_>>,
    title: &str,
    middle: &impl Template,
) -> Result<Response, Failure> {
    signed_in_around(visit, member, section, title, &middle.render()?, None)
}

/// The same around a middle that is drawn already, with `stylesheet` after the core's.
pub fn signed_in_around(
    visit: &Visit,
    member: &Member,
    section: Option<Section<'_>>,
    title: &str,
    middle: &str,
    stylesheet: Option<&Link>,
) -> Result<Response, Failure> {
    let shown = shown(visit, member);
    let page = SignedIn {
        stylesheet,
        ..SignedIn::new(visit, &member.user, shown, section, title, middle)
    };
    finish(visit, &page)
}

/// The Dashboard, with the `warning` that self-health needs attention among its banners.
pub fn dashboard(
    visit: &Visit,
    member: &Member,
    warning: Option<Warning>,
    middle: &impl Template,
) -> Result<Response, Failure> {
    let (shown, section) = (shown(visit, member), Some(Section::Dashboard));
    let middle = &middle.render()?;
    let page = SignedIn {
        warning,
        ..SignedIn::new(visit, &member.user, shown, section, "Dashboard", middle)
    };
    finish(visit, &page)
}

/// The same for a User outside any Organisation, where there are many: the navigation has only its top and the account
/// menu.
pub fn outside_around(
    visit: &Visit,
    user: &User,
    title: &str,
    middle: &str,
    stylesheet: Option<&Link>,
) -> Result<Response, Failure> {
    let page = SignedIn {
        stylesheet,
        ..SignedIn::new(visit, user, None, None, title, middle)
    };
    finish(visit, &page)
}

/// A page about the User alone, such as their Account, in the frame of the Organisation that the request is in, if any:
/// where there is one, that one, and where there are many, mostly none.
pub fn of_user(
    visit: &Visit,
    user: &User,
    title: &str,
    middle: &impl Template,
) -> Result<Response, Failure> {
    let member = visit.member().filter(|_| visit.area != Area::Outside);
    let middle = &middle.render()?;
    let page = SignedIn::new(visit, user, member, None, title, middle);
    finish(visit, &page)
}

/// The Member whose Organisation the frame shows: none outside any Organisation, where there are many.
fn shown<'a>(visit: &Visit, member: &'a Member) -> Option<&'a Member> {
    (visit.area != Area::Outside).then_some(member)
}

/// Tells nginx, and proxies that follow it, to pass on each part of an answer at once.
pub const UNBUFFERED: (HeaderName, HeaderValue) = (
    HeaderName::from_static("x-accel-buffering"),
    HeaderValue::from_static("no"),
);

/// The same, for a page whose last part can take long. The browser gets and shows everything up to there at once,
/// also without a script, and `last` once it is there. `middle` may leave elements open that `last` closes.
///
/// The check of the request was before, so `last` must ask again whether the Member may see what it has.
pub fn signed_in_with_last(
    visit: &Visit,
    member: &Member,
    section: Option<Section<'_>>,
    title: &str,
    middle: &impl Template,
    last: impl Future<Output = String> + Send + 'static,
) -> Result<Response, Failure> {
    let middle = &middle.render()?;
    let shown = shown(visit, member);
    let page = SignedIn::new(visit, &member.user, shown, section, title, middle);
    let mut start = page.render()?;
    // The end of what holds the middle. Nothing after it comes from a person or an SDK without being escaped.
    let end = start.rfind("</div>\n</main>").expect("the frame has it");
    let end = start.split_off(end);
    let last = async move { last.await + &end };
    let parts = stream::iter([start]).chain(stream::once(last));
    let parts = Body::from_stream(parts.map(Ok::<_, Infallible>));
    let html = HeaderValue::from_static("text/html; charset=utf-8");
    let mut response = ([(header::CONTENT_TYPE, html), UNBUFFERED], parts).into_response();
    visit.keep_token(&mut response);
    Ok(response)
}

/// A page outside the Organisation, such as the one to sign in. The frame shows `title` as the
/// heading and `intro` below it, and `middle` follows.
pub fn split(
    visit: &Visit,
    title: &str,
    intro: &str,
    middle: &impl Template,
) -> Result<Response, Failure> {
    split_around(visit, title, intro, &middle.render()?, None)
}

/// The same around a middle that is drawn already, with `stylesheet` after the core's.
pub fn split_around(
    visit: &Visit,
    title: &str,
    intro: &str,
    middle: &str,
    stylesheet: Option<&Link>,
) -> Result<Response, Failure> {
    let page = Split {
        visit,
        title,
        intro,
        middle,
        stylesheet,
    };
    finish(visit, &page)
}

/// A page for whoever follows a link in an email and may not use Warder, as the one that stops the emails to an address:
/// a plain card, with `title` as its heading, and `middle` below it.
pub fn card(visit: &Visit, title: &str, middle: &impl Template) -> Result<Response, Failure> {
    let middle = middle.render()?;
    let page = Card {
        visit,
        title,
        middle: &middle,
        stylesheet: None,
    };
    finish(visit, &page)
}

/// The page for a failure, in the frame that fits who is signed in.
pub fn failure(visit: &Visit, failure: Failure) -> Response {
    let title = failure.title();
    let explanation = failure.explanation(visit.links.base().origin());
    // Whoever still has to set up 2FA can open nothing in the navigation.
    let member = visit.member().filter(|member| !member.must_set_up_2fa());
    let drawn = match member {
        Some(member) => {
            let heading = Some((title, explanation.as_str()));
            let middle = FailureText { visit, heading };
            signed_in(visit, member, None, title, &middle)
        }
        None => {
            let heading = None;
            let middle = FailureText { visit, heading };
            split(visit, title, &explanation, &middle)
        }
    };
    match drawn {
        Ok(page) => (failure.status(), page).into_response(),
        Err(_) => (failure.status(), title).into_response(),
    }
}

fn finish(visit: &Visit, page: &impl Template) -> Result<Response, Failure> {
    let mut response = Html(page.render()?).into_response();
    visit.keep_token(&mut response);
    Ok(response)
}

/// HTML that templates put in as it is.
#[derive(Debug)]
pub struct Markup(String);

impl Markup {
    pub fn empty() -> Self {
        Self(String::new())
    }

    /// The icon `name` of the file of symbols at `file`. It says nothing to a screen reader, so words go beside it.
    pub fn icon(file: &crate::links::Link, name: &str) -> Self {
        Self(format!(
            r##"<svg class="ink-icon" aria-hidden="true"><use href="{file}#{name}"/></svg>"##
        ))
    }
}

impl HtmlSafe for Markup {}

impl fmt::Display for Markup {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// What templates use.
impl Visit {
    /// One of the icons in `assets/icons.svg`. It says nothing to a screen reader, so words go
    /// beside it.
    pub fn icon(&self, name: &str) -> Markup {
        Markup::icon(&self.asset("icons.svg"), name)
    }

    /// The icon in front of an alert or a banner with this `data-status`.
    pub fn icon_of_status(&self, status: &str) -> Markup {
        self.icon(match status {
            "success" => "circle-check",
            "warning" => "triangle-alert",
            "error" => "circle-x",
            _ => "info",
        })
    }

    /// The hidden field that every form needs. Without it, the form is refused.
    pub fn form_token(&self) -> Markup {
        let token = self.token.for_forms();
        Markup(format!(
            r#"<input type="hidden" name="{FORM_TOKEN}" value="{token}">"#
        ))
    }

    /// The address of a file of `assets/` that is in the binary, by its path there.
    pub fn asset(&self, file: &str) -> crate::links::Link {
        self.links.of_installation(assets::address(file))
    }

    fn themes(&self) -> [(Theme, &'static str, &'static str); 3] {
        [
            (Theme::System, "monitor", "System theme"),
            (Theme::Light, "sun", "Light theme"),
            (Theme::Dark, "moon", "Dark theme"),
        ]
    }
}
