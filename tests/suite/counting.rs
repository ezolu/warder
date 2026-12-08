//! The counts beside a list of Logs.

use std::time::{Duration, Instant};

use rusqlite::Connection;
use serde_json::{Map, Value, json};

use crate::support::{
    PATIENCE,
    browser::Browser,
    people::set_up,
    sdk::{Sdk, create_project, event_id, log, logs_envelope, open_until_it_shows},
    server::TestServer,
    soon,
};

/// A Log with a severity and Attributes, each with its type in JSON.
fn log_with(seconds: f64, level: &str, attributes: &Value) -> Value {
    let mut log = log(seconds, "Paid");
    log["level"] = level.into();
    let attributes = attributes.as_object().unwrap().iter();
    let attributes: Map<_, _> = attributes
        .map(|(key, value)| (key.clone(), json!({ "value": value })))
        .collect();
    log["attributes"] = attributes.into();
    log
}

fn made_from(seconds: f64, template: &str) -> Value {
    log_with(
        seconds,
        "info",
        &json!({ "sentry.message.template": template }),
    )
}

/// Returns once all that was sent before is processed, as that of one Project keeps its order.
async fn until_processed(browser: &mut Browser, sdk: &Sdk, number: usize) {
    let message = format!("Marker {number}.");
    let event = json!({ "message": message, "fingerprint": [message] });
    sdk.capture(&event_id(number), &event).await;
    let project = sdk.dsn.path().rsplit('/').next().unwrap();
    open_until_it_shows(browser, &format!("/projects/{project}/issues"), &message).await;
}

/// Where Logs are read although the hourly counts have them, every query fails.
fn refuse_to_read(server: &TestServer, file: &str, condition: &str) {
    let file = Connection::open(server.data_dir().join("logs").join(file)).unwrap();
    let trap = format!(
        "ALTER TABLE logs RENAME TO kept;
        CREATE VIEW logs AS SELECT id, template, environment, release, trace_id, span_id, message,
            attributes, iif({condition}, abs(-9223372036854775808), severity) AS severity FROM kept"
    );
    file.execute_batch(&trap).unwrap();
}

const DAY: &str = "/projects/1/logs?range=24h";

#[tokio::test]
async fn the_counts_beside_the_list_narrow_the_search() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    server.clock.advance(Duration::from_secs(60));
    let paid = json!({
        "sentry.environment": "production", "sentry.release": "shop@1",
        "sentry.message.template": "Paid {order}",
        "shop": "Leeds", "order": 17, "places": ["a", "b", "a"], "server.address": "web-1",
    });
    let late = json!({
        "sentry.environment": "pro \"b\"", "sentry.release": "shop@1",
        "sentry.message.template": "Late <b>", "shop": "Lyon", "order": "17",
    });
    sdk.log(&[
        log_with(1.0, "info", &paid),
        log_with(2.0, "info", &paid),
        log_with(3.0, "error", &paid),
        log_with(4.0, "warn", &late),
        log_with(5.0, "fatal", &json!({})),
    ])
    .await;
    until_processed(&mut browser, &sdk, 1).await;
    // The first comes from the hourly counts, and the second from the Logs.
    for address in ["/projects/1/logs", "/logs?q=paid"] {
        let page = browser.open(address).await;
        assert_eq!(
            page.counts("Severity"),
            ["fatal 1", "error 1", "warn 1", "info 2"]
        );
        assert_eq!(page.counts("Environment"), ["production 3", "pro \"b\" 1"]);
        assert_eq!(page.counts("Release"), ["shop@1 4"]);
        assert_eq!(page.counts("Log pattern"), ["Paid {order} 3", "Late <b> 1"]);
        // A value with another type is another value. Of a list, each is counted once for a Log.
        assert_eq!(page.counts("order"), ["17 3", "\"17\" 1"]);
        assert_eq!(page.counts("shop"), ["Leeds 3", "Lyon 1"]);
        assert_eq!(page.counts("places"), ["a 3", "b 3"]);
        // Not set by the application.
        assert_eq!(page.counts("server.address"), [""; 0]);
        assert!(!page.html.contains("Counted back to"));
        assert!(!page.html.contains("10,000"));

        // Each leads to as many Logs as it says.
        let mut links = 0;
        for group in [
            "Severity",
            "Environment",
            "Release",
            "Log pattern",
            "order",
            "shop",
            "places",
        ] {
            for (count, link) in page.counts(group).iter().zip(page.count_links(group)) {
                let narrower = browser.open(&link).await;
                assert_eq!(narrower.status, 200);
                let logs = count.rsplit_once(' ').unwrap().1;
                assert_eq!(narrower.logs().len().to_string(), logs, "{count}: {link}");
                assert!(
                    narrower
                        .address
                        .starts_with(address.split('?').next().unwrap())
                );
                links += 1;
            }
        }
        assert_eq!(links, 15);
    }
    // It is added to what is there, and the range stays.
    let page = browser
        .open("/logs?q=severity%3Einfo+OR+paid&range=24h")
        .await;
    let narrower = browser.open(&page.count_links("Environment")[0]).await;
    assert_eq!(
        narrower.field("q").attributes["value"],
        "(severity>info OR paid) environment:\"production\""
    );
    narrower.shows("Logs in the last 24 hours");
    assert_eq!(narrower.counts("Severity"), ["error 1", "info 2"]);
}

