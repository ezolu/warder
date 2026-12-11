//! A binary built on the core, which passes an Extension (ADR 0017): what it is asked about what is taken, what the core
//! counts for it, and what becomes of what it refuses.

use std::time::Duration;

use jiff::Timestamp;
use rusqlite::Connection;
use serde_json::{Value, json};
use url::Url;
use warder::extension::{Answer, Asked, Carried, Category, Hour, Scope, Totals};

use crate::support::{
    browser::Page,
    extension::{TestExtension, over_quota, paused, refuse},
    people::{PASSWORD, set_up},
    sdk::{
        START, Sdk, answer, create_project, envelope, event_id, log, logs_envelope,
        open_until_it_shows, until_processed,
    },
    server::TestServer,
    soon,
};

const STOP_LIST: &str = "86400:transaction;span;replay;profile;profile_chunk;profile_chunk_ui;\
    metric_bucket;metric;trace_metric;session;attachment;feedback:organization:unsupported";

const HOUR: Duration = Duration::from_secs(60 * 60);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// 2030-01-01 00:00 UTC, when the server starts.
fn start() -> Timestamp {
    "2030-01-01T00:00:00Z".parse().unwrap()
}

fn event(number: usize) -> String {
    envelope(&event_id(number), &json!({ "message": "It broke" }))
}

/// An envelope with an Event and a batch of `logs`.
fn event_and_logs(number: usize, logs: &[Value]) -> String {
    let logs = logs_envelope(logs);
    event(number) + logs.split_once('\n').unwrap().1
}

/// How many bytes [`log`] makes of a Log with `message`: those of the message, and of `sentry.sdk.name` and `test`.
fn bytes_of(message: &str) -> i64 {
    (message.len() + "sentry.sdk.name".len() + "test".len()) as i64
}

fn totals(events: i64, log_bytes: i64) -> Totals {
    Totals { events, log_bytes }
}

/// What was asked, without the ids, which these tests know.
fn what(asked: &Asked) -> (i64, Category, i64, Totals, Totals) {
    let Carried { category, quantity } = asked.carries;
    let project = asked.project_id;
    (
        project,
        category,
        quantity,
        asked.organisation,
        asked.this_hour,
    )
}

fn hour(at: Timestamp, events: i64, log_bytes: i64) -> Hour {
    Hour {
        at,
        taken: totals(events, log_bytes),
    }
}

/// What the Project with the id `project` sent in each hour of the first day.
async fn hours(server: &TestServer, project: i64) -> Vec<Hour> {
    let usage = server.usage();
    let until = start() + 40 * DAY;
    usage.hours(project, start(), until).await.unwrap()
}

