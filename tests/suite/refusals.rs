//! Rate limits, and what Members learn about data that did not arrive.

use std::time::Duration;

use rusqlite::Connection;
use serde_json::json;

use crate::support::{
    browser::{Browser, Page},
    people::{PASSWORD, set_up},
    sdk::{Answer, Sdk, answer, create_project, envelope, event_id, open_until_it_shows},
    server::TestServer,
    soon,
};

const STOP_LIST: &str = "86400:transaction;span;replay;profile;profile_chunk;profile_chunk_ui;\
    metric_bucket;metric;trace_metric;session;attachment;feedback:organization:unsupported";

/// Creates a Project that may send `limit` Events a minute.
async fn create_limited(browser: &mut Browser, name: &str, limit: &str) -> (Page, Sdk) {
    let settings = create_project(browser, name).await;
    let fields = [("rate_limit", limit)];
    let settings = browser.submit(&settings, "Save limit", &fields).await;
    let sdk = Sdk::new(&settings);
    (settings, sdk)
}

fn event(number: usize) -> String {
    envelope(&event_id(number), &json!({ "message": "It broke" }))
}

/// Checks that only Events were refused, for `seconds`.
#[track_caller]
fn is_over_the_limit(answer: &Answer, seconds: u32) {
    assert_eq!(answer.status, 429, "{answer:?}");
    let limits = format!("{seconds}:error:project:rate_limit,{STOP_LIST}");
    assert_eq!(answer.header("x-sentry-rate-limits"), Some(&limits[..]));
    let retry_after = answer.header("retry-after");
    assert_eq!(retry_after, Some(&seconds.to_string()[..]));
    assert!(!answer.body.contains("\"id\""), "{answer:?}");
}

#[tokio::test]
async fn events_over_the_rate_limit_are_refused_until_its_minute_is_over() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let (_, sdk) = create_limited(&mut browser, "Checkout", "3").await;
    let other = Sdk::new(&create_project(&mut browser, "Storefront").await);
    // The minute starts with the first Event.
    server.clock.advance(Duration::from_secs(30));
    assert_eq!(sdk.send(event(1)).await.status, 200);
    server.clock.advance(Duration::from_millis(20_500));
    assert_eq!(sdk.send(event(2)).await.status, 200);
    // What is not taken does not count.
    assert_eq!(sdk.send("{}\n{\"type\":\"event\"}\n[]").await.status, 400);
    assert_eq!(sdk.send("{}\n{\"type\":\"session\"}\n{}").await.status, 200);
    assert_eq!(sdk.send(event(3)).await.status, 200);

    is_over_the_limit(&sdk.send(event(4)).await, 40);
    let store = sdk.store_address();
    let store = format!("{store}?sentry_key={}", sdk.dsn.username());
    let alone = reqwest::Client::new().post(store).body("{}");
    is_over_the_limit(&answer(alone).await, 40);
    assert_eq!(sdk.send("{}").await.status, 200);
    for number in 0..4 {
        assert_eq!(other.send(event(number)).await.status, 200);
    }
    server.clock.advance(Duration::from_millis(39_499));
    is_over_the_limit(&sdk.send(event(5)).await, 1);

    server.clock.advance(Duration::from_millis(1));
    for number in 6..9 {
        assert_eq!(sdk.send(event(number)).await.status, 200);
    }
    is_over_the_limit(&sdk.send(event(9)).await, 60);
    open_until_it_shows(&mut browser, "/projects/1/issues", "6 Events").await;
}

