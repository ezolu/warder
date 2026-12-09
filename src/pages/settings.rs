//! The settings of the Organisation, which its Owners change.

use askama::Template;
use axum::{Form, extract::State, response::Response};
use serde::Deserialize;

use super::{
    App, date,
    failure::Failure,
    frames::{self, Section},
    members::PAGE as MEMBERS,
    organisation::{Tab, Tabs},
    redirect,
    visit::Visit,
};
use crate::{links::Link, people::Member};

/// The address of the page.
pub const PAGE: &str = "/organisation/settings";

/// Where the form about 2FA is sent to.
pub const TWO_FACTOR: &str = "/organisation/2fa";

/// Where the Operator mutes and resumes all Notifications.
pub const NOTIFICATIONS: &str = "/organisation/notifications";

/// How many of those without 2FA the page names.
const MOST_NAMED: usize = 5;

#[derive(Deserialize)]
pub struct Fields {
    required: bool,
}

#[derive(Deserialize)]
pub struct Muting {
    muted: bool,
}

#[derive(Template)]
#[template(path = "organisation/settings.html")]
struct Settings<'a> {
    visit: &'a Visit,
    member: &'a Member,
    tabs: Tabs<'a>,
    members: Vec<Member>,
    /// Since when all Notifications are muted, if they are.
    muted_since: Option<jiff::Timestamp>,
}

/// What the template uses.
impl Settings<'_> {
    fn to(&self, address: &str) -> Link {
        let links = &self.visit.links;
        links.in_organisation(&self.member.organisation, address)
    }

    fn without_2fa(&self) -> impl Iterator<Item = &Member> {
        self.members.iter().filter(|member| !member.user.uses_2fa)
    }

    /// Who has no 2FA, as in "Amira, Colin and 3 others".
    fn names_without_2fa(&self) -> String {
        let mut names: Vec<_> = self.without_2fa().map(|it| it.user.name.clone()).collect();
        if names.len() > MOST_NAMED {
            let others = names.len() - (MOST_NAMED - 1);
            names.truncate(MOST_NAMED - 1);
            names.push(format!("{others} others"));
        }
        match names.split_last() {
            Some((last, [])) => last.clone(),
            Some((last, names)) => format!("{} and {last}", names.join(", ")),
            None => String::new(),
        }
    }
}

pub async fn page(
    State(app): State<App>,
    visit: Visit,
    member: Member,
) -> Result<Response, Failure> {
    let middle = Settings {
        visit: &visit,
        member: &member,
        tabs: Tabs {
            visit: &visit,
            member: &member,
            open: Tab::Settings,
        },
        members: app.people.members(&member.organisation).await?,
        muted_since: app.channels.muted_since(),
    };
    let section = Some(Section::Organisation);
    frames::signed_in(&visit, &member, section, "Settings", &middle)
}

pub async fn require_2fa(
    State(app): State<App>,
    member: Member,
    Form(Fields { required }): Form<Fields>,
) -> Result<Response, Failure> {
    app.people.require_2fa(&member, required).await?;
    let page = app.links.in_organisation(&member.organisation, PAGE);
    Ok(redirect(&page))
}

/// Only for an Operator, who runs the installation (ADR 0018). In Warder's own binary, each Owner is one.
pub async fn mute_notifications(
    State(app): State<App>,
    member: Member,
    Form(Muting { muted }): Form<Muting>,
) -> Result<Response, Failure> {
    app.channels.mute(&member, muted).await?;
    let page = app.links.in_organisation(&member.organisation, PAGE);
    Ok(redirect(&page))
}
