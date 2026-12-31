//! What each Role may open and do: every address that Warder answers, tried by each Role and by someone who is not
//! signed in.
//!
//! The rights are those of the table in ADR 0010, which the test reads. A new address goes into [`pages`], or into
//! [`STEPS`] if a form is sent to it, with the line of that table that it falls under.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::json;

use crate::support::{
    authenticator::{Authenticator, set_up_2fa},
    browser::{Browser, Page},
    extension::TestExtension,
    mail::MailServer,
    people::{PASSWORD, accept, invite, join, row_of, set_up, shown_link, sign_in},
    process::recovery_link,
    sdk::{Sdk, create_project, event_id, log, open_until_it_shows, open_until_listed},
    server::TestServer,
};

const ADR: &str =
    include_str!("../../docs/adr/0010-one-organisation-with-members-in-four-fixed-roles.md");

/// Who may open an address.
#[derive(Clone, Copy, PartialEq)]
enum Who {
    /// Also someone who is not signed in.
    Anyone,
    EveryMember,
    /// A Role and those above it, for an Extension's page, which the ADR does not list.
    AtLeast(&'static str),
    /// Those with a tick in the line of the ADR's table that starts with this.
    Those(&'static str),
}

const READ: Who = Who::Those("Read Issues, Logs, Cron Monitors and the Dashboard");
const SEE_MEMBERS: Who = Who::Those("See the list of Members");
const WORK: Who = Who::Those("Resolve, Mute and Label Issues; save searches");
const RUN_PROJECTS: Who = Who::Those("Create Projects, change their settings, rotate and revoke");
const MANAGE_CRON_MONITORS: Who = Who::Those("Manage Channels, Alert rules and Cron Monitors");
const MANAGE_CHANNELS: Who = MANAGE_CRON_MONITORS;
const MANAGE_MEMBERS: Who = Who::Those("Invite and remove Members below Owner");
const TURN_OFF_2FA: Who = Who::Those("See open Invitations and which Members use 2FA");
const CHANGE_ORGANISATION: Who = Who::Those("Delete a Project, make or remove Owners, change");
const RUN_INSTALLATION: Who = Who::Those("Run the installation");
const OWN_NOTIFICATIONS: Who = Who::Those("Set their own notification preferences");

impl Who {
    fn may(self, role: &str) -> bool {
        const ROLES: [&str; 4] = ["Viewer", "Contributor", "Admin", "Owner"];
        let rank = |role| ROLES.iter().position(|it| *it == role).unwrap();
        let right = match self {
            Self::Those(right) => right,
            Self::AtLeast(least) => return rank(role) >= rank(least),
            Self::Anyone | Self::EveryMember => return true,
        };
        let cells = |line: &'static str| line.split('|').map(str::trim).collect::<Vec<_>>();
        let mut table = ADR.lines().filter(|line| line.starts_with('|')).map(cells);
        let roles = table.next().unwrap();
        let column = roles.iter().position(|it| *it == role).unwrap();
        let mut lines = table.filter(|cells| cells[1].starts_with(right));
        let line = lines.next();
        let line = line.unwrap_or_else(|| panic!("the ADR has no right {right:?}"));
        assert!(lines.next().is_none(), "the ADR has {right:?} twice");
        match line[column] {
            "✓" => true,
            "–" => false,
            other => panic!("the ADR says {other:?} about {right:?}"),
        }
    }
}

const ISSUE: &str = "/projects/1/issues/1";
const ALL_ISSUES: &str = "/issues?state=all";
const ISSUES: &str = "/projects/1/issues?state=all";
const LOGS: &str = "/projects/1/logs?q=card";
const SETTINGS: &str = "/projects/1/settings";
const NOTIFICATIONS: &str = "/projects/1/notifications";
const PENDING: &str = "/projects?show=pending";

/// What someone types: the names of the fields, and their values.
type Typed = &'static [(&'static str, &'static str)];

/// Something that a person does: the address that it is sent to, who may, the page that has the form, its button, and
/// what they type.
type Step = (&'static str, Who, &'static str, &'static str, Typed);

/// Together they leave what the next Role needs as it was. The last one ends the session.
#[rustfmt::skip]
const STEPS: &[Step] = &[
    ("POST /projects", RUN_PROJECTS, "/projects", "Create Project", &[("name", "Till")]),
    ("POST /projects/{project}/settings", RUN_PROJECTS, SETTINGS, "Save name", &[("name", "Shop")]),
    ("POST /projects/{project}/rate-limit", RUN_PROJECTS, SETTINGS, "Save limit", &[("rate_limit", "50")]),
    ("POST /projects/{project}/keys/{key}/rotate", RUN_PROJECTS, SETTINGS, "Rotate key", &[]),
    ("POST /projects/{project}/keys/{key}/revoke", RUN_PROJECTS, SETTINGS, "Revoke key", &[]),
    ("POST /projects/{project}/keys", RUN_PROJECTS, SETTINGS, "Create key", &[]),
    ("POST /projects/{project}/archive", RUN_PROJECTS, SETTINGS, "Archive Project", &[]),
    ("POST /projects/{project}/unarchive", RUN_PROJECTS, SETTINGS, "Unarchive Project", &[]),
    ("POST /projects/{project}/delete", CHANGE_ORGANISATION, SETTINGS, "Delete Project",
        &[("name", "Shop"), ("password", PASSWORD)]),
    ("POST /projects/{project}/restore", CHANGE_ORGANISATION, PENDING, "Restore", &[]),
    ("POST /issues", READ, ALL_ISSUES, "Search", &[("q", "broke")]),
    ("POST /projects/{project}/issues", READ, ISSUES, "Search", &[("q", "broke")]),
    ("POST /issues/state", WORK, ALL_ISSUES, "Resolve selected", &[("issue", "1:1")]),
    ("POST /projects/{project}/issues/state", WORK, ISSUES, "Open selected", &[("issue", "1:1")]),
    ("POST /projects/{project}/issues/{issue}/state", WORK, ISSUE, "Mute forever", &[]),
    ("POST /projects/{project}/issues/{issue}/state", WORK, ISSUE, "End Mute", &[]),
    ("POST /projects/{project}/issues/{issue}/state", WORK, ISSUE, "Resolve now", &[]),
    ("POST /projects/{project}/issues/{issue}/state", WORK, ISSUE, "Open again", &[]),
    ("POST /projects/{project}/issues/{issue}/labels", WORK, ISSUE, "Add Label", &[("name", "Card")]),
    ("POST /labels/{label}", WORK, "/labels", "Save name", &[("name", "Cards")]),
    ("POST /projects/{project}/issues/{issue}/labels/{label}/remove", WORK, ISSUE, "Remove Label", &[]),
    ("POST /labels/{label}/delete", WORK, "/labels", "Delete Label", &[]),
    ("POST /logs", READ, "/logs", "Search", &[("q", "card")]),
    ("POST /projects/{project}/logs", READ, LOGS, "Search", &[("q", "card")]),
    ("POST /logs/saved", WORK, "/logs?q=card", "Save search", &[("name", "Cards")]),
    ("POST /logs/saved/{saved}/delete", WORK, "/logs?q=card", "Delete saved search", &[]),
    ("POST /projects/{project}/logs/saved", WORK, LOGS, "Save search", &[("name", "Cards")]),
    ("POST /projects/{project}/logs/saved/{saved}/delete", WORK, LOGS, "Delete saved search", &[]),
    ("POST /members/invitations", MANAGE_MEMBERS, "/members", "Create Invitation",
        &[("email", "hana@example.com"), ("role", "viewer")]),
    ("POST /members/invitations/{invitation}/resend", MANAGE_MEMBERS, "/members", "New link", &[]),
    ("POST /members/invitations/{invitation}/revoke", MANAGE_MEMBERS, "/members", "Revoke Invitation", &[]),
    ("POST /members/{member}/role", MANAGE_MEMBERS, "/members", "Save Role", &[("role", "viewer")]),
    ("POST /members/{member}/remove", MANAGE_MEMBERS, "/members", "Remove Member", &[]),
    ("POST /account/name", Who::EveryMember, "/account", "Save name", &[("name", "Zoe")]),
    ("POST /account/notifications", OWN_NOTIFICATIONS, "/account", "Save choice", &[]),
    ("POST /account/password", Who::EveryMember, "/account", "Change password",
        &[("current_password", PASSWORD), ("new_password", PASSWORD)]),
    ("POST /sign-out", Who::EveryMember, "/", "Sign out", &[]),
];

/// The address for leaving, which each Role does at the very end, signed in again.
const LEAVE: &str = "POST /members/leave";

/// The addresses for changing one's email address, which needs a mail server, and a link that works only for the one who
/// asked for it. [`each_role_changes_their_own_address`] tries them.
const ADDRESS: [&str; 3] = [
    "POST /account/email",
    "GET /account/email/{link}",
    "POST /account/email/{link}",
];

/// Addresses for 2FA that need a password or a code of the moment. [`each_role_uses_2fa_and_some_manage_it`] tries them.
#[rustfmt::skip]
const TWO_FACTOR: [(&str, Who); 7] = [
    ("GET /sign-in/code", Who::Anyone),
    ("POST /sign-in/code", Who::Anyone),
    ("POST /account/2fa", Who::EveryMember),
    ("POST /account/2fa/codes", Who::EveryMember),
    ("POST /account/2fa/off", Who::EveryMember),
    ("POST /members/{member}/2fa/off", TURN_OFF_2FA),
    ("POST /organisation/2fa", CHANGE_ORGANISATION),
];

/// What is done with a Cron Monitor, each with its button and what is typed. Each needs one that still expects runs or is
/// not deleted. [`each_role_manages_cron_monitors_or_only_reads_them`] tries them, in this order.
#[rustfmt::skip]
const CRON_MONITORS: [(&str, &str, Typed); 4] = [
    ("POST /projects/{project}/cron-monitors", "Create Cron Monitor", &[("slug", "report"), ("crontab", "@daily")]),
    ("POST /projects/{project}/cron-monitors/{monitor}/settings", "Save name", &[("name", "Nightly")]),
    ("POST /projects/{project}/cron-monitors/{monitor}/stop", "Stop expecting runs", &[]),
    ("POST /projects/{project}/cron-monitors/{monitor}/delete", "Delete Cron Monitor", &[]),
];

/// What is done with a Channel, in the same way. The page with the forms is only for those who may.
/// [`each_role_manages_channels_or_does_not_see_them`] tries them, in this order.
#[rustfmt::skip]
const CHANNELS: [(&str, &str, Typed); 6] = [
    ("POST /projects/{project}/channels", "Add webhook Channel", &[("name", "Other"), ("address", "https://example.com/")]),
    ("POST /projects/{project}/channels/{channel}/settings", "Save Channel", &[("name", "Changed")]),
    ("POST /projects/{project}/channels/{channel}/secret", "Make new secret", &[]),
    ("POST /projects/{project}/channels/{channel}/test", "Send test", &[]),
    ("POST /projects/{project}/channels/{channel}/state", "Turn off", &[]),
    ("POST /projects/{project}/channels/{channel}/delete", "Delete Channel", &[]),
];

/// Where a Channel's address is asked again to confirm. Only an email Channel that waits for its address offers it, where
/// there are many Organisations, so it is sent without being offered.
const ASK_AGAIN: &str = "POST /projects/{project}/channels/{channel}/ask";

/// What is done with an Alert rule, in the same way, on the same page.
#[rustfmt::skip]
const ALERT_RULES: [(&str, &str, Typed); 4] = [
    ("POST /projects/{project}/alert-rules", "Save new Alert rule", &[("name", "Other")]),
    ("POST /projects/{project}/alert-rules/{rule}/settings", "Save Alert rule", &[("name", "Changed")]),
    ("POST /projects/{project}/alert-rules/{rule}/state", "Turn off the Alert rule", &[]),
    ("POST /projects/{project}/alert-rules/{rule}/delete", "Delete Alert rule", &[]),
];

/// Where the Operator mutes and resumes all Notifications. [`only_an_operator_mutes_all_notifications`] tries it.
const MUTE_ALL: &str = "POST /organisation/notifications";

/// Where the Operator sets the Retention periods and the limits that protect the disk, each with its button and what is
/// typed. [`only_an_operator_sets_how_long_data_is_kept_and_the_disk_limits`] tries them.
#[rustfmt::skip]
const KEEPING: [(&str, &str, Typed); 2] = [
    ("POST /organisation/retention", "Save Retention periods", &[("event_days", "60"), ("log_days", "14")]),
    ("POST /organisation/disk", "Save disk limits", &[("free_space_floor", "2"), ("log_disk_cap", "")]),
];

/// Where the Operator sets the mail server and turns email off. [`only_an_operator_sets_the_mail_server`] tries them.
const SMTP: &str = "POST /organisation/smtp";
const SMTP_OFF: &str = "POST /organisation/smtp/off";

/// What [`only_an_operator_sends_a_test_email_and_only_to_themselves`] tries.
const SMTP_TEST: &str = "POST /organisation/smtp/test";

/// What forms are sent to that anyone may send: with which fields, and the answer, which is the same for everyone.
#[rustfmt::skip]
const FOR_ANYONE: &[(&str, &str, Typed, u16)] = &[
    ("POST /setup", "/setup", &[], 422),
    ("POST /sign-in", "/sign-in", &[], 422),
    ("POST /password", "/password", &[], 200),
    ("POST /password/{link}", "/password/none", &[], 410),
    ("POST /invitations/{link}", "/invitations/none", &[], 410),
    ("POST /emails/confirm/{link}", "/emails/confirm/none", &[], 410),
    ("POST /emails/stop/{link}", "/emails/stop/none", &[], 410),
    ("POST /emails/allow/{link}", "/emails/allow/none", &[], 410),
    ("POST /theme", "/theme", &[("theme", "dark"), ("back", "/up")], 200),
    ("POST /sign-up", "/sign-up", &[], 422),
    ("POST /sign-up/{token}", "/sign-up/none", &[], 410),
];

/// The pages behind the links in emails to an address that is no Member's, which anyone opens. With one Organisation there
/// are no such links, so each says for everyone that it does not work; nor is there a mail server here, through which the
/// Extension would send its link to sign up.
const ENDED_LINKS: [(&str, &str); 3] = [
    ("GET /emails/confirm/{link}", "/emails/confirm/none"),
    ("GET /emails/stop/{link}", "/emails/stop/none"),
    ("GET /sign-up/{token}", "/sign-up/none"),
];

/// For programs, which have no Role.
const OUTSIDE_CALL: &str = "ANY /api/{*address}";

/// What the Extension of these tests adds, beside what [`pages`] has of it, which
/// [`each_role_sends_the_forms_of_an_extension_or_is_refused`] tries, each with its button. Another server calls the
/// last.
const BILLING: Who = Who::AtLeast("Admin");
#[rustfmt::skip]
const EXTENSION_FORMS: [(&str, Who, &str); 2] = [
    ("POST /billing", BILLING, "Choose plan"),
    ("POST /billing/pay", BILLING, "Pay"),
];
const EXTENSION_CALL: &str = "POST /hooks/paid";
/// What answers anyone with the address they are seen at, whatever their Role.
const EXTENSION_CLIENT: [&str; 2] = ["GET /client", "POST /hooks/client"];
/// What the Extension's page for a User in no Organisation, or any, sends: for any User, of themselves.
const EXTENSION_OWN: [&str; 2] = [
    "POST /welcome/organisations",
    "POST /welcome/invitations/{invitation}",
];
/// What the Extension's page for Operators sends.
const EXTENSION_OPERATOR: &str = "POST /installation/people/{user}/two-factor";

/// Every page, at an address where it has something to show.
#[rustfmt::skip]
async fn pages(server: &TestServer, owner: &mut Browser) -> Vec<(&'static str, Who, String)> {
    let logs = open_until_it_shows(owner, "/projects/1/logs", "The card was").await;
    open_until_it_shows(owner, "/projects/1/issues", "It broke").await;
    let event = format!("{ISSUE}/events/{}", event_id(1));
    let linked = logs.tags().into_iter().filter(|tag| tag.name == "link");
    let linked: Vec<_> = linked.map(|tag| tag.attributes["href"].clone()).collect();
    let file = |start: &str| linked.iter().find(|it| it.starts_with(start)).unwrap().clone();
    let password = recovery_link(server.data_dir(), "amira@example.com").await;
    let password = password.strip_prefix(server.origin()).unwrap().to_owned();
    let invited = invite(owner, "hana@example.com", "viewer").await;
    add_channel(owner, "On call").await;
    let all_live = owner.open("/logs?view=stream").await.live().unwrap();
    let live = owner.open("/projects/1/logs?view=stream").await.live().unwrap();
    vec![
        ("GET /up", Who::Anyone, "/up".to_owned()),
        ("GET /assets/{name}", Who::Anyone, file("/assets/app.")),
        ("GET /assets/{folder}/{*within}", Who::Anyone, file("/assets/inkframe.")),
        ("GET /setup", Who::Anyone, "/setup".to_owned()),
        ("GET /sign-in", Who::Anyone, "/sign-in".to_owned()),
        ("GET /password", Who::Anyone, "/password".to_owned()),
        ("GET /password/{link}", Who::Anyone, password),
        ("GET /invitations/{link}", Who::Anyone, shown_link(server, &invited)),
        ("GET /", READ, "/".to_owned()),
        ("GET /projects", READ, "/projects".to_owned()),
        ("GET /projects/{project}/settings", READ, SETTINGS.to_owned()),
        ("GET /issues", READ, format!("{ALL_ISSUES}&preview=1")),
        ("GET /projects/{project}/issues", READ, format!("{ISSUES}&preview=1")),
        ("GET /projects/{project}/issues/{issue}", READ, ISSUE.to_owned()),
        ("GET /projects/{project}/issues/{issue}/events/{event}", READ, event.clone()),
        ("GET /projects/{project}/issues/{issue}/events/{event}/payload", READ, format!("{event}/payload")),
        ("GET /labels", READ, "/labels".to_owned()),
        ("GET /logs", READ, "/logs?q=card".to_owned()),
        ("GET /projects/{project}/logs", READ, LOGS.to_owned()),
        ("GET /logs/live", READ, all_live),
        ("GET /projects/{project}/logs/live", READ, live),
        ("GET /projects/{project}/logs/{day}/{log}", READ, logs.logs()[0].link.clone()),
        ("GET /projects/{project}/cron-monitors", READ, "/projects/1/cron-monitors".to_owned()),
        ("GET /projects/{project}/cron-monitors/new", MANAGE_CRON_MONITORS, "/projects/1/cron-monitors/new".to_owned()),
        ("GET /projects/{project}/cron-monitors/{monitor}", READ, "/projects/1/cron-monitors/1".to_owned()),
        ("GET /projects/{project}/notifications", MANAGE_CHANNELS, NOTIFICATIONS.to_owned()),
        ("GET /members", SEE_MEMBERS, "/members".to_owned()),
        ("GET /organisation/settings", CHANGE_ORGANISATION, "/organisation/settings".to_owned()),
        ("GET /organisation/self-health", RUN_INSTALLATION, "/organisation/self-health".to_owned()),
        ("GET /account", Who::EveryMember, "/account".to_owned()),
        ("GET /account/2fa", Who::EveryMember, "/account/2fa".to_owned()),
        ("GET /plans", Who::Anyone, "/plans".to_owned()),
        ("GET /welcome", Who::EveryMember, "/welcome".to_owned()),
        ("GET /billing", BILLING, "/billing".to_owned()),
        ("GET /billing/{invoice}", BILLING, "/billing/1".to_owned()),
        ("GET /installation/plans", RUN_INSTALLATION, "/installation/plans".to_owned()),
        ("GET /installation/people", RUN_INSTALLATION, "/installation/people?q=example.com".to_owned()),
        ("GET /sign-up", Who::Anyone, "/sign-up".to_owned()),
    ]
}

async fn add_channel(owner: &mut Browser, name: &str) -> Page {
    let page = owner.open(NOTIFICATIONS).await;
    let typed = [("name", name), ("address", "https://example.com/")];
    let added = owner.submit(&page, "Add webhook Channel", &typed).await;
    added.shows("The Channel was added.");
    added
}

/// The one of `routes` that answers `method` at `address`.
pub fn route_of<'a>(routes: &'a [String], method: &str, address: &str) -> &'a str {
    let path = address.split(['?', '#']).next().unwrap();
    let sent: Vec<_> = path.split('/').collect();
    let found = routes.iter().filter_map(|route| {
        let (its_method, pattern) = route.split_once(' ').unwrap();
        let pattern: Vec<_> = pattern.split('/').collect();
        let mut pairs = pattern.iter().zip(&sent);
        let fits = its_method == method
            && pattern.len() == sent.len()
            && pairs.all(|(part, sent)| part.starts_with('{') || part == sent);
        let named = pattern.iter().filter(|part| part.starts_with('{')).count();
        fits.then_some((named, route.as_str()))
    });
    // `/issues/state` is not an Issue.
    let found = found.min_by_key(|(named, _)| *named);
    found
        .unwrap_or_else(|| panic!("nothing answers {method} {address}"))
        .1
}

/// Sends `fields` to `action` with the token of `own`, a page of the same browser.
async fn send(
    browser: &mut Browser,
    own: &Page,
    action: &str,
    fields: impl IntoIterator<Item = (String, String)>,
) -> Page {
    let token = own.field("form_token").attributes["value"].clone();
    let token = ("form_token".to_owned(), token);
    let fields = fields.into_iter().chain([token]).collect();
    browser.post(action, &fields).await
}

/// Does the steps with `button`.
async fn do_as_owner(owner: &mut Browser, button: &str) {
    for (_, _, address, _, fields) in STEPS.iter().filter(|step| step.3 == button) {
        let page = owner.open(address).await;
        let done = owner.submit(&page, button, fields).await;
        assert_eq!(done.status, 200, "{button}");
    }
}

fn typed(fields: Typed) -> impl Iterator<Item = (String, String)> {
    let fields = fields.iter();
    fields.map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
}

#[tokio::test]
async fn each_role_may_open_and_do_what_the_decision_says_and_is_offered_nothing_else() {
    let server = TestServer::start_with_extension(TestExtension::new()).await;
    let (mut amira, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut amira, "Shop").await);
    let event = json!({ "message": "It broke", "release": "1.0.0" });
    sdk.capture(&event_id(1), &event).await;
    sdk.log(&[log(0.0, "The card was declined")]).await;
    let schedule = json!({ "schedule": { "type": "crontab", "value": "@daily" } });
    sdk.check_in(&json!({ "monitor_slug": "backup", "status": "ok", "monitor_config": schedule }))
        .await;
    open_until_it_shows(&mut amira, "/projects/1/cron-monitors", "backup").await;
    let pages = pages(&server, &mut amira).await;