#[tokio::test]
async fn a_new_rate_limit_holds_at_once_and_after_a_restart() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let (settings, sdk) = create_limited(&mut browser, "Checkout", "1").await;
    assert_eq!(sdk.send(event(1)).await.status, 200);
    is_over_the_limit(&sdk.send(event(2)).await, 60);
    for (limit, more) in [("3", 2), ("2", 0), ("", 5), ("1", 1)] {
        let fields = [("rate_limit", limit)];
        browser.submit(&settings, "Save limit", &fields).await;
        for number in 0..more {
            let status = sdk.send(event(number)).await.status;
            assert_eq!(status, 200, "{limit:?}: {number}");
        }
        if !limit.is_empty() {
            is_over_the_limit(&sdk.send(event(9)).await, 60);
        }
    }

    let server = server.stop().await.start().await;
    let settings = browser.on(&server).open("/projects/1/settings").await;
    let sdk = Sdk::new(&settings);
    assert_eq!(sdk.send(event(1)).await.status, 200);
    is_over_the_limit(&sdk.send(event(2)).await, 60);
}

#[tokio::test]
async fn events_over_the_rate_limit_are_refused_while_the_writer_is_busy() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let (_, sdk) = create_limited(&mut browser, "Checkout", "1").await;
    // The writer waits for this for up to 5 seconds.
    let backlog = Connection::open(server.data_dir().join("backlog.sqlite3")).unwrap();
    backlog.execute_batch("BEGIN IMMEDIATE").unwrap();
    let waits = tokio::spawn({
        let sdk = sdk.clone();
        async move { sdk.send(event(1)).await.status }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    is_over_the_limit(&sdk.send(event(2)).await, 60);
    assert!(!waits.is_finished());
    backlog.execute_batch("COMMIT").unwrap();
    assert_eq!(waits.await.unwrap(), 200);
}

/// The SDK has to learn of the limit, and some read it only from a `429`.
#[tokio::test]
async fn a_limit_is_named_once_and_in_a_429_whatever_else_is_refused() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let (_, sdk) = create_limited(&mut browser, "Checkout", "1").await;
    let logs = format!(
        "{{\"type\":\"log\"}}\n{}\n",
        "a".repeat(2 * 1024 * 1024 + 1)
    );
    let (header, item) = {
        let event = event(2);
        let (header, item) = event.split_once('\n').unwrap();
        (header.to_owned(), item.to_owned())
    };
    assert_eq!(sdk.send(event(1)).await.status, 200);
    for envelope in [
        format!("{header}\n{item}{logs}"),
        format!("{header}\n{logs}{item}"),
        // However many there are, the limit is named once.
        format!("{header}\n{}", item.repeat(1000)),
    ] {
        is_over_the_limit(&sdk.send(envelope).await, 60);
    }
}

const REFUSED: &str = "Refused in the last 24 hours:";

/// The line about what was refused, as a person reads it, if the page has one.
fn refused(page: &Page) -> Option<String> {
    assert_eq!(page.status, 200);
    let (_, line) = page.html.split_once(REFUSED)?;
    let line = line.split_once("</p>").unwrap().0.replace("</b>", "");
    Some(line.trim().to_owned())
}

/// Waits until the server sleeps before it saves what it counted, and lets that time pass.
async fn let_it_save(server: &TestServer) {
    let due = soon(server.clock.next_deadline()).await;
    let wait = due.duration_since(server.clock.now());
    server.clock.advance(wait.try_into().unwrap());
}

