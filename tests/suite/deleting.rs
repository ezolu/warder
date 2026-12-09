//! Deleting a Project, which is then pending deletion for seven days, and restoring it (ADR 0013).

use std::time::Duration;

use serde_json::json;
use url::Url;

use crate::{
    alerting::{MINUTE, PAGE, Team, issues},
    support::{
        authenticator::set_up_2fa,
        browser::{Browser, Page},
        jobs::{Job, badge},
        mail::MailServer,
        people::{PASSWORD, accept, set_up, sign_in},
        sdk::{
            Sdk, answer, check_in_envelope, create_project, envelope, event_id, log, logs_envelope,
            open_until_it_shows,
        },
        server::TestServer,
        shop::{history, state},
    },
};

const SETTINGS: &str = "/projects/1/settings";
const PENDING: &str = "/projects?show=pending";

/// Deletes the Project whose settings are open, typing `name`, and returns what the browser shows then.
async fn delete(
    browser: &mut Browser,
    settings: &Page,
    name: &str,
    extra: &[(&str, &str)],
) -> Page {
    let mut typed = vec![("name", name), ("password", PASSWORD)];
    typed.extend_from_slice(extra);
    browser.submit(settings, "Delete Project", &typed).await
}

/// The same as `sdk`, for `server` after a restart, which listens elsewhere.
fn moved(sdk: &Sdk, server: &TestServer) -> Sdk {
    let origin: Url = server.origin().parse().unwrap();
    let mut dsn = sdk.dsn.clone();
    dsn.set_port(origin.port()).unwrap();
    Sdk::with_dsn(dsn.as_str())
}

/// Checks that the form to delete was refused, and says `why`.
#[track_caller]
fn is_refused(page: &Page, why: &str) {
    assert_eq!(page.status, 422, "{}", page.html);
    assert!(page.html.contains(why), "{}", page.html);
}

/// Checks that `page` is the one that every address of the Project called `name` shows while it is pending deletion.
#[track_caller]
fn is_closed(page: &Page, name: &str) {
    assert_eq!(page.status, 404, "{}", page.html);
    let heading = format!("<h1 id=\"closed\">{name} is pending deletion</h1>");
    assert!(page.html.contains(&heading), "{}", page.html);
}

#[tokio::test]
async fn an_owner_deletes_a_project_and_restores_it_as_it_was_with_the_same_dsn() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let settings = create_project(&mut browser, "Checkout").await;
    let sdk = Sdk::new(&settings);
    create_project(&mut browser, "Stock").await;
    sdk.capture(&event_id(1), &json!({ "message": "It broke" }))
        .await;
    open_until_it_shows(&mut browser, "/projects/1/issues", "It broke").await;

    let settings = browser.open(SETTINGS).await;
    settings.shows("Disk space is freed only by the Purge");
    settings.shows("Backups keep it longer");
    // No mail server, so nobody is told.
    assert!(!settings.html.contains("Every Owner is emailed"));
    let wrong = delete(&mut browser, &settings, "checkout", &[]).await;
    is_refused(&wrong, "Type the name exactly as it is shown.");
    let wrong = browser
        .submit(
            &settings,
            "Delete Project",
            &[("name", "Checkout"), ("password", "wrong")],
        )
        .await;
    is_refused(&wrong, "This password is wrong.");
    browser.open("/projects/1/issues").await.shows("It broke");

    let deleted = delete(&mut browser, &settings, "Checkout", &[]).await;
    assert_eq!(deleted.address, PENDING);
    deleted.shows("Checkout");
    deleted.shows("Purged on 8 Jan 2030");
    deleted.shows("Deleted by Amira Khan");
    let projects = browser.open("/projects").await;
    projects.shows("Stock");
    assert!(!projects.html.contains("Checkout"), "{}", projects.html);
    projects.shows("Pending deletion 1");

    let closed = browser.open("/projects/1/issues").await;
    is_closed(&closed, "Checkout");

    let restored = browser.submit(&deleted, "Restore", &[]).await;
    assert_eq!(restored.status, 200, "{}", restored.html);
    restored.shows("Checkout");
    let projects = browser.open("/projects").await;
    projects.shows("Checkout");
    browser.open("/projects/1/issues").await.shows("It broke");
    sdk.capture(&event_id(2), &json!({ "message": "It broke again" }))
        .await;
    open_until_it_shows(&mut browser, "/projects/1/issues", "It broke again").await;
}