#[tokio::test]
async fn whole_hours_are_counted_without_reading_their_logs() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let shop = Sdk::new(&create_project(&mut browser, "Shop").await);
    let stock = Sdk::new(&create_project(&mut browser, "Stock").await);
    // It is 1 January, 03:30.
    const HOUR: f64 = 3600.0;
    server.clock.advance(Duration::from_secs(3 * 3600 + 1800));
    let staging = json!({ "sentry.environment": "staging", "sentry.release": "1" });
    let times = [
        // Yesterday, before and after the start of the last 24 hours, which is 03:30.
        -20.5 * HOUR - 1.0,
        -20.5 * HOUR,
        -20.0 * HOUR - 0.000_001,
        // Whole hours from here.
        -20.0 * HOUR,
        -1.0,
        0.0,
        3.0 * HOUR - 1.0,
        // This hour.
        3.0 * HOUR,
        3.5 * HOUR - 1.0,
    ];
    for sdk in [&shop, &stock] {
        let logs = times.map(|time| log_with(time, "warn", &staging));
        sdk.log(&logs).await;
    }
    stock
        .log(&[
            log_with(-HOUR, "error", &json!({})),
            log_with(-HOUR, "error", &json!({})),
        ])
        .await;
    until_processed(&mut browser, &shop, 1).await;
    until_processed(&mut browser, &stock, 2).await;
    for (address, warnings) in [
        ("/projects/1/logs?range=24h", 8),
        ("/projects/1/logs?range=1h", 3),
        ("/projects/1/logs?range=15m", 1),
        ("/logs?range=24h", 16),
        ("/logs?range=24h&q=severity%3Cerror", 16),
        ("/logs?range=24h&q=severity:13+OR+severity:fatal", 16),
        ("/logs?range=24h&q=NOT+severity:error", 16),
        (
            "/projects/1/logs?from=2029-12-31T03:30&until=2029-12-31T23:59:59",
            3,
        ),
        (
            "/projects/1/logs?from=2029-12-31T04:00&until=2030-01-01T03:00",
            4,
        ),
        (
            "/projects/1/logs?from=2029-12-31T04:00&until=2030-01-01T03:00:01",
            5,
        ),
        (
            "/projects/1/logs?from=2030-01-01T03:10&until=2030-01-01T03:20",
            0,
        ),
    ] {
        let page = browser.open(address).await;
        let all = page.counts("Severity");
        let expected = match warnings {
            0 => vec![],
            count => vec![format!("warn {count}")],
        };
        let errors = address == "/logs?range=24h";
        assert_eq!(all[usize::from(errors)..], expected, "{address}");
        if errors {
            assert_eq!(all[0], "error 2");
        }
        let expected: Vec<_> = expected
            .iter()
            .map(|it| it.replace("warn", "staging"))
            .collect();
        assert_eq!(page.counts("Environment"), expected, "{address}");
    }

    // More than the 10,000 that the list and the Attributes are read from. What is before them is read
    // only at the start of the period.
    let many = vec![log(3.5 * HOUR - 0.5, "Paid"); 1000];
    for batch in 0..11 {
        let mut many = many.clone();
        many[0]["timestamp"] = json!(1_893_456_000.0 + 3.0 * HOUR + f64::from(batch));
        shop.log(&many).await;
    }
    until_processed(&mut browser, &shop, 3).await;
    let of_hours = "id >= 4 * 3600000000 * 65536";
    refuse_to_read(&server, "p1-d2029-12-31.sqlite3", of_hours);
    refuse_to_read(
        &server,
        "p1-d2030-01-01.sqlite3",
        "id < 3 * 3600000000 * 65536",
    );
    let page = browser.open(DAY).await;
    assert_eq!(page.counts("Severity"), ["warn 8", "info 11,000"]);
    assert_eq!(page.counts("Release"), ["1 8"]);
    // The trap works.
    assert_eq!(
        browser.open(&format!("{DAY}&q=severity:warn")).await.status,
        500
    );
}