#[tokio::test]
async fn every_member_sees_for_24_hours_how_much_was_refused_and_why() {
    let server = TestServer::start_at("http://example.com").await;
    let (mut browser, _) = set_up(&server).await;
    let (_, mut sdk) = create_limited(&mut browser, "Checkout", "1").await;
    create_project(&mut browser, "Storefront").await;
    let host = server.address();
    sdk.dsn.set_host(Some("127.0.0.1")).unwrap();
    sdk.dsn.set_port(Some(host.port())).unwrap();
    assert_eq!(sdk.send(event(1)).await.status, 200);
    open_until_it_shows(&mut browser, "/projects/1/issues", "It broke").await;
    // Nothing was counted, so there is nothing to save.
    assert_eq!(server.clock.deadlines(), []);

    for number in 0..1_200 {
        is_over_the_limit(&sdk.send(event(number)).await, 60);
    }
    let due = soon(server.clock.next_deadline()).await;
    assert_eq!(due.to_string(), "2030-01-01T00:00:10Z");
    server.clock.advance(Duration::from_millis(9_999));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(refused(&browser.open("/projects/1/issues").await), None);
    server.clock.advance(Duration::from_millis(1));
    open_until_it_shows(&mut browser, "/projects/1/issues", REFUSED).await;
    // Time to start waiting again, which it must not.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(server.clock.deadlines(), []);

    // They are added to what was saved before.
    is_over_the_limit(&sdk.send(event(1)).await, 50);
    let_it_save(&server).await;
    let line = "1,201 Events over the Rate limit.";
    open_until_it_shows(&mut browser, "/projects/1/issues", line).await;

    let mut server = server;
    for role in ["viewer", "contributor", "admin", "owner"] {
        server = server.stop().await.with_role(role).await.start().await;
        let mut browser = browser.on(&server);
        for page in ["issues", "issues/1", "settings"] {
            let page = browser.open(&format!("/projects/1/{page}")).await;
            assert_eq!(refused(&page).as_deref(), Some(line), "{role}");
        }
        for other in [
            "/",
            "/projects",
            "/projects/2/issues",
            "/projects/2/settings",
        ] {
            assert_eq!(refused(&browser.open(other).await), None, "{role}: {other}");
        }
    }
    let mut browser = browser.on(&server);
    server.clock.advance(Duration::from_secs(24 * 60 * 60 - 20));
    let page = browser.open("/projects/1/issues").await;
    assert_eq!(refused(&page).as_deref(), Some(line));
    // They are counted for every 10 minutes.
    server.clock.advance(Duration::from_secs(10 * 60));
    assert_eq!(refused(&browser.open("/projects/1/issues").await), None);
}

#[tokio::test]
async fn what_was_refused_is_not_forgotten_when_the_server_stops_or_cannot_save_it() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let (_, sdk) = create_limited(&mut browser, "Checkout", "1").await;
    assert_eq!(sdk.send(event(1)).await.status, 200);
    is_over_the_limit(&sdk.send(event(2)).await, 60);

    let server = server.stop().await.start().await;
    let mut browser = browser.on(&server);
    let settings = browser.open("/projects/1/settings").await;
    let one = "1 Event over the Rate limit.";
    assert_eq!(refused(&settings).as_deref(), Some(one));

    let sdk = Sdk::new(&settings);
    assert_eq!(sdk.send(event(1)).await.status, 200);
    is_over_the_limit(&sdk.send(event(2)).await, 60);
    let database = Connection::open(server.data_dir().join("warder.sqlite3")).unwrap();
    let rename = |from, to| {
        let sql = format!("ALTER TABLE {from} RENAME TO {to}");
        database.execute_batch(&sql).unwrap();
    };
    rename("losses", "away");
    let_it_save(&server).await;
    // It sleeps again, so it has tried.
    let due = soon(server.clock.next_deadline()).await;
    assert_eq!(due.to_string(), "2030-01-01T00:00:20Z");
    is_over_the_limit(&sdk.send(event(3)).await, 50);
    rename("away", "losses");
    let_it_save(&server).await;
    let three = "3 Events over the Rate limit.";
    open_until_it_shows(&mut browser, "/projects/1/issues", three).await;
    assert_eq!(server.clock.deadlines(), []);
}