#[tokio::test]
async fn an_extension_is_asked_about_each_event_and_batch_of_logs_with_what_was_taken_before() {
    let extension = TestExtension::new();
    let server = TestServer::start_with_extension(extension.clone()).await;
    let (mut browser, _) = set_up(&server).await;
    let checkout = Sdk::new(&create_project(&mut browser, "Checkout").await);
    let stock = Sdk::new(&create_project(&mut browser, "Stock").await);

    checkout
        .capture(&event_id(1), &json!({ "message": "It broke" }))
        .await;
    let typed = json!({
        "timestamp": START,
        "level": "info",
        "body": "Shipped",
        "attributes": {
            "items": { "value": 3, "type": "integer" },
            "gift": { "value": true, "type": "boolean" },
            "weight": { "value": 1.5, "type": "double" },
            "note": "by hand",
        },
    });
    // The message, and each name with its value, where a number is 8 bytes and true is 1.
    let typed_bytes = (7 + 5 + 8 + 4 + 1 + 6 + 8 + 4 + 7) as i64;
    let first_logs = bytes_of("Paid") + typed_bytes;
    checkout.log(&[log(0.0, "Paid"), typed]).await;
    let check_in = json!({ "monitor_slug": "backup", "status": "ok" });
    checkout.check_in(&check_in).await;
    stock
        .capture(&event_id(2), &json!({ "message": "Out of stock" }))
        .await;
    let both = checkout.send(event_and_logs(3, &[log(0.0, "Sent")])).await;
    assert_eq!(both.status, 200, "{both:?}");
    let store = checkout.store_address();
    let store = format!("{store}?sentry_key={}", checkout.dsn.username());
    let alone = reqwest::Client::new().post(store).body("{}");
    assert_eq!(answer(alone).await.status, 200);

    let asked = extension.asked();
    assert!(asked.iter().all(|asked| asked.organisation_id == 1));
    let (events, logs) = (Category::Events, Category::Logs);
    let all = first_logs + bytes_of("Sent");
    assert_eq!(
        asked.iter().map(what).collect::<Vec<_>>(),
        [
            (1, events, 1, totals(0, 0), totals(0, 0)),
            (1, logs, 2, totals(1, 0), totals(1, 0)),
            // Never about Check-ins.
            (2, events, 1, totals(1, first_logs), totals(0, 0)),
            // Both before either is saved.
            (1, events, 1, totals(2, first_logs), totals(1, first_logs)),
            (1, logs, 1, totals(2, first_logs), totals(1, first_logs)),
            (1, events, 1, totals(3, all), totals(2, all)),
        ]
    );
    let usage = server.usage();
    assert_eq!(usage.totals(1), totals(4, all));
    assert_eq!(usage.totals(2), totals(0, 0));
    assert_eq!(hours(&server, 1).await, [hour(start(), 3, all)]);
    assert_eq!(hours(&server, 2).await, [hour(start(), 1, 0)]);

    // Once it is stored, it is counted the same.
    until_processed(&mut browser, &checkout, 9).await;
    until_processed(&mut browser, &stock, 9).await;
    extension.asked();
    assert_eq!(server.usage().totals(1), totals(6, all));
    assert_eq!(hours(&server, 1).await, [hour(start(), 4, all)]);

    // A new hour starts again, and the totals go on.
    server.clock.advance(HOUR);
    checkout
        .capture(&event_id(4), &json!({ "message": "It broke" }))
        .await;
    let asked = extension.asked();
    let asked: Vec<_> = asked.iter().map(what).collect();
    assert_eq!(asked, [(1, events, 1, totals(6, all), totals(0, 0))]);
    let server = server.stop().await.start().await;
    let checkout = Sdk::new(&browser.on(&server).open("/projects/1/settings").await);
    checkout.log(&[log(3600.0, "Paid")]).await;
    let asked = extension.asked();
    let asked: Vec<_> = asked.iter().map(what).collect();
    assert_eq!(asked, [(1, logs, 1, totals(7, all), totals(1, 0))]);
    let later = all + bytes_of("Paid");
    assert_eq!(server.usage().totals(1), totals(7, later));
    let expected = [
        hour(start(), 4, all),
        hour(start() + HOUR, 1, bytes_of("Paid")),
    ];
    assert_eq!(hours(&server, 1).await, expected);
}

/// The line about what was refused, as a person reads it, if the page has one.
fn refused(page: &Page) -> Option<String> {
    assert_eq!(page.status, 200);
    let (_, line) = page.html.split_once("Refused in the last 24 hours:")?;
    let line = line.split_once("</p>").unwrap().0.replace("</b>", "");
    Some(line.trim().to_owned())
}

/// Waits until the server sleeps before it saves what it refused, and lets that time pass.
async fn let_it_save(server: &TestServer) {
    let due = soon(server.clock.next_deadline()).await;
    let wait = due.duration_since(server.clock.now());
    server.clock.advance(wait.try_into().unwrap());
}