#[tokio::test]
async fn an_archived_project_is_deleted_with_a_2fa_code_refuses_everything_and_returns_archived() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let (app, _) = set_up_2fa(&mut browser, &server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    let settings = browser.open(SETTINGS).await;
    let settings = browser.submit(&settings, "Archive Project", &[]).await;
    settings.shows("Archived on");

    let without = delete(&mut browser, &settings, "Checkout", &[]).await;
    is_refused(&without, "This code is wrong.");
    // The code that set 2FA up has been used.
    server.clock.advance(Duration::from_secs(30));
    let code = app.code(&server);
    let deleted = delete(&mut browser, &settings, "Checkout", &[("code", &code)]).await;
    assert_eq!(deleted.address, PENDING, "{}", deleted.html);
    let archived = browser.open("/projects?show=archived").await;
    assert!(!archived.html.contains("Checkout"), "{}", archived.html);

    let pending = "3600:error;default;log_item;log_byte;monitor;transaction;span;replay;profile;\
        profile_chunk;profile_chunk_ui;metric_bucket;metric;trace_metric;session;attachment;feedback:\
        project:project_pending_deletion,";
    let event = envelope(&event_id(1), &json!({ "message": "It broke" }));
    let check_in = json!({ "monitor_slug": "backup", "status": "ok" });
    for answer in [
        sdk.send(&event).await,
        sdk.send(logs_envelope(&[log(0.0, "Paid")])).await,
        sdk.send(check_in_envelope(&check_in)).await,
        answer(reqwest::Client::new().get(sdk.check_in_address("backup", "?status=ok"))).await,
    ] {
        assert_eq!(answer.status, 429, "{answer:?}");
        let limits = answer.header("x-sentry-rate-limits").unwrap();
        assert!(limits.starts_with(pending), "{limits}");
        assert_eq!(answer.header("retry-after"), Some("3600"));
    }
    // It stays pending deletion after a restart.
    let server = server.stop().await.start().await;
    let mut browser = browser.on(&server);
    let sdk = moved(&sdk, &server);
    assert_eq!(sdk.send(&event).await.status, 429);
    is_closed(&browser.open(SETTINGS).await, "Checkout");

    let pending = browser.open(PENDING).await;
    let restored = browser.submit(&pending, "Restore", &[]).await;
    assert_eq!(restored.address, "/projects?show=archived");
    restored.shows("Checkout");
    server.clock.advance(Duration::from_secs(10));
    let refused = "Refused in the last 24 hours:</b> 2 Events while the Project was pending deletion, \
        2 Check-ins while the Project was pending deletion, 1 Log while the Project was pending deletion.";
    let settings = open_until_it_shows(&mut browser, SETTINGS, refused).await;
    settings.shows("Archived on");
    let answer = sdk.send(&event).await;
    let limits = answer.header("x-sentry-rate-limits").unwrap();
    assert!(limits.contains(":project:project_archived,"), "{limits}");
}

/// Lets someone join with `role`, through an Invitation that `mail` takes, and returns their browser.
async fn join_by_email(
    server: &TestServer,
    mail: &mut MailServer,
    owner: &mut Browser,
    (name, email): (&str, &str),
    role: &str,
) -> Browser {
    let members = owner.open("/members").await;
    let fields = [("email", email), ("role", role)];
    owner.submit(&members, "Send Invitation", &fields).await;
    let invitation = mail.next().await.link();
    let invitation = invitation.strip_prefix(server.origin()).unwrap();
    accept(server, invitation, name).await.0
}

#[tokio::test]
async fn every_owner_is_emailed_who_deleted_it_and_the_last_day_to_restore_it() {
    let mut mail = MailServer::start();
    let server = TestServer::start_with_mail(&mail).await;
    let (mut amira, _) = set_up(&server).await;
    create_project(&mut amira, "Checkout").await;
    let owner = ("Omar Haddad", "omar@example.com");
    let mut omar = join_by_email(&server, &mut mail, &mut amira, owner, "owner").await;
    let admin = ("Ada Lovelace", "ada@example.com");
    let mut ada = join_by_email(&server, &mut mail, &mut amira, admin, "admin").await;
    server.clock.advance(Duration::from_secs(90 * 60));

    let settings = ada.open(SETTINGS).await;
    settings.shows("Only an Owner can delete a Project.");
    assert!(!settings.offers("Delete Project"));
    let settings = omar.open(SETTINGS).await;
    settings.shows("Every Owner is emailed.");
    settings.shows("until <b>8 Jan 2030, 01:30 UTC</b>");
    delete(&mut omar, &settings, "Checkout", &[]).await;

    let mut told = Vec::new();
    for _ in 0..2 {
        let email = mail.next().await;
        assert_eq!(
            email.subject,
            "Omar Haddad deleted the Project Checkout; it can be restored until 8 Jan 2030"
        );
        assert!(
            email.text.contains(
                "Omar Haddad deleted the Project Checkout of Acme & Sons on 1 Jan 2030, 01:30 UTC."
            ),
            "{}",
            email.text
        );
        assert!(
            email.text.contains("until 8 Jan 2030, 01:30 UTC"),
            "{}",
            email.text
        );
        let link = email.link();
        let pending = amira
            .open(link.strip_prefix(server.origin()).unwrap())
            .await;
        pending.shows("Deleted by Omar Haddad");
        told.push(email.recipient);
    }
    told.sort();
    assert_eq!(told, ["amira@example.com", "omar@example.com"]);
    // Not the Admin.
    server.clock.advance(Duration::from_secs(60));
    assert!(mail.is_empty());
}