#[tokio::test]
async fn late_and_repeated_logs_leave_the_counts_right() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    server.clock.advance(Duration::from_secs(10 * 3600));
    let template = json!({ "sentry.message.template": "Paid {0}", "sentry.release": "1" });
    let at = |hour: f64| log_with(hour * 3600.0 + 1.0, "info", &template);
    // On both sides of midnight, and twice in one batch.
    let batch = [at(-2.0), at(3.0), at(3.0)];
    let other = [at(8.0)];
    sdk.log(&batch).await;
    sdk.log(&other).await;
    sdk.log(&batch).await;
    until_processed(&mut browser, &sdk, 1).await;
    // Twice in one envelope.
    let late = [at(1.0)];
    let twice = logs_envelope(&late);
    let twice = format!("{twice}{}", twice.split_once('\n').unwrap().1);
    assert_eq!(sdk.send(twice).await.status, 200);
    sdk.log(&other).await;
    until_processed(&mut browser, &sdk, 2).await;
    let server = server.stop().await.start().await;
    let mut browser = browser.on(&server);
    let sdk = Sdk::new(&browser.open("/projects/1/settings").await);
    for batch in [&batch[..], &late, &other, &[at(-3.0)]] {
        sdk.log(batch).await;
    }
    until_processed(&mut browser, &sdk, 3).await;
    let page = browser.open(DAY).await;
    assert_eq!(page.logs().len(), 6);
    assert_eq!(page.counts("Severity"), ["info 6"]);
    assert_eq!(page.counts("Log pattern"), ["Paid {0} 6"]);
    assert_eq!(page.counts("Release"), ["1 6"]);
}