#[tokio::test]
async fn what_an_extension_refuses_is_answered_by_the_rules_and_shown_with_the_other_refusals() {
    let extension = TestExtension::new();
    let server = TestServer::start_with_extension(extension.clone()).await;
    let (mut browser, _) = set_up(&server).await;
    let checkout = Sdk::new(&create_project(&mut browser, "Checkout").await);
    let stock = Sdk::new(&create_project(&mut browser, "Stock").await);
    extension.answer(|asked| match asked.organisation.events {
        ..2 => Answer::Take,
        _ => refuse(&[Category::Events], Scope::Organisation, 3600, over_quota()),
    });
    for number in 1..=2 {
        assert_eq!(checkout.send(event(number)).await.status, 200);
    }
    let over = format!("3600:error:organization:over_quota,{STOP_LIST}");
    for sdk in [&checkout, &stock] {
        let refused = sdk.send(event(3)).await;
        assert_eq!(refused.status, 429, "{refused:?}");
        assert_eq!(refused.header("x-sentry-rate-limits"), Some(&over[..]));
        assert_eq!(refused.header("retry-after"), Some("3600"));
        let error = refused.header("x-sentry-error");
        assert_eq!(error, Some("refused: Events over the monthly quota"));
        assert!(!refused.body.contains("\"id\""), "{refused:?}");
    }
    // The rest of an envelope is taken.
    let refused = checkout.send(event_and_logs(4, &[log(0.0, "Paid")])).await;
    assert_eq!(refused.status, 429, "{refused:?}");
    assert_eq!(refused.header("x-sentry-rate-limits"), Some(&over[..]));
    let store = checkout.store_address();
    let store = format!("{store}?sentry_key={}", checkout.dsn.username());
    let alone = reqwest::Client::new().post(store).body("{}");
    assert_eq!(answer(alone).await.status, 429);

    // An SDK is told of what is refused although it did not send it, and what it sent is taken.
    extension.answer(|_| refuse(&[Category::Logs], Scope::Project, 0, paused()));
    let taken = checkout.send(event(5)).await;
    assert_eq!(taken.status, 200, "{taken:?}");
    assert_eq!(taken.body, json!({ "id": event_id(5) }).to_string());
    let told = Some("1:log_item;log_byte:project:paused");
    assert_eq!(taken.header("x-sentry-rate-limits"), told);
    assert_eq!(taken.header("retry-after"), None);
    let refused = checkout
        .send(logs_envelope(&[log(0.0, "Lost"), log(0.0, "Lost")]))
        .await;
    assert_eq!(refused.status, 429, "{refused:?}");
    let limits = format!("1:log_item;log_byte:project:paused,{STOP_LIST}");
    assert_eq!(refused.header("x-sentry-rate-limits"), Some(&limits[..]));
    // It is asked once about each category of a request, and a refusal holds for all that it names.
    extension.asked();
    let more_logs = logs_envelope(&[log(0.0, "Lost")]);
    let both = event_and_logs(6, &[log(0.0, "Lost")]) + more_logs.split_once('\n').unwrap().1;
    let both = checkout.send(both).await;
    assert_eq!(both.status, 429, "{both:?}");
    assert!(both.body.contains(&event_id(6)), "{both:?}");
    assert_eq!(both.header("x-sentry-rate-limits"), Some(&limits[..]));
    let asked: Vec<_> = extension
        .asked()
        .iter()
        .map(|it| it.carries.category)
        .collect();
    assert_eq!(asked, [Category::Events]);

    extension.answer(|_| Answer::Take);
    until_processed(&mut browser, &checkout, 9).await;
    let logs = open_until_it_shows(&mut browser, "/projects/1/logs", "Paid").await;
    assert!(!logs.html.contains("Lost"));
    let_it_save(&server).await;
    let line =
        "4 Logs while the plan was &#60;b&#62;paused&#60;/b&#62;, 3 Events over the monthly quota.";
    let page = open_until_it_shows(&mut browser, "/projects/1/issues", "monthly quota").await;
    assert_eq!(refused_line(&page).as_deref(), Some(line));
    let page = browser.open("/projects/2/settings").await;
    assert_eq!(
        refused_line(&page).unwrap(),
        "1 Event over the monthly quota."
    );
    let health = browser.open("/members").await;
    let health = browser.open(&health.link("Self-health").unwrap()).await;
    health.shows("<b>Checkout</b>: 3 Events over the monthly quota");
    health.shows("<b>Checkout</b>: 4 Logs while the plan was &#60;b&#62;paused&#60;/b&#62;");
    // What it refused is shown again after a restart, with its words.
    let server = server.stop().await.start().await;
    let page = browser.on(&server).open("/projects/1/issues").await;
    assert_eq!(refused_line(&page).as_deref(), Some(line));
}