const TRACE: &str = "0af7651916cd43dd8448eb211c80319c";

/// An Event and a Log of the same trace, from the Project of `sdk`.
async fn send_trace(sdk: &Sdk, name: &str) {
    let event = json!({
        "message": format!("{name} broke"),
        "contexts": { "trace": { "trace_id": TRACE, "span_id": "b7ad6b7169203331" } },
    });
    sdk.capture(&event_id(name.len()), &event).await;
    let mut log = log(1.0, &format!("{name} said so"));
    log["trace_id"] = TRACE.into();
    sdk.log(&[log]).await;
}

#[tokio::test]
async fn a_project_pending_deletion_leaves_every_page_that_shows_more_than_one() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let checkout = Sdk::new(&create_project(&mut browser, "Checkout").await);
    let stock = Sdk::new(&create_project(&mut browser, "Stock").await);
    send_trace(&checkout, "Checkout").await;
    send_trace(&stock, "Stock").await;
    open_until_it_shows(&mut browser, "/logs", "Checkout said so").await;
    open_until_it_shows(&mut browser, "/logs", "Stock said so").await;
    open_until_it_shows(&mut browser, "/issues", "Checkout broke").await;
    open_until_it_shows(&mut browser, "/issues", "Stock broke").await;
    let issue = browser.open("/projects/1/issues/1").await;
    browser
        .submit(&issue, "Add Label", &[("name", "Card")])
        .await;
    browser.open("/labels").await.shows("1 Issue");
    let stock_issue = browser.open("/projects/2/issues/2").await;
    stock_issue.shows("Checkout said so");

    let settings = browser.open(SETTINGS).await;
    delete(&mut browser, &settings, "Checkout", &[]).await;
    for (address, shown, left_out) in [
        ("/", "Stock", "Checkout"),
        ("/issues?state=all", "Stock broke", "Checkout broke"),
        ("/issues?state=all&label=1", "Card", "Checkout broke"),
        ("/logs", "Stock said so", "Checkout said so"),
        ("/labels", "0 Issues", "1 Issue"),
        ("/projects/2/issues/2", "Stock said so", "Checkout said so"),
        (
            "/projects?show=archived",
            "No archived Projects.",
            "Checkout",
        ),
    ] {
        let page = browser.open(address).await;
        page.shows(shown);
        assert!(!page.html.contains(left_out), "{address}: {}", page.html);
    }
    let stock_logs = browser.open("/projects/2/logs").await;
    let stock_log = browser.open(&stock_logs.logs()[0].link).await;
    stock_log.shows("Stock broke");
    assert!(!stock_log.html.contains("Checkout"), "{}", stock_log.html);

    let pending = browser.open(PENDING).await;
    browser.submit(&pending, "Restore", &[]).await;
    browser.open("/").await.shows("Checkout");
    browser.open("/labels").await.shows("1 Issue");
    browser
        .open("/projects/2/issues/2")
        .await
        .shows("Checkout said so");
}

#[tokio::test]
async fn cron_monitors_expect_nothing_while_pending_deletion_and_wait_for_a_check_in_after() {
    const FIRST: &str = "/projects/1/cron-monitors/1";
    let mut job = Job::new().await;
    job.send("error", json!({})).await;
    job.until_recorded().await;
    job.browser
        .open(FIRST)
        .await
        .shows("Next run expected 2 Jan 2030, 00:00 UTC");

    let settings = job.browser.open(SETTINGS).await;
    delete(&mut job.browser, &settings, "Shop", &[]).await;
    job.pass(2 * 24 * 60 * 60);
    let pending = job.browser.open(PENDING).await;
    let restored = job.browser.submit(&pending, "Restore", &[]).await;
    assert_eq!(restored.address, "/projects");
    let page = job.browser.open(FIRST).await;
    page.shows("<b>Not expecting runs since 1 Jan 2030, 00:00 UTC.</b> Amira Khan stopped it.");
    let issue = job.browser.open("/projects/1/issues/1").await;
    assert_eq!(state(&issue), "Resolved");
    assert_eq!(history(&issue)[0], "Resolved by Amira Khan");

    job.pass(24 * 60 * 60);
    // Had it expected runs, this would find them missed.
    job.send("ok", json!({})).await;
    let page = job.page().await;
    page.shows("Next run expected 5 Jan 2030, 00:00 UTC");
    assert!(!page.html.contains(&badge("Missed")), "{}", page.html);
}