#[tokio::test]
async fn members_learn_of_events_and_logs_that_were_too_large_or_could_not_be_saved() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    let large = "a".repeat(2 * 1024 * 1024 + 1);
    let logs = |header: &str| format!("{{}}\n{{\"type\":\"log\"{header}}}\n{large}");
    for envelope in [
        format!("{{}}\n{{\"type\":\"event\"}}\n{large}"),
        logs(",\"item_count\":1000"),
        // Without a number that makes sense, there was at least one.
        logs(""),
        logs(",\"item_count\":\"many\""),
        logs(",\"item_count\":0"),
    ] {
        assert_eq!(sdk.send(envelope).await.status, 413);
    }
    let store = format!("{}?sentry_key={}", sdk.store_address(), sdk.dsn.username());
    let alone = reqwest::Client::new().post(store).body(large.clone());
    assert_eq!(answer(alone).await.status, 413);
    let backlog = Connection::open(server.data_dir().join("backlog.sqlite3")).unwrap();
    backlog.execute("DROP TABLE envelopes", []).unwrap();
    assert_eq!(sdk.send(event(1)).await.status, 500);

    let_it_save(&server).await;
    let page = open_until_it_shows(&mut browser, "/projects/1/issues", REFUSED).await;
    let line = "1,003 Logs too large, 2 Events too large, 1 Event that could not be saved.";
    assert_eq!(refused(&page).as_deref(), Some(line));
}

/// What the settings say the SDKs dropped, each with why.
fn dropped(settings: &Page) -> Vec<(String, String)> {
    let (_, section) = settings.html.split_once("id=\"dropped\"").unwrap();
    let section = section.split_once("</section>").unwrap().0;
    let rows = section.split("<dt>").skip(1).map(|row| {
        let (amount, rest) = row.split_once("</dt><dd>").unwrap();
        let why = rest.split_once("</dd>").unwrap().0;
        (amount.to_owned(), why.to_owned())
    });
    rows.collect()
}

/// An envelope with a report of what an SDK dropped: how much, of what, and why.
fn report(dropped: &[(i64, &str, &str)]) -> String {
    let dropped = dropped.iter().map(|(quantity, category, reason)| {
        json!({ "quantity": quantity, "category": category, "reason": reason })
    });
    let report = json!({
        "timestamp": "2030-01-01T00:00:00Z",
        "discarded_events": dropped.collect::<Vec<_>>(),
    });
    format!("{{}}\n{{\"type\":\"client_report\"}}\n{report}\n")
}

#[tokio::test]
async fn every_member_sees_what_the_sdks_dropped() {
    let server = TestServer::start_at("http://example.com").await;
    let (mut browser, _) = set_up(&server).await;
    let settings = create_project(&mut browser, "Checkout").await;
    create_project(&mut browser, "Storefront").await;
    assert_eq!(dropped(&settings), []);
    settings.shows("No SDK has reported any");
    let dsn = format!(
        "http://{}@{}/1",
        Sdk::new(&settings).dsn.username(),
        server.address()
    );
    let sdk = Sdk::with_dsn(&dsn);

    let first = report(&[
        (3, "session", "ratelimit_backoff"),
        (1, "error", "before_send"),
        (1_500, "error", "sample_rate"),
        (40, "log_item", "ratelimit_backoff"),
        (9_000, "log_byte", "ratelimit_backoff"),
        (2, "monitor", "network_error"),
        (7, "new_category", "new_reason"),
        (8, "newer_category", "newer_reason"),
    ]);
    let answer = sdk.send(first).await;
    assert_eq!(
        (answer.status, answer.header("x-sentry-rate-limits")),
        (200, None)
    );
    let_it_save(&server).await;
    open_until_it_shows(&mut browser, "/projects/1/settings", "1,500 Events").await;
    server.clock.advance(Duration::from_secs(24 * 60 * 60));
    assert_eq!(
        sdk.send(report(&[(1, "error", "sample_rate")]))
            .await
            .status,
        200
    );
    // Saved by a clean stop, as refusals are.
    let mut server = server;
    for role in ["viewer", "contributor", "admin", "owner"] {
        server = server.stop().await.with_role(role).await.start().await;
        let mut browser = browser.on(&server);
        let settings = browser.open("/projects/1/settings").await;
        let shown = [
            ("1,501 Events", "Left out by the SDK’s sample rate"),
            ("1 Event", "Dropped by the application’s own filter"),
            ("40 Logs", "Warder had told the SDK to wait or stop"),
            (
                "9,000 bytes of Logs",
                "Warder had told the SDK to wait or stop",
            ),
            ("2 Check-ins", "Warder could not be reached"),
            ("3 sessions", "Warder had told the SDK to wait or stop"),
            ("15 of other data", "Another reason"),
        ];
        let shown = shown.map(|(amount, why)| (amount.to_owned(), why.to_owned()));
        assert_eq!(dropped(&settings), shown, "{role}");
        // Warder refused nothing.
        assert_eq!(refused(&settings), None);
        assert_eq!(dropped(&browser.open("/projects/2/settings").await), []);
    }
    let mut browser = browser.on(&server);
    for (days, left) in [(6, 1), (1, 0)] {
        server
            .clock
            .advance(Duration::from_secs(days * 24 * 60 * 60));
        // The session has ended by then.
        let sign_in = browser.open("/projects/1/settings").await;
        let settings = if sign_in.offers("Sign in") {
            let fields = [("email", "amira@example.com"), ("password", PASSWORD)];
            browser.submit(&sign_in, "Sign in", &fields).await
        } else {
            sign_in
        };
        assert_eq!(dropped(&settings).len(), left);
    }
}