/// The same as [`refused`], with the markup of what a stranger may have written kept escaped.
fn refused_line(page: &Page) -> Option<String> {
    assert!(!page.html.contains("<b>paused</b>"));
    refused(page)
}

#[tokio::test]
async fn the_extension_is_asked_after_the_checks_of_the_project_and_never_about_check_ins() {
    let extension = TestExtension::new();
    let server = TestServer::start_with_extension(extension.clone()).await;
    let (mut browser, _) = set_up(&server).await;
    let settings = create_project(&mut browser, "Checkout").await;
    let checkout = Sdk::new(&settings);
    let limited = browser
        .submit(&settings, "Save limit", &[("rate_limit", "1")])
        .await;
    assert_eq!(limited.status, 200);
    let archived = Sdk::new(&create_project(&mut browser, "Old shop").await);
    let stock = Sdk::new(&create_project(&mut browser, "Stock").await);
    let old = browser.open("/projects/2/settings").await;
    browser.submit(&old, "Archive Project", &[]).await;
    extension.answer(|asked| match asked.carries.category {
        Category::Events => refuse(&[Category::Events], Scope::Project, 60, over_quota()),
        Category::Logs => Answer::Take,
    });

    let mut wrong: Url = checkout.dsn.clone();
    wrong
        .set_username("0123456789abcdef0123456789abcdef")
        .unwrap();
    assert_eq!(
        Sdk::with_dsn(wrong.as_str()).send(event(1)).await.status,
        403
    );
    assert_eq!(archived.send(event(1)).await.status, 429);
    assert_eq!(extension.asked().len(), 0);
    extension.answer(|_| Answer::Take);
    assert_eq!(checkout.send(event(1)).await.status, 200);
    let over_the_limit = checkout.send(event(2)).await;
    let limit = over_the_limit.header("x-sentry-rate-limits").unwrap();
    assert!(limit.starts_with("60:error:project:rate_limit,"), "{limit}");
    assert_eq!(extension.asked().len(), 1);

    // It comes before room, and the free-space floor is the room on the disk.
    extension.answer(|asked| match asked.carries.category {
        Category::Events => refuse(&[Category::Events], Scope::Project, 60, over_quota()),
        Category::Logs => Answer::Take,
    });
    server.disk.set_available(0);
    server.clock.advance(Duration::from_secs(1));
    let refused = stock.send(event(1)).await;
    let limit = refused.header("x-sentry-rate-limits").unwrap();
    assert!(limit.starts_with("60:error:project:over_quota,"), "{limit}");
    let refused = stock.send(logs_envelope(&[log(0.0, "Paid")])).await;
    let limit = refused.header("x-sentry-rate-limits").unwrap();
    assert!(
        limit.starts_with("60:log_item;log_byte:project:low_disk,"),
        "{limit}"
    );
    assert_eq!(extension.asked().len(), 2);

    // Check-ins are taken whatever it would say.
    extension.answer(|_| {
        refuse(
            &[Category::Events, Category::Logs],
            Scope::Organisation,
            60,
            over_quota(),
        )
    });
    let check_in = json!({ "monitor_slug": "backup", "status": "ok" });
    stock.check_in(&check_in).await;
    let address = stock.check_in_address("backup", "?status=ok");
    assert_eq!(
        answer(reqwest::Client::new().get(address)).await.status,
        200
    );
    assert_eq!(extension.asked().len(), 0);
}