#[tokio::test]
async fn what_waits_is_dropped_and_nothing_about_a_project_pending_deletion_is_sent_later() {
    let mut team = Team::start().await;
    team.add_rule("Everything", &[]).await;
    team.send("Card declined").await;
    team.until_waiting("1 Notification with 1 Issue waits.")
        .await;

    let settings = team.browser.open(SETTINGS).await;
    delete(&mut team.browser, &settings, "Shop", &[]).await;
    team.server.clock.advance(5 * MINUTE);
    let pending = team.browser.open(PENDING).await;
    team.browser.submit(&pending, "Restore", &[]).await;
    let page = team.browser.open(PAGE).await;
    assert!(
        !page.html.contains("waits. The next is due"),
        "{}",
        page.html
    );
    team.server.clock.advance(60 * MINUTE);
    team.until_idle().await;
    assert!(team.receiver.is_empty());

    team.send("Out of stock").await;
    team.until_waiting("1 Notification with 1 Issue waits.")
        .await;
    team.server.clock.advance(MINUTE);
    let notified = team.notified().await;
    let new = ("Out of stock".to_owned(), "new_issue".to_owned());
    assert_eq!(issues(&notified), [new]);
}

#[tokio::test]
async fn it_cannot_be_restored_once_its_seven_days_are_over_as_it_is_purged_then() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    create_project(&mut browser, "Checkout").await;
    let settings = browser.open(SETTINGS).await;
    let pending = delete(&mut browser, &settings, "Checkout", &[]).await;
    server
        .clock
        .advance(Duration::from_secs(7 * 24 * 60 * 60 - 1));
    let last = browser.open(PENDING).await;
    last.shows("(1 day left)");
    server.clock.advance(Duration::from_secs(1));
    // So long that the session has ended too. It is purged now, and it was the only one.
    let (mut browser, _) = sign_in(&server, "amira@example.com").await;
    let none = "Create your first Project";
    let purged = open_until_it_shows(&mut browser, PENDING, none).await;
    // With the forms of a page that was opened in time.
    for button in ["Restore", "Delete permanently"] {
        let (action, mut fields) = pending.form(button);
        fields.insert(
            "form_token".to_owned(),
            purged.field("form_token").attributes["value"].clone(),
        );
        let late = browser.post(&action, &fields).await;
        assert_eq!(late.address, PENDING, "{button}");
        late.shows(none);
    }
    assert_eq!(browser.open(SETTINGS).await.status, 404);
}

#[tokio::test]
async fn the_channels_of_a_project_pending_deletion_are_not_listed_for_the_members_they_email() {
    let mut mail = MailServer::start();
    let mut team = Team::start_with(Some(&mail)).await;
    team.email_member("Mailbox", "Amira Khan").await;
    let emailing = "Channels that email you: Mailbox (Shop)";
    team.browser.open("/account").await.shows(emailing);

    let settings = team.browser.open(SETTINGS).await;
    delete(&mut team.browser, &settings, "Shop", &[]).await;
    assert_eq!(mail.next().await.recipient, "amira@example.com");
    team.browser
        .open("/account")
        .await
        .shows("No Channel emails you.");
    let pending = team.browser.open(PENDING).await;
    team.browser.submit(&pending, "Restore", &[]).await;
    team.browser.open("/account").await.shows(emailing);
}

#[tokio::test]
async fn a_stream_of_its_logs_ends_once_it_is_deleted() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    sdk.log(&[log(0.0, "Paid")]).await;
    open_until_it_shows(&mut browser, "/projects/1/logs", "Paid").await;
    let page = browser.open("/projects/1/logs?view=stream").await;
    let mut live = browser.watch(&page).await;
    assert_eq!(live.next().await.unwrap().messages(), ["Paid"]);

    let settings = browser.open(SETTINGS).await;
    delete(&mut browser, &settings, "Checkout", &[]).await;
    // Not even a sign of life is sent.
    server.clock.advance(Duration::from_secs(60));
    assert_eq!(live.next_event().await, None);
}