#[tokio::test]
async fn a_report_beside_an_event_over_the_rate_limit_is_taken() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let (_, sdk) = create_limited(&mut browser, "Checkout", "1").await;
    assert_eq!(sdk.send(event(1)).await.status, 200);
    let report = report(&[(5, "error", "ratelimit_backoff")]);
    let (_, report) = report.split_once('\n').unwrap();
    let event = event(2);
    let (header, item) = event.split_once('\n').unwrap();
    for envelope in [
        format!("{header}\n{item}{report}"),
        format!("{header}\n{report}{item}"),
    ] {
        is_over_the_limit(&sdk.send(envelope).await, 60);
    }
    let_it_save(&server).await;
    let settings = open_until_it_shows(&mut browser, "/projects/1/settings", REFUSED).await;
    assert_eq!(refused(&settings).unwrap(), "2 Events over the Rate limit.");
    assert_eq!(dropped(&settings)[0].0, "10 Events");
}

#[tokio::test]
async fn a_report_that_makes_no_sense_costs_nothing_else() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    let start = "{}\n{\"type\":\"client_report\"}\n";
    for nonsense in [
        "x".to_owned(),
        "[]".to_owned(),
        r#"{"discarded_events":{"reason":"sample_rate"}}"#.to_owned(),
        r#"{"discarded_events":[1,{"reason":1,"category":"error","quantity":1}]}"#.to_owned(),
        r#"{"discarded_events":[{"reason":"sample_rate","category":"error","quantity":"1"}]}"#
            .to_owned(),
        " ".repeat(3 * 1024 * 1024),
    ] {
        assert_eq!(sdk.send(format!("{start}{nonsense}")).await.status, 200);
    }
    for quantity in [-5, 0] {
        let report = report(&[(quantity, "error", "sample_rate")]);
        assert_eq!(sdk.send(report).await.status, 200);
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(server.clock.deadlines(), []);

    // However much an SDK claims, what others count can still be saved and shown.
    for shown in ["<dt>3 Events", "<dt>6 Events", "<dt>9 Events"] {
        for _ in 0..3 {
            let claims = [
                (i64::MAX, "error", "sample_rate"),
                (1, "error", "before_send"),
            ];
            assert_eq!(sdk.send(report(&claims)).await.status, 200);
        }
        let_it_save(&server).await;
        open_until_it_shows(&mut browser, "/projects/1/settings", shown).await;
        server.clock.advance(Duration::from_secs(24 * 60 * 60));
    }
    let settings = browser.open("/projects/1/settings").await;
    assert_eq!(dropped(&settings).len(), 2);
}