    let routes = server.routes();
    let who: Vec<(&str, Who)> = pages
        .iter()
        .map(|(route, who, _)| (*route, *who))
        .chain(STEPS.iter().map(|step| (step.0, step.1)))
        .chain(FOR_ANYONE.iter().map(|form| (form.0, Who::Anyone)))
        .chain([(OUTSIDE_CALL, Who::Anyone), (LEAVE, Who::EveryMember)])
        .chain(EXTENSION_FORMS.map(|(route, who, _)| (route, who)))
        .chain([
            (EXTENSION_CALL, Who::Anyone),
            (EXTENSION_OPERATOR, RUN_INSTALLATION),
        ])
        .chain(EXTENSION_OWN.map(|route| (route, Who::EveryMember)))
        .chain(EXTENSION_CLIENT.map(|route| (route, Who::Anyone)))
        .chain(ADDRESS.map(|route| (route, Who::EveryMember)))
        .chain(TWO_FACTOR)
        .chain(CRON_MONITORS.map(|(route, ..)| (route, MANAGE_CRON_MONITORS)))
        .chain(CHANNELS.map(|(route, ..)| (route, MANAGE_CHANNELS)))
        .chain([(ASK_AGAIN, MANAGE_CHANNELS)])
        .chain(ENDED_LINKS.map(|(route, _)| (route, Who::Anyone)))
        .chain(ALERT_RULES.map(|(route, ..)| (route, MANAGE_CHANNELS)))
        .chain([(MUTE_ALL, RUN_INSTALLATION), (PURGE, CHANGE_ORGANISATION)])
        .chain(KEEPING.map(|(route, ..)| (route, RUN_INSTALLATION)))
        .chain([SMTP, SMTP_OFF, SMTP_TEST].map(|route| (route, RUN_INSTALLATION)))
        .collect();
    let answered: BTreeSet<_> = routes.iter().map(String::as_str).collect();
    let said: BTreeSet<_> = who.iter().map(|(route, _)| *route).collect();
    let unsaid: Vec<_> = answered.difference(&said).collect();
    assert!(
        unsaid.is_empty(),
        "say here what each Role may do with {unsaid:?}"
    );
    let gone: Vec<_> = said.difference(&answered).collect();
    assert!(gone.is_empty(), "nothing answers {gone:?} any more");
    let may = |role: &str, route: &str| {
        let mut who = who.iter().filter(|(it, _)| *it == route);
        who.all(|(_, who)| who.may(role))
    };