#[tokio::test]
async fn ingest_opens_only_once_the_extension_is_ready_and_the_pages_before() {
    let (extension, ready) = TestExtension::not_ready();
    let server = TestServer::start_with_extension(extension.clone()).await;
    let (mut browser, _) = set_up(&server).await;
    let checkout = Sdk::new(&create_project(&mut browser, "Checkout").await);
    let sending = tokio::spawn({
        let checkout = checkout.clone();
        async move { checkout.send(event(1)).await }
    });
    // Pages are open meanwhile.
    browser.open("/projects/1/issues").await.shows("Checkout");
    assert!(!sending.is_finished());
    assert_eq!(extension.asked().len(), 0);
    ready.send(()).unwrap();
    let taken = soon(sending).await.unwrap();
    assert_eq!(taken.status, 200, "{taken:?}");
    assert_eq!(extension.asked().len(), 1);
    open_until_it_shows(&mut browser, "/projects/1/issues", "It broke").await;
}

/// Makes every Event fail whose Issue would be called `title`, as if Warder had a bug.
fn refuse_to_store(server: &TestServer, title: &str) {
    let main = Connection::open(server.data_dir().join("warder.sqlite3")).unwrap();
    let sql = format!(
        "CREATE TRIGGER refuse BEFORE INSERT ON issues WHEN new.title = '{title}'
        BEGIN SELECT raise(ABORT, 'refused by the test'); END"
    );
    main.execute_batch(&sql).unwrap();
}

