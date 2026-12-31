//! The pages people open, and everything they share: who may open them, the two frames, forms,
//! links and styles.
//!
//! A page is a handler and a template of its middle. [`access::Routes`] asks who may open it, and a
//! function in [`frames`] puts the frame around the middle.

mod access;
mod account;
mod address;
mod assets;
mod bars;
mod channels;
mod cron_monitors;
mod dashboard;
mod emails;
mod extension;
pub(crate) mod failure;
mod field;
mod frames;
mod issues;
mod joining;
mod labels;
mod logs;
mod members;
mod organisation;
mod password;
mod places;
mod projects;
mod self_health;
mod settings;
mod setup;
mod sign_in;
mod sign_in_code;
mod theme;
mod two_factor;
mod visit;

use std::time::Duration;

use axum::{
    Router,
    extract::{FromRef, State},
    http::{HeaderValue, StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
};

use jiff::Timestamp;

use self::access::{Access, Routes};
pub(crate) use self::{access::FORM_TOKEN, extension::Added};
use crate::{
    Clock,
    cron_monitors::CronMonitors,
    events::Issues,
    health::Health,
    ingest::{self, Ingest},
    keeping::Keeping,
    links::{Link, Links},
    logs::Logs,
    losses::Losses,
    mailer::Mailer,
    notifications::Channels,
    people::{Organisation, People, Role},
    projects::Projects,
};

/// What every page can use. Cloning it is cheap.
#[derive(Clone)]
pub struct App {
    pub links: Links,
    pub clock: Clock,
    pub people: People,
    pub projects: Projects,
    pub issues: Issues,
    pub logs: Logs,
    pub cron_monitors: CronMonitors,
    pub channels: Channels,
    pub losses: Losses,
    pub ingest: Ingest,
    pub keeping: Keeping,
    pub health: Health,
    /// `None` if the Operator has not set a mail server. Then nothing that needs email is offered.
    pub mailer: Mailer,
    /// What the Extension adds of pages, and its files.
    pub added: std::sync::Arc<Added>,
}

impl App {
    /// Sends the browser on to `address` in `organisation`.
    fn redirect_in(&self, organisation: &Organisation, address: &str) -> Response {
        redirect(&self.links.in_organisation(organisation, address))
    }
}

impl FromRef<App> for Ingest {
    fn from_ref(app: &App) -> Self {
        app.ingest.clone()
    }
}

/// What answers every request, and the addresses it has, as [`Routes::added`] gives them.
pub fn router(app: App) -> (Router, Vec<String>) {
    let added = app.added.clone();
    let routes = added.route(core(Routes::new(app)));
    let added = routes.added().to_vec();
    let router = routes
        .into_router()
        .layer(middleware::map_response(protect));
    (router, added)
}

/// The core's own addresses, as [`Routes::added`] gives them.
pub fn addresses_of_the_core() -> Vec<String> {
    core(Routes::listing()).added().to_vec()
}

/// Adds the core's own pages.
fn core(routes: Routes) -> Routes {
    let reads = Access::Member(Role::Viewer);
    let saves_searches = Access::Member(Role::Contributor);
    let works_issues = Access::Member(Role::Contributor);
    let runs_projects = Access::Member(Role::Admin);
    let manages_channels = Access::Member(Role::Admin);
    // What changes one Project or what it holds, which nobody may while it is archived (ADR 0012).
    let saves_searches_of_project = Access::ChangesProject(Role::Contributor);
    let works_issues_of_project = Access::ChangesProject(Role::Contributor);
    let changes_project = Access::ChangesProject(Role::Admin);
    let manages_cron_monitors = Access::ChangesProject(Role::Admin);
    let manages_channels_of_project = Access::ChangesProject(Role::Admin);
    let manages_members = Access::Member(Role::Admin);
    let changes_organisation = Access::Member(Role::Owner);
    // An Owner deletes a Project, also an archived one, and restores it or deletes it permanently while it is pending
    // deletion (ADR 0013).
    let deletes_projects = Access::Member(Role::Owner);
    let restores_projects = Access::RestoresProject(Role::Owner);
    // Who is an Operator is asked in one place (ADR 0018).
    let runs_installation = Access::Operator;
    let before_2fa = Access::BeforeTwoFactor;
    // What a User changes about themselves, which is outside any Organisation where there are many (ADR 0019).
    let own = Access::SignedIn;
    routes
        .get("/up", Access::Anyone, up)
        .get("/assets/{name}", Access::Anyone, assets::serve)
        .get(
            "/assets/{folder}/{*within}",
            Access::Anyone,
            assets::serve_in_folder,
        )
        .get("/", reads, dashboard::page)
        .get("/projects", reads, projects::list)
        .post("/projects", runs_projects, projects::create)
        .get("/issues", reads, issues::list::all)
        .post("/issues", reads, issues::list::search_all)
        .post("/issues/state", works_issues, issues::selecting::act_on_any)
        .get(
            "/projects/{project}/issues",
            reads,
            issues::list::of_project,
        )
        .post("/projects/{project}/issues", reads, issues::list::search)
        .post(
            "/projects/{project}/issues/state",
            works_issues_of_project,
            issues::selecting::act_on_those_of_project,
        )
        .get("/projects/{project}/issues/{issue}", reads, issues::issue)
        .post(
            "/projects/{project}/issues/{issue}/state",
            works_issues_of_project,
            issues::acting::act,
        )
        .post(
            "/projects/{project}/issues/{issue}/labels",
            works_issues_of_project,
            issues::labels::add,
        )
        .post(
            "/projects/{project}/issues/{issue}/labels/{label}/remove",
            works_issues_of_project,
            issues::labels::remove,
        )
        .get(
            "/projects/{project}/issues/{issue}/events/{event}",
            reads,
            issues::event,
        )
        .get(
            "/projects/{project}/issues/{issue}/events/{event}/payload",
            reads,
            issues::payload,
        )
        .get(labels::PAGE, reads, labels::page)
        .post("/labels/{label}", works_issues, labels::rename)
        .post("/labels/{label}/delete", works_issues, labels::delete)
        .get("/logs", reads, logs::all)
        .post("/logs", reads, logs::search_all)
        .get("/projects/{project}/logs", reads, logs::list)
        .post("/projects/{project}/logs", reads, logs::search)
        .post("/logs/saved", saves_searches, logs::saved::save_all)
        .post(
            "/logs/saved/{saved}/delete",
            saves_searches,
            logs::saved::delete_all,
        )
        .post(
            "/projects/{project}/logs/saved",
            saves_searches_of_project,
            logs::saved::save,
        )
        .post(
            "/projects/{project}/logs/saved/{saved}/delete",
            saves_searches_of_project,
            logs::saved::delete,
        )
        .get("/logs/live", reads, logs::live::of_all)
        .get(
            "/projects/{project}/logs/live",
            reads,
            logs::live::of_project,
        )
        .get("/projects/{project}/logs/{day}/{log}", reads, logs::log)
        .get(
            "/projects/{project}/cron-monitors",
            reads,
            cron_monitors::list,
        )
        .post(
            "/projects/{project}/cron-monitors",
            manages_cron_monitors,
            cron_monitors::managing::create,
        )
        .get(
            "/projects/{project}/cron-monitors/new",
            manages_cron_monitors,
            cron_monitors::managing::form,
        )
        .get(
            "/projects/{project}/cron-monitors/{monitor}",
            reads,
            cron_monitors::monitor,
        )
        .post(
            "/projects/{project}/cron-monitors/{monitor}/settings",
            manages_cron_monitors,
            cron_monitors::managing::edit,
        )
        .post(
            "/projects/{project}/cron-monitors/{monitor}/stop",
            manages_cron_monitors,
            cron_monitors::managing::stop,
        )
        .post(
            "/projects/{project}/cron-monitors/{monitor}/delete",
            manages_cron_monitors,
            cron_monitors::managing::delete,
        )
        .get("/projects/{project}/settings", reads, projects::settings)
        .post(
            "/projects/{project}/settings",
            changes_project,
            projects::rename,
        )
        .post(
            "/projects/{project}/rate-limit",
            changes_project,
            projects::set_rate_limit,
        )
        .post(
            "/projects/{project}/keys",
            changes_project,
            projects::create_key,
        )
        .post(
            "/projects/{project}/keys/{key}/rotate",
            changes_project,
            projects::rotate_key,
        )
        .post(
            "/projects/{project}/keys/{key}/revoke",
            changes_project,
            projects::revoke_key,
        )
        .post(
            "/projects/{project}/archive",
            runs_projects,
            projects::archive,
        )
        .post(
            "/projects/{project}/unarchive",
            runs_projects,
            projects::unarchive,
        )
        .post(
            "/projects/{project}/delete",
            deletes_projects,
            projects::delete,
        )
        .post(
            "/projects/{project}/restore",
            restores_projects,
            projects::restore,
        )
        .post(
            "/projects/{project}/purge",
            restores_projects,
            projects::purge,
        )
        .get(
            "/projects/{project}/notifications",
            manages_channels,
            channels::page,
        )
        .post(
            "/projects/{project}/channels",
            manages_channels_of_project,
            channels::add,
        )
        .post(
            "/projects/{project}/channels/{channel}/settings",
            manages_channels_of_project,
            channels::change,
        )
        .post(
            "/projects/{project}/channels/{channel}/secret",
            manages_channels_of_project,
            channels::renew_secret,
        )
        .post(
            "/projects/{project}/channels/{channel}/test",
            manages_channels_of_project,
            channels::test,
        )
        .post(
            "/projects/{project}/channels/{channel}/ask",
            manages_channels_of_project,
            channels::ask_again,
        )
        .post(
            "/projects/{project}/channels/{channel}/state",
            manages_channels_of_project,
            channels::turn,
        )
        .post(
            "/projects/{project}/channels/{channel}/delete",
            manages_channels_of_project,
            channels::delete,
        )
        .post(
            "/projects/{project}/alert-rules",
            manages_channels_of_project,
            channels::rules::add,
        )
        .post(
            "/projects/{project}/alert-rules/{rule}/settings",
            manages_channels_of_project,
            channels::rules::change,
        )
        .post(
            "/projects/{project}/alert-rules/{rule}/state",
            manages_channels_of_project,
            channels::rules::turn,
        )
        .post(
            "/projects/{project}/alert-rules/{rule}/delete",
            manages_channels_of_project,
            channels::rules::delete,
        )
        .get(members::PAGE, reads, members::page)
        .post("/members/invitations", manages_members, members::invite)
        .post(
            "/members/invitations/{invitation}/resend",
            manages_members,
            members::resend,
        )
        .post(
            "/members/invitations/{invitation}/revoke",
            manages_members,
            members::revoke,
        )
        .post(
            "/members/{member}/role",
            manages_members,
            members::change_role,
        )
        .post("/members/{member}/remove", manages_members, members::remove)
        .post(
            "/members/{member}/2fa/off",
            manages_members,
            members::turn_off_2fa,
        )
        .get(settings::PAGE, Access::OwnerOrOperator, settings::page)
        .post(
            settings::TWO_FACTOR,
            changes_organisation,
            settings::require_2fa,
        )
        .post(
            settings::NOTIFICATIONS,
            runs_installation,
            settings::mute_notifications,
        )
        .post(settings::RETENTION, runs_installation, settings::keep)
        .post(settings::DISK, runs_installation, settings::protect_disk)
        .post(settings::SMTP, runs_installation, settings::set_smtp)
        .post(
            settings::SMTP_OFF,
            runs_installation,
            settings::turn_off_email,
        )
        .post(settings::SMTP_TEST, runs_installation, settings::test_email)
        .get(self_health::PAGE, runs_installation, self_health::page)
        .get(account::PAGE, own, account::page)
        .post(account::NAME, own, account::rename)
        .post(account::PASSWORD, own, account::change_password)
        .post(account::NOTIFICATIONS, reads, account::choose_emails)
        .post(account::EMAIL, own, address::ask)
        .get("/account/email/{link}", own, address::page)
        .post("/account/email/{link}", own, address::submit)
        .post(account::LEAVE, reads, account::leave)
        .get(two_factor::PAGE, before_2fa, two_factor::page)
        .post(two_factor::PAGE, before_2fa, two_factor::turn_on)
        .post(account::NEW_CODES, own, account::renew_codes)
        .post(account::TURN_OFF_2FA, own, account::turn_off_2fa)
        .any("/api/{*address}", Access::OutsideCall, ingest::take)
        .get("/setup", Access::Anyone, setup::page)
        .post("/setup", Access::Anyone, setup::submit)
        .get("/sign-in", Access::Anyone, sign_in::page)
        .post("/sign-in", Access::Anyone, sign_in::submit)
        .get(sign_in_code::PAGE, Access::Anyone, sign_in_code::page)
        .post(sign_in_code::PAGE, Access::Anyone, sign_in_code::submit)
        .get("/password", Access::Anyone, password::forgot)
        .post("/password", Access::Anyone, password::send_link)
        .get("/password/{link}", Access::Anyone, password::page)
        .post("/password/{link}", Access::Anyone, password::submit)
        .get(
            "/emails/confirm/{link}",
            Access::Anyone,
            emails::confirmation,
        )
        .post("/emails/confirm/{link}", Access::Anyone, emails::confirm)
        .get("/emails/stop/{link}", Access::Anyone, emails::stopping)
        .post("/emails/stop/{link}", Access::Anyone, emails::stop)
        .post("/emails/allow/{link}", Access::Anyone, emails::allow)
        .get("/invitations/{link}", Access::Anyone, joining::page)
        .post("/invitations/{link}", Access::Anyone, joining::submit)
        .post("/sign-out", before_2fa, sign_in::sign_out)
        .post("/theme", Access::Anyone, theme::choose)
}

/// Answers an outside check: `200` while the server runs and processing gets on, and `503` once it is stuck. It says
/// nothing more, as anyone may ask.
async fn up(State(app): State<App>) -> Response {
    match app.health.is_stuck() {
        true => (StatusCode::SERVICE_UNAVAILABLE, "stuck\n").into_response(),
        false => "ok\n".into_response(),
    }
}

/// The browser may load styles, images and fonts from Warder, and send forms to it. Nothing else.
const CONTENT_SECURITY_POLICY: &str = "default-src 'none'; style-src 'self'; img-src 'self'; \
    font-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'";

/// The same, and it may run a script of Warder's own, which may ask Warder for more.
const POLICY_WITH_SCRIPT: &str = "default-src 'none'; style-src 'self'; img-src 'self'; \
    font-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'; script-src 'self'; \
    connect-src 'self'";

/// Lets the script on a page run. Only for a page that has one from `assets/`.
fn allow_script(page: &mut Response) {
    let policy = HeaderValue::from_static(POLICY_WITH_SCRIPT);
    page.headers_mut()
        .insert(header::CONTENT_SECURITY_POLICY, policy);
}

async fn protect(mut response: Response) -> Response {
    let headers = response.headers_mut();
    // Files that never change say so themselves.
    headers
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    headers
        .entry(header::CONTENT_SECURITY_POLICY)
        .or_insert(HeaderValue::from_static(CONTENT_SECURITY_POLICY));
    for (name, value) in [
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        // With `no-referrer`, browsers would not say where a form was sent from.
        (header::REFERRER_POLICY, "same-origin"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}

/// How long whoever has something sent waits to see whether the other side takes it. Most answer sooner.
const TIME_TO_SEE: Duration = Duration::from_secs(3);

/// Waits until an email or a test is `settled`, but not for long. The page that follows says what became of it.
async fn wait_to_see(app: &App, settled: impl Future<Output = ()>) {
    tokio::select! {
        () = settled => {}
        () = app.clock.sleep_until(app.clock.now() + TIME_TO_SEE) => {}
    }
}

/// A time, as pages show it.
fn date(time: &Timestamp) -> String {
    time.strftime("%-d %b %Y, %H:%M UTC").to_string()
}

/// A number, as pages show it: `1,234,567`, or `-1,234`.
fn number(number: impl Into<i64>) -> String {
    let number: i64 = number.into();
    let digits = number.unsigned_abs().to_string();
    let mut shown = String::from(if number < 0 { "-" } else { "" });
    for (position, digit) in digits.chars().enumerate() {
        if position > 0 && (digits.len() - position).is_multiple_of(3) {
            shown.push(',');
        }
        shown.push(digit);
    }
    shown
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

#[cfg(test)]
mod tests {
    #[test]
    fn numbers_have_a_comma_after_every_three_digits_from_the_end() {
        let shown = [
            0, 7, 123, 1234, 123_456, 1_234_567, -7, -123, -1234, -123_456,
        ];
        let expected = [
            "0",
            "7",
            "123",
            "1,234",
            "123,456",
            "1,234,567",
            "-7",
            "-123",
            "-1,234",
            "-123,456",
        ];
        assert_eq!(shown.map(super::number), expected);
        assert_eq!(super::number(i64::MIN), "-9,223,372,036,854,775,808");
    }
}