    // So that the pages offer all they can.
    for button in ["Add Label", "Save search"] {
        do_as_owner(&mut amira, button).await;
    }
    let mut visitor = Browser::new(&server);
    let mut people = Vec::new();
    for role in ["Viewer", "Contributor", "Admin", "Owner"] {
        let stored = role.to_lowercase();
        let email = format!("{stored}@example.com");
        let browser = join(&server, &mut amira, (role, &email), &stored).await;
        people.push((role, browser));
    }

    for (route, who, address) in &pages {
        assert_eq!(route_of(routes, "GET", address), *route);
        let answer = visitor.request_live(address).await;
        let sent_to = answer.headers().get("location");
        let is_sent_to_sign_in =
            sent_to.is_some_and(|it| it.to_str().unwrap().starts_with("/sign-in"));
        assert_eq!(is_sent_to_sign_in, *who != Who::Anyone, "{route}");

        for (role, browser) in &mut people {
            let answer = browser.request_live(address).await;
            let status = answer.status().as_u16();
            if !who.may(role) {
                assert_eq!(status, 403, "{role}: {route}");
                continue;
            }
            // Setting up and signing in lead on.
            let expected: &[u16] = match who {
                Who::Anyone => &[200, 303],
                _ => &[200],
            };
            assert!(expected.contains(&status), "{role}: {route}: {status}");
            let kind = answer.headers().get("content-type");
            if !kind.is_some_and(|it| it.to_str().unwrap().starts_with("text/html")) {
                continue;
            }
            for tag in browser.open(address).await.tags() {
                let (method, leads_to) = match tag.name.as_str() {
                    "a" => ("GET", tag.attributes.get("href")),
                    "form" => ("POST", tag.attributes.get("action")),
                    _ => continue,
                };
                if let Some(leads_to) = leads_to.filter(|it| it.starts_with('/')) {
                    let offered = route_of(routes, method, leads_to);
                    assert!(may(role, offered), "{role}: {offered} on {address}");
                }
            }
        }
    }

