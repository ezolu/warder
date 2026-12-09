//! Archived Projects, which take no new data and can only be read until they are unarchived (ADR 0012).

use std::time::Duration;

use rusqlite::Connection;
use serde_json::json;

use crate::{
    alerting::{MINUTE, PAGE, Team, issues},
    support::{
        browser::{Browser, Page},
        jobs::{Job, badge},
        people::set_up,
        sdk::{
            Answer, KeyIn, Sdk, answer, check_in_envelope, create_project, envelope, event_id, log,
            logs_envelope, open_until_it_shows,
        },
        server::TestServer,
        shop::{history, state},
        soon,
    },
};

const EVERY_CATEGORY: &str = "3600:error;default;log_item;log_byte;monitor;transaction;span;\
    replay;profile;profile_chunk;profile_chunk_ui;metric_bucket;metric;trace_metric;session;\
    attachment;feedback:project:project_archived";

/// Archives the Project whose settings are open, and returns them as they are then.
async fn archive(browser: &mut Browser, settings: &Page) -> Page {
    let archived = browser.submit(settings, "Archive Project", &[]).await;
    assert_eq!(archived.status, 200, "{}", archived.html);
    archived
}

/// Checks that everything was refused for an hour.
#[track_caller]
fn is_refused_for_an_hour(answer: &Answer) {
    assert_eq!(answer.status, 429, "{answer:?}");
    let limits = answer.header("x-sentry-rate-limits").unwrap();
    assert!(
        limits.starts_with(&format!("{EVERY_CATEGORY},")),
        "{limits}"
    );
    assert_eq!(answer.header("retry-after"), Some("3600"));
    assert!(!answer.body.contains("\"id\""), "{answer:?}");
}

#[tokio::test]
async fn an_archived_project_refuses_everything_for_an_hour_and_takes_it_again_once_unarchived() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let settings = create_project(&mut browser, "Checkout").await;
    let sdk = Sdk::new(&settings);
    let other = Sdk::new(&create_project(&mut browser, "Storefront").await);
    let settings = browser.open("/projects/1/settings").await;
    settings.shows("<b>Its data still expires</b>");
    let settings = archive(&mut browser, &settings).await;
    settings.shows("Archived on");

    let event = envelope(&event_id(1), &json!({ "message": "It broke" }));
    for key_in in [KeyIn::Header, KeyIn::Query, KeyIn::Envelope] {
        is_refused_for_an_hour(&sdk.send_with(key_in, &event).await);
    }
    is_refused_for_an_hour(&sdk.send(logs_envelope(&[log(0.0, "Paid")])).await);
    let check_in = json!({ "monitor_slug": "backup", "status": "ok" });
    is_refused_for_an_hour(&sdk.send(check_in_envelope(&check_in)).await);
    is_refused_for_an_hour(&sdk.send("{}\n{\"type\":\"session\"}\n{}\n").await);
    let store = format!("{}?sentry_key={}", sdk.store_address(), sdk.dsn.username());
    let store = reqwest::Client::new()
        .post(store)
        .body("{\"message\":\"It broke\"}");
    is_refused_for_an_hour(&answer(store).await);
    for method in [reqwest::Method::GET, reqwest::Method::POST] {
        let address = sdk.check_in_address("backup", "?status=ok");
        is_refused_for_an_hour(&answer(reqwest::Client::new().request(method, address)).await);
    }
    // Others are not refused.
    other
        .capture(&event_id(2), &json!({ "message": "It broke too" }))
        .await;
    server.clock.advance(Duration::from_secs(10));
    let refused = "4 Events while the Project was archived, 3 Check-ins while the Project was archived, \
        1 Log while the Project was archived.";
    open_until_it_shows(&mut browser, "/projects/1/issues", refused).await;

    // It is still archived after a restart.
    let server = server.stop().await.start().await;
    let mut browser = browser.on(&server);
    let settings = browser.open("/projects/1/settings").await;
    let sdk = Sdk::new(&settings);
    is_refused_for_an_hour(&sdk.send(&event).await);

    let settings = browser.submit(&settings, "Unarchive Project", &[]).await;
    assert_eq!(settings.status, 200, "{}", settings.html);
    assert!(!settings.html.contains("Archived on"));
    sdk.capture(&event_id(3), &json!({ "message": "It broke again" }))
        .await;
    open_until_it_shows(&mut browser, "/projects/1/issues", "It broke again").await;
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
async fn an_archived_project_leaves_every_view_across_projects_and_its_own_pages_still_open() {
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
    let settings = browser.open("/projects/1/settings").await;
    archive(&mut browser, &settings).await;

    let dashboard = browser.open("/").await;
    dashboard.shows("Stock");
    assert!(!dashboard.html.contains("Checkout"), "{}", dashboard.html);
    for (address, shown, left_out) in [
        ("/issues?state=all", "Stock broke", "Checkout broke"),
        ("/logs", "Stock said so", "Checkout said so"),
        (
            "/projects/2/issues",
            "Stock broke",
            "href=\"/projects/1/issues\"",
        ),
        ("/projects", "Stock", "Checkout"),
    ] {
        let page = browser.open(address).await;
        page.shows(shown);
        assert!(!page.html.contains(left_out), "{address}: {}", page.html);
    }
    let archived = browser.open("/projects?show=archived").await;
    archived.shows("Checkout");
    archived.shows("by Amira");
    assert!(!archived.html.contains("Stock"), "{}", archived.html);

    // The trace leads only to what is not archived, but from the Archived Project's own pages, to that too.
    let log = |page: &Page| page.logs()[0].link.clone();
    let stock_logs = browser.open("/projects/2/logs").await;
    let stock_log = browser.open(&log(&stock_logs)).await;
    stock_log.shows("Stock broke");
    assert!(
        !stock_log.html.contains("Checkout broke"),
        "{}",
        stock_log.html
    );
    let checkout_logs = browser.open("/projects/1/logs").await;
    checkout_logs.shows("Archived on");
    let checkout_log = browser.open(&log(&checkout_logs)).await;
    checkout_log.shows("Checkout broke");
    checkout_log.shows("Stock broke");
    let issue = browser.open("/projects/1/issues/1").await;
    issue.shows("Checkout broke");
    issue.shows("Stock said so");

    let settings = browser.open("/projects/1/settings").await;
    browser.submit(&settings, "Unarchive Project", &[]).await;
    browser.open("/").await.shows("Checkout");
    browser.open("/issues").await.shows("Checkout broke");
}