/// Waits until `sql` counts `count` in the server's Backlog, which no page shows.
async fn until_backlog(server: &TestServer, sql: &str, count: i64) {
    let backlog = Connection::open(server.data_dir().join("backlog.sqlite3")).unwrap();
    let counted = || {
        backlog
            .query_row(sql, [], |row| row.get::<_, i64>(0))
            .unwrap()
    };
    soon(async {
        while counted() != count {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
}

#[tokio::test]
async fn what_was_taken_still_counts_once_whatever_becomes_of_it() {
    let extension = TestExtension::new();
    let server = TestServer::start_with_extension(extension.clone()).await;
    let (mut browser, _) = set_up(&server).await;
    let checkout = Sdk::new(&create_project(&mut browser, "Checkout").await);
    let stock = Sdk::new(&create_project(&mut browser, "Stock").await);
    let paid = bytes_of("Paid");

    // What waits in the Backlog when the server stops.
    server.break_disk();
    for number in 1..=3 {
        let sent = checkout
            .send(event_and_logs(number, &[log(0.0, "Paid")]))
            .await;
        assert_eq!(sent.status, 200, "{sent:?}");
    }
    stock.log(&[log(0.0, "Paid")]).await;
    let server = server.stop().await.start().await;
    let usage = server.usage();
    assert_eq!(usage.totals(1), totals(3, 4 * paid));
    assert_eq!(hours(&server, 1).await, [hour(start(), 3, 3 * paid)]);
    server.mend_disk();
    server.clock.advance(Duration::from_secs(10));
    let mut browser = browser.on(&server);
    let checkout = Sdk::new(&browser.open("/projects/1/settings").await);
    until_processed(&mut browser, &checkout, 9).await;
    assert_eq!(usage.totals(1), totals(4, 4 * paid));
    let server = server.stop().await.start().await;
    let mut browser = browser.on(&server);
    assert_eq!(server.usage().totals(1), totals(4, 4 * paid));
    assert_eq!(hours(&server, 1).await, [hour(start(), 4, 3 * paid)]);

    // What is set aside.
    let checkout = Sdk::new(&browser.open("/projects/1/settings").await);
    refuse_to_store(&server, "Bad");
    checkout
        .capture(&event_id(10), &json!({ "message": "Bad" }))
        .await;
    for tries in 1..3 {
        until_backlog(&server, "SELECT coalesce(sum(failed), 0) FROM tries", tries).await;
        soon(server.clock.next_deadline()).await;
        server.clock.advance(Duration::from_secs(1));
    }
    until_backlog(&server, "SELECT count(*) FROM set_aside", 1).await;
    let server = server.stop().await.start().await;
    let mut browser = browser.on(&server);
    assert_eq!(server.usage().totals(1), totals(5, 4 * paid));
    assert_eq!(hours(&server, 1).await, [hour(start(), 5, 3 * paid)]);

    // What is purged, also from the Backlog, where it waits to be tried again.
    let stock = Sdk::new(&browser.open("/projects/2/settings").await);
    stock
        .capture(&event_id(11), &json!({ "message": "Bad" }))
        .await;
    until_backlog(&server, "SELECT coalesce(sum(failed), 0) FROM tries", 1).await;
    assert_eq!(hours(&server, 2).await, [hour(start(), 1, paid)]);
    let settings = browser.open("/projects/2/settings").await;
    let typed = [("name", "Stock"), ("password", PASSWORD)];
    browser.submit(&settings, "Delete Project", &typed).await;
    let pending = browser.open("/projects?show=pending").await;
    browser.submit(&pending, "Delete permanently", &typed).await;
    open_until_it_shows(
        &mut browser,
        "/projects?show=pending",
        "No Projects are pending deletion.",
    )
    .await;
    until_backlog(&server, "SELECT count(*) FROM envelopes", 0).await;
    assert_eq!(server.usage().totals(1), totals(6, 4 * paid));
    assert_eq!(hours(&server, 2).await, []);
    let server = server.stop().await.start().await;
    assert_eq!(server.usage().totals(1), totals(6, 4 * paid));

    // What expires: the hours after 35 days, and never the totals.
    let mut browser = browser.on(&server);
    let checkout = Sdk::new(&browser.open("/projects/1/settings").await);
    server.clock.advance(35 * DAY);
    checkout.log(&[log(35.0 * 86400.0, "Paid")]).await;
    let marker = json!({ "message": "Marker" });
    checkout.capture(&event_id(12), &marker).await;
    soon(async {
        while hours(&server, 1).await.len() < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    let later = start() + 35 * DAY;
    let expected = [hour(start(), 5, 3 * paid), hour(later, 1, paid)];
    assert_eq!(hours(&server, 1).await, expected);
    server.clock.advance(DAY);
    soon(async {
        while hours(&server, 1).await.len() > 1 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert_eq!(hours(&server, 1).await, [hour(later, 1, paid)]);
    assert_eq!(server.usage().totals(1), totals(7, 5 * paid));
}

#[tokio::test]
async fn an_envelope_that_is_processed_again_is_counted_once() {
    let extension = TestExtension::new();
    let server = TestServer::start_with_extension(extension.clone()).await;
    let (mut browser, _) = set_up(&server).await;
    let checkout = Sdk::new(&create_project(&mut browser, "Checkout").await);
    // It stays in the Backlog once it is stored, as if Warder had stopped in between.
    let backlog = Connection::open(server.data_dir().join("backlog.sqlite3")).unwrap();
    let keep = "CREATE TRIGGER keep BEFORE DELETE ON envelopes
        BEGIN SELECT raise(ABORT, 'kept by the test'); END";
    backlog.execute_batch(keep).unwrap();
    let sent = checkout.send(event_and_logs(1, &[log(0.0, "Paid")])).await;
    assert_eq!(sent.status, 200, "{sent:?}");
    open_until_it_shows(&mut browser, "/projects/1/issues", "It broke").await;
    until_backlog(&server, "SELECT coalesce(sum(failed), 0) FROM tries", 1).await;
    // It is stored again.
    soon(server.clock.next_deadline()).await;
    server.clock.advance(Duration::from_secs(10));
    until_backlog(&server, "SELECT coalesce(sum(failed), 0) FROM tries", 2).await;
    backlog.execute_batch("DROP TRIGGER keep").unwrap();
    soon(server.clock.next_deadline()).await;
    server.clock.advance(Duration::from_secs(10));
    until_backlog(&server, "SELECT count(*) FROM envelopes", 0).await;
    let paid = bytes_of("Paid");
    assert_eq!(server.usage().totals(1), totals(1, paid));
    let server = server.stop().await.start().await;
    assert_eq!(server.usage().totals(1), totals(1, paid));
    assert_eq!(hours(&server, 1).await, [hour(start(), 1, paid)]);
}