    for (route, action, fields, status) in FOR_ANYONE {
        assert_eq!(route_of(routes, "POST", action), *route);
        let everyone = people.iter_mut().map(|(_, browser)| browser);
        for browser in everyone.chain([&mut visitor]) {
            let own = browser.open("/password").await;
            let answer = send(browser, &own, action, typed(fields)).await;
            let leads_to = match *route {
                "POST /theme" => "/up",
                _ => action,
            };
            assert_eq!(
                (answer.status, answer.address.as_str()),
                (*status, leads_to)
            );
        }
    }

    for (route, address) in ENDED_LINKS {
        assert_eq!(route_of(routes, "GET", address), route);
        let everyone = people.iter_mut().map(|(_, browser)| browser);
        for browser in everyone.chain([&mut visitor]) {
            assert_eq!(browser.open(address).await.status, 410, "{route}");
        }
    }

    // A session makes no difference to it.
    let everyone = people.iter().map(|(_, browser)| browser);
    for browser in everyone.chain([&visitor]) {
        let answer = browser.request_live("/api/1/envelope/").await;
        assert_eq!(answer.status(), 405);
    }

    // As it was at first, so that each step below finds what it needs.
    for button in [
        "Remove Label",
        "Delete Label",
        "Delete saved search",
        "Revoke Invitation",
    ] {
        do_as_owner(&mut amira, button).await;
    }
    for (role, browser) in &mut people {
        // The first in the list, so whoever manages a Member in these steps manages this one.
        let aaron = ("Aaron", "aaron@example.com");
        join(&server, &mut amira, aaron, "viewer").await;
        for (route, who, address, button, fields) in STEPS {
            // Amira is an Owner, so she has every form.
            let offered = amira.open(address).await;
            let (action, form) = offered.form(button);
            assert_eq!(route_of(routes, "POST", &action), *route);
            let form = || form.clone().into_iter().chain(typed(fields));
            let sign_in = visitor.open("/sign-in").await;
            let refused = send(&mut visitor, &sign_in, &action, form()).await;
            assert_eq!(refused.address, "/sign-in", "{route}");

            let own = browser.open(address).await;
            assert_eq!(own.status, 200, "{role}: {address}");
            assert_eq!(own.offers(button), who.may(role), "{role}: {button}");
            if who.may(role) {
                let done = browser.submit(&own, button, fields).await;
                assert_eq!(done.status, 200, "{role}: {route}: {}", done.html);
            } else {
                let refused = send(browser, &own, &action, form()).await;
                assert_eq!(refused.status, 403, "{role}: {route}");
                assert!(refused.html.contains("Your Role does not allow this"));
                let done = amira.submit(&offered, button, fields).await;
                assert_eq!(done.status, 200, "{route}");
            }
        }
        assert_eq!(browser.open("/").await.address, "/sign-in");
        assert!(!amira.open("/members").await.html.contains(aaron.1));

        let email = format!("{}@example.com", role.to_lowercase());
        let (mut browser, _) = sign_in(&server, &email).await;
        let account = browser.open("/account").await;
        let (action, form) = account.form("Leave Organisation");
        assert_eq!(route_of(routes, "POST", &action), LEAVE);
        let page = visitor.open("/sign-in").await;
        let refused = send(&mut visitor, &page, &action, form).await;
        assert_eq!(refused.address, "/sign-in");
        let fields = [("password", PASSWORD)];
        let left = browser
            .submit(&account, "Leave Organisation", &fields)
            .await;
        left.shows("You have left.");
    }
}