#[tokio::test]
async fn cron_monitors_expect_nothing_while_archived_and_wait_for_a_check_in_after() {
    const FIRST: &str = "/projects/1/cron-monitors/1";
    let mut job = Job::new().await;
    job.send("error", json!({})).await;
    job.until_recorded().await;
    job.browser
        .open(FIRST)
        .await
        .shows("Next run expected 2 Jan 2030, 00:00 UTC");
    assert_eq!(
        state(&job.browser.open("/projects/1/issues/1").await),
        "Open"
    );
    // One that arrived before is recorded after.
    let main = Connection::open(job.server.data_dir().join("warder.sqlite3")).unwrap();
    let refuse = "CREATE TRIGGER refuse BEFORE INSERT ON runs
        BEGIN SELECT raise(ABORT, 'refused by the test'); END";
    main.execute_batch(refuse).unwrap();
    job.send("ok", json!({ "environment": "staging" })).await;
    job.until_processing_failed().await;

    let settings = job.browser.open("/projects/1/settings").await;
    archive(&mut job.browser, &settings).await;
    main.execute_batch("DROP TRIGGER refuse").unwrap();
    job.pass(1);
    let staging = format!("{FIRST}?environment=staging");
    let page = open_until_it_shows(&mut job.browser, &staging, &badge("Succeeded")).await;
    assert!(!page.html.contains("Next run expected"), "{}", page.html);
    let page = job.browser.open(FIRST).await;
    page.shows("<b>Not expecting runs since 1 Jan 2030, 00:00 UTC.</b> Amira Khan stopped it.");
    assert!(!page.html.contains("Next run expected"));
    let issue = job.browser.open("/projects/1/issues/1").await;
    assert_eq!(state(&issue), "Resolved");
    assert_eq!(history(&issue)[0], "Resolved by Amira Khan");

    job.pass(2 * 24 * 60 * 60);
    let settings = job.browser.open("/projects/1/settings").await;
    let unarchived = job
        .browser
        .submit(&settings, "Unarchive Project", &[])
        .await;
    unarchived.shows("Archive Project");
    job.browser
        .open(FIRST)
        .await
        .shows("Not expecting runs since");
    let page = job.browser.open(&staging).await;
    assert!(!page.html.contains("Next run expected"), "{}", page.html);
    job.pass(24 * 60 * 60);
    // Had it expected runs, this would find them missed.
    job.send("ok", json!({})).await;
    let page = job.page().await;
    page.shows("Next run expected 5 Jan 2030, 00:00 UTC");
    assert!(!page.html.contains(&badge("Missed")), "{}", page.html);
}

#[tokio::test]
async fn what_waits_is_dropped_and_nothing_about_an_archived_project_is_sent_later() {
    let mut team = Team::start().await;
    team.add_rule("Everything", &[]).await;
    team.send("Card declined").await;
    team.send("Noise").await;
    team.until_listed("Noise").await;
    team.press(2, "Mute until then", &[("until", "2030-01-01T00:10")])
        .await;
    team.until_waiting("1 Notification with 2 Issues waits.")
        .await;
    // A test that hangs.
    team.receiver.reply("");
    let page = team.browser.open(PAGE).await;
    let (action, fields) = page.form("Send test");
    let mut browser = team.browser.clone();
    let pressed = tokio::spawn(async move { browser.post(&action, &fields).await });
    team.receiver.next().await;
    team.server.clock.advance(Duration::from_secs(3));
    soon(pressed).await.unwrap();

    let settings = team.browser.open("/projects/1/settings").await;
    archive(&mut team.browser, &settings).await;
    let page = team.browser.open(PAGE).await;
    page.shows("was interrupted.");
    assert!(
        !page.html.contains("waits. The next is due"),
        "{}",
        page.html
    );
    team.receiver.reply("HTTP/1.1 204 No Content\r\n\r\n");
    // The Mute ends while it is archived, which no rule tells.
    team.server.clock.advance(10 * MINUTE);
    team.until_history(2, "Mute ended").await;
    team.server.clock.advance(5 * MINUTE);

    let settings = team.browser.open("/projects/1/settings").await;
    team.browser
        .submit(&settings, "Unarchive Project", &[])
        .await;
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
