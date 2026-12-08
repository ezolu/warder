//! Rate limits, and what Members learn about data that did not arrive.

use std::time::Duration;

use rusqlite::Connection;
use serde_json::json;

use crate::support::{
    browser::{Browser, Page},
    people::set_up,
    sdk::{Answer, Sdk, answer, create_project, envelope, event_id, open_until_it_shows},
    server::TestServer,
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