#[tokio::test]
async fn each_role_sends_the_forms_of_an_extension_or_is_refused() {
    let server = TestServer::start_with_extension(TestExtension::new()).await;
    let (mut amira, _) = set_up(&server).await;
    let mut visitor = Browser::new(&server);
    let sign_in = visitor.open("/sign-in").await;
    let billing = amira.open("/billing").await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    for role in ["Viewer", "Contributor", "Admin", "Owner"] {
        let stored = role.to_lowercase();
        let email = format!("{stored}@example.com");
        let mut browser = join(&server, &mut amira, (role, &email), &stored).await;
        let own = browser.open("/welcome").await;
        for (route, who, button) in EXTENSION_FORMS {
            let (action, form) = billing.form(button);
            assert_eq!(route_of(server.routes(), "POST", &action), route);
            let refused = send(&mut visitor, &sign_in, &action, form.clone()).await;
            assert_eq!(refused.address, "/sign-in", "{route}");
            let token = own.field("form_token").attributes["value"].clone();
            let mut form = form;
            form.insert("form_token".to_owned(), token);
            form.insert("plan".to_owned(), "large".to_owned());
            let body = url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(&form)
                .finish();
            let sent = client
                .post(server.url(&action))
                .header("cookie", browser.cookie_header())
                .header("origin", server.origin())
                .header("content-type", "application/x-www-form-urlencoded")
                .body(body)
                .send()
                .await
                .unwrap();
            let expected = if who.may(role) { 303 } else { 403 };
            assert_eq!(sent.status(), expected, "{role}: {route}");
        }
    }
}

#[tokio::test]
async fn each_role_changes_their_own_address() {
    let mut mail = MailServer::start();
    let server = TestServer::start_with_mail(&mail).await;
    let (mut amira, _) = set_up(&server).await;
    let mut visitor = Browser::new(&server);
    let [ask, open, confirm] = ADDRESS;
    for role in ["Viewer", "Contributor", "Admin", "Owner"] {
        let stored = role.to_lowercase();
        let members = amira.open("/members").await;
        let email = format!("{stored}@example.com");
        let fields = [("email", email.as_str()), ("role", stored.as_str())];
        amira.submit(&members, "Send Invitation", &fields).await;
        let invitation = mail.next().await.link();
        let invitation = invitation.strip_prefix(server.origin()).unwrap();
        let (mut browser, _) = accept(&server, invitation, role).await;

        let sign_in = visitor.open("/sign-in").await;
        let account = browser.open("/account").await;
        let (action, form) = account.form("Email me a link");
        assert_eq!(route_of(server.routes(), "POST", &action), ask);
        let refused = send(&mut visitor, &sign_in, &action, form).await;
        assert_eq!(refused.address, "/sign-in");
        let new = format!("{stored}@example.org");
        let fields = [("email", new.as_str()), ("password", PASSWORD)];
        let asked = browser.submit(&account, "Email me a link", &fields).await;
        asked.shows("Open the link");

        let link = mail.next().await.link();
        let link = link.strip_prefix(server.origin()).unwrap();
        assert_eq!(route_of(server.routes(), "GET", link), open);
        visitor.open(link).await.shows_heading("Sign in");
        let page = browser.open(link).await;
        let (action, form) = page.form("Use this address");
        assert_eq!(route_of(server.routes(), "POST", &action), confirm);
        let refused = send(&mut visitor, &sign_in, &action, form).await;
        assert_eq!(refused.address, "/sign-in");
        let moved = browser.submit(&page, "Use this address", &[]).await;
        moved.shows(&format!("Your address is now {new}."));
        moved.shows_role(role);
        assert_eq!(mail.next().await.recipient, email);
    }
}

#[tokio::test]
async fn each_role_uses_2fa_and_some_manage_it() {
    let server = TestServer::start().await;
    let (mut amira, _) = set_up(&server).await;
    set_up_2fa(&mut amira, &server).await;
    let mut visitor = Browser::new(&server);
    let own = visitor.open("/sign-in").await;
    let [asked, enter, own_steps @ .., manage, require] = TWO_FACTOR;
    for role in ["Viewer", "Contributor", "Admin", "Owner"] {
        let stored = role.to_lowercase();
        let email = format!("{stored}@example.com");
        let mut browser = join(&server, &mut amira, (role, &email), &stored).await;
        let mut codes = Vec::new();
        for (route, _) in own_steps {
            let (address, button) = match route {
                "POST /account/2fa" => ("/account/2fa", "Turn on 2FA"),
                "POST /account/2fa/codes" => ("/account", "Make new codes"),
                _ => ("/account", "Turn off 2FA"),
            };
            let page = browser.open(address).await;
            let (action, form) = page.form(button);
            assert_eq!(route_of(server.routes(), "POST", &action), route);
            let refused = send(&mut visitor, &own, &action, form).await;
            assert_eq!(refused.address, "/sign-in", "{route}");
            let code = match codes.pop() {
                Some(code) => code,
                None => Authenticator::scan(&page).code(&server),
            };
            let typed = [("password", PASSWORD), ("code", &*code)];
            let done = browser.submit(&page, button, &typed).await;
            assert_eq!(done.status, 200, "{role}: {route}: {}", done.html);
            if let Some(shown) = done.code().first() {
                codes = shown.lines().map(str::to_owned).collect();
            }
        }

        let (_, codes) = set_up_2fa(&mut browser, &server).await;
        let (mut again, page) = sign_in(&server, &email).await;
        assert_eq!(route_of(server.routes(), "GET", &page.address), asked.0);
        let (action, _) = page.form("Sign in");
        assert_eq!(route_of(server.routes(), "POST", &action), enter.0);
        let signed_in = again.submit(&page, "Sign in", &[("code", &codes[0])]).await;
        signed_in.shows_heading("Dashboard");

        let aaron = "aaron@example.com";
        let mut aarons = join(&server, &mut amira, ("Aaron", aaron), "viewer").await;
        set_up_2fa(&mut aarons, &server).await;
        let members = amira.open("/members").await;
        let of_aaron = row_of(&members, aaron);
        let settings = amira.open("/organisation/settings").await;
        for ((route, who), page, button) in [
            (manage, &of_aaron, "Turn off 2FA"),
            (require, &settings, "Require 2FA"),
        ] {
            let (action, form) = page.form(button);
            assert_eq!(route_of(server.routes(), "POST", &action), route);
            let refused = send(&mut visitor, &own, &action, form.clone()).await;
            assert_eq!(refused.address, "/sign-in", "{route}");
            let page = browser.open("/account").await;
            let sent = send(&mut browser, &page, &action, form).await;
            let expected = if who.may(role) { 200 } else { 403 };
            assert_eq!(sent.status, expected, "{role}: {route}");
            let members = amira.open("/members").await;
            let uses_2fa = row_of(&members, aaron).is_marked("2FA on");
            assert_eq!(uses_2fa, !manage.1.may(role), "{role}");
        }
        let settings = amira.open("/organisation/settings").await;
        let is_required = settings.offers("Stop requiring 2FA");
        assert_eq!(is_required, require.1.may(role), "{role}");
        let members = amira.open("/members").await;
        let of_aaron = row_of(&members, aaron);
        amira.submit(&of_aaron, "Remove Member", &[]).await;
    }
}