/// Neither the files of Logs nor the Backlog commit together with the main database.
#[tokio::test]
async fn every_stored_log_is_counted_once_wherever_processing_fails() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    server.clock.advance(Duration::from_secs(5 * 3600));
    let main = Connection::open(server.data_dir().join("warder.sqlite3")).unwrap();
    let backlog = Connection::open(server.data_dir().join("backlog.sqlite3")).unwrap();
    sdk.log(&[log(1.0, "Before")]).await;
    until_processed(&mut browser, &sdk, 1).await;

    // The Logs are stored, and then they cannot be counted.
    let refuse = "CREATE TRIGGER held BEFORE INSERT ON log_counts
        BEGIN SELECT raise(ABORT, 'refused by the test'); END";
    main.execute_batch(refuse).unwrap();
    let first = [log(3601.0, "First"), log(-1.0, "Yesterday")];
    sdk.log(&first).await;
    open_until_it_shows(&mut browser, DAY, "First").await;
    soon(server.clock.next_deadline()).await;
    // These wait behind it. One repeats it.
    sdk.log(&[log(3602.0, "Second")]).await;
    sdk.log(&first).await;
    sdk.log(&[log(3603.0, "Third")]).await;
    let page = browser.open(DAY).await;
    assert_eq!(page.counts("Severity"), ["info 1"]);
    let server = server.stop().await.start().await;
    let mut browser = browser.on(&server);
    soon(server.clock.next_deadline()).await;
    main.execute_batch("DROP TRIGGER held").unwrap();

    // Now they are counted, and then they do not leave the Backlog.
    let refuse = "CREATE TRIGGER held BEFORE DELETE ON envelopes
        BEGIN SELECT raise(ABORT, 'refused by the test'); END";
    backlog.execute_batch(refuse).unwrap();
    server.clock.advance(Duration::from_secs(1));
    let started = Instant::now();
    while browser.open(DAY).await.counts("Severity") == ["info 1"] {
        assert!(started.elapsed() < PATIENCE);
    }
    let server = server.stop().await.start().await;
    let mut browser = browser.on(&server);
    soon(server.clock.next_deadline()).await;
    backlog.execute_batch("DROP TRIGGER held").unwrap();
    server.clock.advance(Duration::from_secs(10));
    let sdk = Sdk::new(&browser.open("/projects/1/settings").await);
    until_processed(&mut browser, &sdk, 2).await;
    let page = browser.open(DAY).await;
    assert_eq!(page.logs().len(), 5);
    assert_eq!(page.counts("Severity"), ["info 5"]);
}

#[tokio::test]
async fn with_another_filter_the_newest_10000_matches_are_counted_and_the_page_says_so() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    server.clock.advance(Duration::from_secs(3000));
    let batch = |first: u32, count: u32| -> Vec<Value> {
        let log = |number: u32| {
            let shop = if number < 10 { "Old" } else { "New" };
            let attributes = json!({ "shop": shop, "number": number });
            log_with(f64::from(number) / 10.0, "info", &attributes)
        };
        (first..first + count).map(log).collect()
    };
    for first in (0..10_000).step_by(1000) {
        sdk.log(&batch(first, 1000)).await;
    }
    until_processed(&mut browser, &sdk, 1).await;
    let exact = browser.open("/projects/1/logs?q=paid").await;
    assert_eq!(exact.counts("Severity"), ["info 10,000"]);
    assert_eq!(exact.counts("shop"), ["New 9,990", "Old 10"]);
    assert!(!exact.html.contains("newest 10,000"));
    // Nobody picks one of thousands, so those are not counted.
    assert_eq!(exact.counts("number"), [""; 0]);
    exact.shows("Too many different values to count: number");

    sdk.log(&batch(10_000, 3)).await;
    until_processed(&mut browser, &sdk, 2).await;
    let part = browser.open("/projects/1/logs?q=paid").await;
    part.shows("These are the newest 10,000 Logs that match. There are more.");
    assert_eq!(part.counts("Severity"), ["info 10,000"]);
    assert_eq!(part.counts("shop"), ["New 9,993", "Old 7"]);
    // They are the same beside the next page.
    let older = browser.open(&part.link("Older Logs").unwrap()).await;
    assert_eq!(older.counts("shop"), ["New 9,993", "Old 7"]);
    // Without a filter, only the Attributes are.
    let all = browser.open("/projects/1/logs").await;
    assert_eq!(all.counts("Severity"), ["info 10,003"]);
    assert_eq!(all.counts("shop"), ["New 9,993", "Old 7"]);
    all.shows("Attributes are counted in the newest 10,000 Logs. There are more.");
}