#[tokio::test]
async fn each_role_manages_cron_monitors_or_only_reads_them() {
    const LIST: &str = "/projects/1/cron-monitors";
    let server = TestServer::start().await;
    let (mut amira, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut amira, "Shop").await);
    let mut visitor = Browser::new(&server);
    let sign_in = visitor.open("/sign-in").await;
    for role in ["Viewer", "Contributor", "Admin", "Owner"] {
        let stored = role.to_lowercase();
        let email = format!("{stored}@example.com");
        let mut browser = join(&server, &mut amira, (role, &email), &stored).await;
        let may = MANAGE_CRON_MONITORS.may(role);
        let schedule = json!({ "schedule": { "type": "crontab", "value": "@daily" } });
        let check_in =
            json!({ "monitor_slug": stored, "status": "ok", "monitor_config": schedule });
        sdk.check_in(&check_in).await;
        let list = open_until_listed(&mut amira, LIST, &stored).await;
        let address = list.link_of_row(&stored).unwrap();
        let offers_new = browser.open(LIST).await.link_in_rail("New Cron Monitor");
        assert_eq!(offers_new.is_some(), may, "{role}");

        for (route, button, fields) in CRON_MONITORS {
            let on = match button {
                "Create Cron Monitor" => "/projects/1/cron-monitors/new",
                _ => &address,
            };
            let offered = amira.open(on).await;
            let (action, form) = offered.form(button);
            assert_eq!(route_of(server.routes(), "POST", &action), route);
            let form = || form.clone().into_iter().chain(typed(fields));
            let refused = send(&mut visitor, &sign_in, &action, form()).await;
            assert_eq!(refused.address, "/sign-in", "{route}");

            let own = browser.open(on).await;
            assert_eq!(own.offers(button), may, "{role}: {button}");
            let own = browser.open("/account").await;
            let sent = send(&mut browser, &own, &action, form()).await;
            let expected = if may { 200 } else { 403 };
            assert_eq!(sent.status, expected, "{role}: {route}: {}", sent.html);
        }
        // What was refused has changed nothing.
        let page = amira.open(&address).await;
        assert_eq!(page.status, if may { 404 } else { 200 }, "{role}");
        if !may {
            page.shows_heading(&stored);
            page.shows("Next run expected");
        }
        let list = amira.open(LIST).await;
        assert_eq!(list.lists("report"), may, "{role}");
        if let Some(created) = list.link_of_row("report") {
            let created = amira.open(&created).await;
            amira.submit(&created, "Delete Cron Monitor", &[]).await;
        }
    }
}

#[tokio::test]
async fn each_role_manages_channels_or_does_not_see_them() {
    let server = TestServer::start().await;
    let (mut amira, _) = set_up(&server).await;
    create_project(&mut amira, "Shop").await;
    let mut visitor = Browser::new(&server);
    let sign_in = visitor.open("/sign-in").await;
    for role in ["Viewer", "Contributor", "Admin", "Owner"] {
        let stored = role.to_lowercase();
        let email = format!("{stored}@example.com");
        let mut browser = join(&server, &mut amira, (role, &email), &stored).await;
        let may = MANAGE_CHANNELS.may(role);
        let settings = browser.open(SETTINGS).await;
        assert_eq!(settings.link("Notifications").is_some(), may, "{role}");
        // The only one, so each button is its.
        let offered = add_channel(&mut amira, "On call").await;

        for (route, button, fields) in CHANNELS {
            let (action, form) = offered.form(button);
            assert_eq!(route_of(server.routes(), "POST", &action), route);
            let form = || form.clone().into_iter().chain(typed(fields));
            let refused = send(&mut visitor, &sign_in, &action, form()).await;
            assert_eq!(refused.address, "/sign-in", "{route}");

            let own = browser.open("/account").await;
            let sent = send(&mut browser, &own, &action, form()).await;
            let expected = if may { 200 } else { 403 };
            assert_eq!(sent.status, expected, "{role}: {route}: {}", sent.html);
        }
        // Asking a webhook's address again does nothing, but only those who manage Channels may.
        let (action, form) = offered.form("Send test");
        let action = action.replace("/test", "/ask");
        assert_eq!(route_of(server.routes(), "POST", &action), ASK_AGAIN);
        let refused = send(&mut visitor, &sign_in, &action, form.clone()).await;
        assert_eq!(refused.address, "/sign-in");
        let own = browser.open("/account").await;
        let sent = send(&mut browser, &own, &action, form).await;
        assert_eq!(
            sent.status,
            if may { 200 } else { 403 },
            "{role}: {ASK_AGAIN}"
        );
        // What was refused has changed nothing.
        let page = amira.open(NOTIFICATIONS).await;
        assert_eq!(page.lists("On call"), !may, "{role}");
        assert_eq!(page.lists("Other"), may, "{role}");
        page.shows("Not tested yet.");
        assert!(!page.is_marked("Off"), "{role}");

        amira.submit(&page, "Delete Channel", &[]).await;

        // The same for an Alert rule, which needs a Channel. With only one, a new rule has it.
        let channel = add_channel(&mut amira, "Paging").await;
        let named = [("name", "Rule")];
        let offered = amira.submit(&channel, "Save new Alert rule", &named).await;
        offered.shows("The Alert rule was saved.");
        for (route, button, fields) in ALERT_RULES {
            let (action, form) = offered.form(button);
            assert_eq!(route_of(server.routes(), "POST", &action), route);
            let form = || form.clone().into_iter().chain(typed(fields));
            let refused = send(&mut visitor, &sign_in, &action, form()).await;
            assert_eq!(refused.address, "/sign-in", "{route}");

            let own = browser.open("/account").await;
            let sent = send(&mut browser, &own, &action, form()).await;
            let expected = if may { 200 } else { 403 };
            assert_eq!(sent.status, expected, "{role}: {route}: {}", sent.html);
        }
        // Those who may added another, and changed, turned off and deleted the first.
        let page = amira.open(NOTIFICATIONS).await;
        let left = if may { "Other" } else { "Rule" };
        assert_eq!(page.row(left).unwrap().marks(), ["On"], "{role}");
        assert!(!page.lists("Changed"), "{role}");
        let page = amira.submit(&page, "Delete Alert rule", &[]).await;
        amira.submit(&page, "Delete Channel", &[]).await;
        let page = amira.open(NOTIFICATIONS).await;
        page.shows("No Channels yet.");
        page.shows("No Alert rules yet.");
    }
}

#[tokio::test]
async fn only_an_operator_mutes_all_notifications() {
    let server = TestServer::start().await;
    let (mut amira, _) = set_up(&server).await;
    let mut visitor = Browser::new(&server);
    let sign_in = visitor.open("/sign-in").await;
    for role in ["Viewer", "Contributor", "Admin", "Owner"] {
        let stored = role.to_lowercase();
        let email = format!("{stored}@example.com");
        let mut browser = join(&server, &mut amira, (role, &email), &stored).await;
        let may = RUN_INSTALLATION.may(role);
        for (button, muted) in [
            ("Mute all Notifications", "Muted"),
            ("Resume Notifications", "On"),
        ] {
            let offered = amira.open("/organisation/settings").await;
            let (action, form) = offered.form(button);
            assert_eq!(route_of(server.routes(), "POST", &action), MUTE_ALL);
            let refused = send(&mut visitor, &sign_in, &action, form.clone()).await;
            assert_eq!(refused.address, "/sign-in");
            let own = browser.open("/account").await;
            let sent = send(&mut browser, &own, &action, form.clone()).await;
            assert_eq!(sent.status, if may { 200 } else { 403 }, "{role}");
            if !may {
                amira.submit(&offered, button, &[]).await;
            }
            let page = amira.open("/organisation/settings").await;
            let server = page.part_below("Notifications from this server").unwrap();
            assert_eq!(server.marks(), [muted], "{role}");
        }
    }
}

#[tokio::test]
async fn only_an_operator_sets_how_long_data_is_kept_and_the_disk_limits() {
    let server = TestServer::start().await;
    let (mut amira, _) = set_up(&server).await;
    let mut visitor = Browser::new(&server);
    let sign_in = visitor.open("/sign-in").await;
    for role in ["Viewer", "Contributor", "Admin", "Owner"] {
        let stored = role.to_lowercase();
        let email = format!("{stored}@example.com");
        let mut browser = join(&server, &mut amira, (role, &email), &stored).await;
        let may = RUN_INSTALLATION.may(role);
        for (route, button, typed) in KEEPING {
            let offered = amira.open("/organisation/settings").await;
            let (action, form) = offered.form(button);
            assert_eq!(route_of(server.routes(), "POST", &action), route);
            let form = || form.clone().into_iter().chain(self::typed(typed));
            let refused = send(&mut visitor, &sign_in, &action, form()).await;
            assert_eq!(refused.address, "/sign-in");
            let own = browser.open("/account").await;
            let sent = send(&mut browser, &own, &action, form()).await;
            assert_eq!(sent.status, if may { 200 } else { 403 }, "{role}: {route}");
            let page = amira.open("/organisation/settings").await;
            let (_, now) = page.form(button);
            let (_, before) = offered.form(button);
            let (name, value) = typed[0];
            let expected = if may { value } else { &before[name] };
            assert_eq!(&now[name], expected, "{role}: {route}");
            // As it was, for the next Role.
            let before: Vec<_> = before
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str()))
                .collect();
            amira.submit(&page, button, &before).await;
        }
    }
}

#[tokio::test]
async fn only_an_operator_sets_the_mail_server() {
    let extension = TestExtension::new();
    let server = TestServer::start_with_key(&"k".repeat(64), extension.clone()).await;
    let (mut amira, _) = set_up(&server).await;
    let mut visitor = Browser::new(&server);
    let sign_in = visitor.open("/sign-in").await;
    let mut others = Vec::new();
    // Before there is a mail server, so that their Invitations show their links.
    for role in ["Viewer", "Contributor", "Admin", "Owner"] {
        let stored = role.to_lowercase();
        let email = format!("{stored}@example.com");
        others.push((
            role,
            join(&server, &mut amira, (role, &email), &stored).await,
        ));
    }
    const MAIL_SERVER: Typed = &[
        ("host", "smtp.example.com"),
        ("from", "warder@example.com"),
        ("security", "none"),
    ];
    for (role, mut browser) in others {
        let may = RUN_INSTALLATION.may(role);
        let settings = browser.open("/organisation/settings").await;
        assert_eq!(settings.status, if may { 200 } else { 403 }, "{role}");
        for (route, button, typed, is_on) in [
            (SMTP, "Save mail server", MAIL_SERVER, true),
            (SMTP_OFF, "Turn off email", &[], false),
        ] {
            let offered = amira.open("/organisation/settings").await;
            let (action, form) = offered.form(button);
            assert_eq!(route_of(server.routes(), "POST", &action), route);
            let form = || {
                let mut form = form.clone();
                form.extend(self::typed(typed));
                form
            };
            let refused = send(&mut visitor, &sign_in, &action, form()).await;
            assert_eq!(refused.address, "/sign-in");
            let own = browser.open("/account").await;
            let sent = send(&mut browser, &own, &action, form()).await;
            assert_eq!(sent.status, if may { 200 } else { 403 }, "{role}: {route}");
            let is_as_asked = extension.core().can_email() == is_on;
            assert_eq!(is_as_asked, may, "{role}: {route}");
            // So that the next is tried as if it had worked.
            amira.submit(&offered, button, typed).await;
        }
    }
}

#[tokio::test]
async fn only_an_operator_sends_a_test_email_and_only_to_themselves() {
    let extension = TestExtension::new();
    let server = TestServer::start_with_key(&"k".repeat(64), extension).await;
    let (mut amira, _) = set_up(&server).await;
    let mut visitor = Browser::new(&server);
    let sign_in = visitor.open("/sign-in").await;
    let mut others = Vec::new();
    // Before there is a mail server, so that their Invitations show their links.
    for role in ["Viewer", "Contributor", "Admin", "Owner"] {
        let stored = role.to_lowercase();
        let email = format!("{stored}@example.com");
        let browser = join(&server, &mut amira, (role, &email), &stored).await;
        others.push((role, email, browser));
    }
    let mut mail = MailServer::start();
    let port = mail.address().port().to_string();
    let typed = [
        ("host", "127.0.0.1"),
        ("port", &port),
        ("security", "none"),
        ("from", "warder@example.com"),
    ];
    let page = amira.open("/organisation/settings").await;
    let offered = amira.submit(&page, "Save mail server", &typed).await;
    let (action, mut form) = offered.form("Send a test email");
    assert_eq!(route_of(server.routes(), "POST", &action), SMTP_TEST);
    // Whatever a request says, nobody else gets one.
    for name in ["to", "email", "recipient"] {
        form.insert(name.to_owned(), "someone@example.com".to_owned());
    }

    let refused = send(&mut visitor, &sign_in, &action, form.clone()).await;
    assert_eq!(refused.address, "/sign-in");
    for (role, email, mut browser) in others {
        let may = RUN_INSTALLATION.may(role);
        let own = browser.open("/account").await;
        let sent = send(&mut browser, &own, &action, form.clone()).await;
        assert_eq!(sent.status, if may { 200 } else { 403 }, "{role}");
        if may {
            assert_eq!(mail.next().await.recipient, email);
        }
        assert!(mail.is_empty(), "{role}");
    }
}

/// What a form sends, by name.
type Fields = Vec<(String, String)>;

/// What only reads, although a form is sent to it.
const SEARCHES: [&str; 2] = [
    "POST /projects/{project}/issues",
    "POST /projects/{project}/logs",
];

/// Where a Project is archived and unarchived, deleted, restored and deleted permanently.
const ARCHIVING: [&str; 5] = [
    "POST /projects/{project}/archive",
    "POST /projects/{project}/unarchive",
    "POST /projects/{project}/delete",
    "POST /projects/{project}/restore",
    PURGE,
];

/// The addresses of a Project that are open while it is pending deletion. The page that says that it is closed leads
/// only to the first.
const RESTORE: &str = "POST /projects/{project}/restore";
const PURGE: &str = "POST /projects/{project}/purge";

/// Every form sent to an address of Project 1 but those in `left_out`, as `owner` has it now: its route, its action and
/// what it sends. Fails if an address of a Project is neither among them nor left out.
async fn forms_of_project(
    owner: &mut Browser,
    routes: &[String],
    left_out: &[&str],
) -> Vec<(&'static str, String, Fields)> {
    let amira = owner;
    let mut forms: Vec<(&str, String, Fields)> = Vec::new();
    let of_project = STEPS.iter().filter(|step| step.0.contains("{project}"));
    for (route, _, address, button, fields) in of_project.filter(|step| !left_out.contains(&step.0))
    {
        let page = amira.open(address).await;
        if forms.iter().any(|form| form.0 == *route) {
            continue;
        }
        // Only offered without an active key, or while it is archived.
        let (action, form) = match page.offers(button) {
            true => page.form(button),
            false => (
                route.replace("POST ", "").replace("{project}", "1"),
                BTreeMap::new(),
            ),
        };
        forms.push((
            *route,
            action,
            form.into_iter().chain(typed(fields)).collect(),
        ));
    }
    for (route, button, fields) in CRON_MONITORS {
        let on = match button {
            "Create Cron Monitor" => "/projects/1/cron-monitors/new",
            _ => "/projects/1/cron-monitors/1",
        };
        let (action, form) = amira.open(on).await.form(button);
        forms.push((
            route,
            action,
            form.into_iter().chain(typed(fields)).collect(),
        ));
    }
    for (route, button, fields) in CHANNELS.iter().chain(&ALERT_RULES) {
        let (action, form) = amira.open(NOTIFICATIONS).await.form(button);
        forms.push((
            *route,
            action,
            form.into_iter().chain(typed(fields)).collect(),
        ));
    }
    let (action, _) = amira.open(NOTIFICATIONS).await.form("Send test");
    let action = action.replace("/test", "/ask");
    forms.push((ASK_AGAIN, action, Fields::new()));
    let found: BTreeSet<&str> = forms.iter().map(|form| form.0).collect();
    let answered = routes.iter().map(String::as_str);
    let unsaid: Vec<_> = answered
        .filter(|route| route.starts_with("POST /projects/{project}/"))
        .filter(|route| !found.contains(route) && !left_out.contains(route))
        .collect();
    assert!(unsaid.is_empty(), "say here what {unsaid:?} does");
    forms
}