#[tokio::test]
async fn of_a_day_1000_log_patterns_are_kept_and_the_rest_are_counted_together() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    server.clock.advance(Duration::from_secs(3 * 3600 + 1800));
    // 1,003 today, in two hours, and those from 1,001 on come twice.
    let batch = |numbers: std::ops::Range<u32>, time: f64| -> Vec<Value> {
        let made = |number| made_from(time, &format!("Pattern {number}."));
        numbers.map(made).collect()
    };
    sdk.log(&batch(1..601, 3600.0)).await;
    sdk.log(&batch(601..1004, 7200.0)).await;
    sdk.log(&batch(1001..1004, 7300.0)).await;
    sdk.log(&batch(1000..1001, 7300.0)).await;
    // Another day has its own 1,000.
    sdk.log(&batch(1003..1004, -3600.0)).await;
    until_processed(&mut browser, &sdk, 1).await;
    for (address, first) in [
        // In whole hours, and in a part of one.
        (DAY, &["Pattern 1000. 2", "Pattern 1. 1"][..]),
        (
            "/projects/1/logs?from=2030-01-01T01:00&until=2030-01-01T02:30",
            &["Pattern 1000. 2", "Pattern 1. 1"],
        ),
    ] {
        let page = browser.open(address).await;
        let patterns = page.counts("Log pattern");
        assert_eq!(patterns[..2], *first, "{address}");
        assert_eq!(patterns.last().unwrap(), "Other patterns 6", "{address}");
        // That is no value to search for.
        assert_eq!(page.count_links("Log pattern").len(), patterns.len() - 1);
        let more = if address == DAY { 991 } else { 990 };
        page.shows(&format!("{more} more"));
    }
    let yesterday = "/projects/1/logs?from=2029-12-31T20:00&until=2030-01-01T00:00";
    let page = browser.open(yesterday).await;
    assert_eq!(page.counts("Log pattern"), ["Pattern 1003. 1"]);
}

/// Time stands still in the test, so only a query that does not end shows that the limit ends it.
#[tokio::test]
async fn counting_ends_after_a_second_and_says_how_far_back_it_got() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    server.clock.advance(Duration::from_secs(5 * 3600 + 1800));
    sdk.log(&[
        log(5.0 * 3600.0, "Paid"),
        log(60.0, "Paid"),
        log(-60.0, "Paid"),
        log(-18.4 * 3600.0, "Paid"),
    ])
    .await;
    until_processed(&mut browser, &sdk, 1).await;
    let file = server.data_dir().join("logs/p1-d2029-12-31.sqlite3");
    let endless = "ALTER TABLE logs RENAME TO kept;
        CREATE VIEW logs AS
            WITH RECURSIVE endless (id) AS (
                SELECT 1 UNION ALL SELECT id + 1 FROM endless WHERE id < 300000000
            )
            SELECT endless.id, severity, template, environment, release, trace_id, span_id, message,
                attributes
            FROM endless JOIN kept ON kept.id = -endless.id";
    Connection::open(file)
        .unwrap()
        .execute_batch(endless)
        .unwrap();
    for (query, count, back_to) in [
        // The hours are known. Only the part of one before them has to be read.
        ("", "info 3", "31 Dec 2029, 06:00:00 UTC"),
        (
            "&q=paid+severity:info",
            "info 2",
            "1 Jan 2030, 00:00:00 UTC",
        ),
    ] {
        // The index of words would find them, but for this.
        let address = format!("{DAY}{}", query.replace("paid", "NOT+lost"));
        let opening = tokio::spawn({
            let mut browser = browser.clone();
            async move { browser.open(&address).await }
        });
        soon(server.clock.next_deadline()).await;
        // Whatever can be counted has been by then.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!opening.is_finished());
        server.clock.advance(Duration::from_secs(1));
        let page = soon(opening).await.unwrap();
        assert_eq!(page.counts("Severity"), [count], "{query}");
        page.shows(&format!(
            "Counted back to {back_to}. Older Logs are not counted."
        ));
        assert_eq!(page.logs().len(), 2);
    }
}