/// Sets up Project 1 with something on every page, as Amira, and returns her browser and those pages.
async fn filled(server: &TestServer) -> (Browser, Vec<(&'static str, Who, String)>) {
    let (mut amira, _) = set_up(server).await;
    let sdk = Sdk::new(&create_project(&mut amira, "Shop").await);
    let event = json!({ "message": "It broke", "release": "1.0.0" });
    sdk.capture(&event_id(1), &event).await;
    sdk.log(&[log(0.0, "The card was declined")]).await;
    let schedule = json!({ "schedule": { "type": "crontab", "value": "@daily" } });
    sdk.check_in(&json!({ "monitor_slug": "backup", "status": "ok", "monitor_config": schedule }))
        .await;
    open_until_it_shows(&mut amira, "/projects/1/cron-monitors", "backup").await;
    let pages = pages(server, &mut amira).await;
    let notifications = amira.open(NOTIFICATIONS).await;
    let named = [("name", "Rule")];
    let rule = amira
        .submit(&notifications, "Save new Alert rule", &named)
        .await;
    rule.shows("The Alert rule was saved.");
    for button in ["Add Label", "Save search"] {
        do_as_owner(&mut amira, button).await;
    }
    (amira, pages)
}

#[tokio::test]
async fn nobody_changes_an_archived_project_and_its_pages_offer_nothing_that_would() {
    let server = TestServer::start().await;
    let (mut amira, pages) = filled(&server).await;
    let routes = server.routes();

    // Every form that changes the Project or what it holds, as an Owner has it before.
    let left_out: Vec<_> = SEARCHES.iter().chain(&ARCHIVING).copied().collect();
    let forms = forms_of_project(&mut amira, routes, &left_out).await;
    let refused: BTreeSet<&str> = forms.iter().map(|form| form.0).collect();

    let settings = amira.open(SETTINGS).await;
    let archived = amira.submit(&settings, "Archive Project", &[]).await;
    archived.shows("Archived on");
    let mut viewer = join(&server, &mut amira, ("Vera", "vera@example.com"), "viewer").await;
    for (route, action, form) in forms {
        let own = amira.open("/account").await;
        let answer = send(&mut amira, &own, &action, form).await;
        assert_eq!(answer.status, 409, "{route}");
        let heading = answer.heading();
        assert_eq!(heading.unwrap(), "This Project is archived", "{route}");
    }
    let new = amira.open("/projects/1/cron-monitors/new").await;
    assert_eq!(new.status, 409);

    // It can still be read, and nothing offers what would be refused.
    let reads = pages
        .iter()
        .filter(|(route, ..)| route.contains("{project}"));
    for (route, _, address) in reads.filter(|(route, ..)| !route.ends_with("/new")) {
        let route = *route;
        for (browser, may) in [
            (&mut amira, true),
            (
                &mut viewer,
                route != "GET /projects/{project}/notifications",
            ),
        ] {
            let answer = browser.request_live(address).await;
            let expected = if may { 200 } else { 403 };
            assert_eq!(answer.status().as_u16(), expected, "{route}");
            let kind = answer.headers().get("content-type");
            if !may || !kind.is_some_and(|it| it.to_str().unwrap().starts_with("text/html")) {
                continue;
            }
            let page = browser.open(address).await;
            page.shows("Archived on");
            for tag in page.tags() {
                let (method, leads_to) = match tag.name.as_str() {
                    "a" => ("GET", tag.attributes.get("href")),
                    "form" => ("POST", tag.attributes.get("action")),
                    _ => continue,
                };
                if let Some(leads_to) = leads_to.filter(|it| it.starts_with("/projects/1/")) {
                    let offered = route_of(routes, method, leads_to);
                    let is_refused = refused.contains(offered)
                        || offered == "GET /projects/{project}/cron-monitors/new"
                        || offered == ARCHIVING[0];
                    assert!(!is_refused, "{offered} on {address}");
                }
            }
        }
    }

    let settings = amira.open(SETTINGS).await;
    let unarchived = amira.submit(&settings, "Unarchive Project", &[]).await;
    let renamed = amira
        .submit(&unarchived, "Save name", &[("name", "Till")])
        .await;
    renamed.shows_heading("Till settings");
}

#[tokio::test]
async fn nobody_opens_a_project_pending_deletion_but_an_owner_restores_it() {
    let server = TestServer::start().await;
    let (mut amira, pages) = filled(&server).await;
    let routes = server.routes();
    // Every form sent to it, as an Owner has it before.
    let forms = forms_of_project(&mut amira, routes, &[RESTORE, PURGE]).await;
    let mut people = Vec::new();
    for role in ["Viewer", "Contributor", "Admin", "Owner"] {
        let stored = role.to_lowercase();
        let email = format!("{stored}@example.com");
        let browser = join(&server, &mut amira, (role, &email), &stored).await;
        people.push((role, browser));
    }

    let settings = amira.open(SETTINGS).await;
    let typed = [("name", "Shop"), ("password", PASSWORD)];
    let deleted = amira.submit(&settings, "Delete Project", &typed).await;
    deleted.shows("Deleted by Amira Khan");
    let addresses = pages
        .iter()
        .filter(|(route, ..)| route.contains("{project}"));
    for (route, _, address) in addresses {
        for (role, browser) in &mut people {
            let page = browser.open(address).await;
            assert_eq!(page.status, 404, "{role}: {route}");
            assert_eq!(
                page.heading().as_deref(),
                Some("Shop is pending deletion"),
                "{role}: {route}: {}",
                page.html
            );
            assert!(!page.html.contains("It broke"), "{role}: {route}");
            assert_eq!(page.offers("Restore Project"), *role == "Owner", "{role}");
            for tag in page.tags() {
                let (method, leads_to) = match tag.name.as_str() {
                    "a" => ("GET", tag.attributes.get("href")),
                    "form" => ("POST", tag.attributes.get("action")),
                    _ => continue,
                };
                if let Some(leads_to) = leads_to.filter(|it| it.starts_with("/projects/1/")) {
                    assert_eq!(route_of(routes, method, leads_to), RESTORE, "{role}");
                }
            }
        }
    }
    let searches = SEARCHES
        .iter()
        .map(|route| (*route, route.replace("POST ", "").replace("{project}", "1")));
    let searches = searches.map(|(route, action)| (route, action, Fields::new()));
    for (route, action, form) in forms.into_iter().chain(searches) {
        let own = amira.open("/account").await;
        let answer = send(&mut amira, &own, &action, form).await;
        assert_eq!(answer.status, 404, "{route}");
        assert!(answer.html.contains("Shop is pending deletion"), "{route}");
    }
    let pending = amira.open(PENDING).await;
    pending.shows("Deleted by Amira Khan");

    // Only an Owner restores it or deletes it permanently, and then everything is there again.
    for button in ["Restore", "Delete permanently"] {
        let (action, form) = pending.form(button);
        for (role, browser) in &mut people {
            let own = browser.open(PENDING).await;
            assert_eq!(own.offers(button), *role == "Owner", "{role}");
            if *role != "Owner" {
                let confirmed = typed.map(|(name, value)| (name.to_owned(), value.to_owned()));
                let form = form.clone().into_iter().chain(confirmed);
                let refused = send(browser, &own, &action, form).await;
                assert_eq!(refused.status, 403, "{role}");
            }
        }
    }
    assert_eq!(amira.open(SETTINGS).await.status, 404);
    let restored = amira.submit(&pending, "Restore", &[]).await;
    restored.shows("Shop");
    for (route, _, address) in pages
        .iter()
        .filter(|(route, ..)| route.contains("{project}"))
    {
        let answer = amira.request_live(address).await;
        assert_eq!(answer.status().as_u16(), 200, "{route}");
    }
}
