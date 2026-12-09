//! Logs, and how people read them.

use std::{collections::BTreeSet, fs, time::Duration};

use rusqlite::Connection;
use serde_json::{Value, json};

use crate::support::{
    browser::Browser,
    captures::{ENVIRONMENT, RELEASE, Step, apps, items_of},
    generated::{Random, shop_log},
    people::set_up,
    sdk::{
        START, Sdk, create_project, envelope, event_id, log, logs_envelope, open_until_it_shows,
        until_processed,
    },
    server::TestServer,
    soon,
};

#[tokio::test]
async fn the_logs_of_real_sdks_are_listed_and_can_be_opened() {
    let mut versions = BTreeSet::new();
    for app in apps().into_iter().filter(|app| app.sdk.logs) {
        let captures = app.captures();
        let sent = items_of(&captures, Step::Logs).await;
        let batch = sent[0].json();
        versions.insert(batch.get("version").and_then(Value::as_i64));
        let last = batch["items"][5]["timestamp"].as_f64().unwrap();
        let server = TestServer::start_when(last + 60.0).await;
        let (mut browser, _) = set_up(&server).await;
        let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
        for request in captures.iter().filter(|it| it.step == Step::Logs) {
            assert_eq!(request.send(&sdk).await.status, 200, "{}", app.name);
        }
        for address in ["/projects/1/logs", "/logs"] {
            let list = open_until_it_shows(&mut browser, address, "The shop is closed").await;
            let logs = list.logs();
            let shown = logs.iter().map(|it| (&it.severity[..], &it.message[..]));
            let shown: Vec<_> = shown.collect();
            let expected = [
                ("fatal", "The shop is closed"),
                ("error", "The price is missing"),
                ("warn", "The price is old"),
                ("info", "Order 17 took 0.25 s"),
                ("debug", "The cache is cold"),
                ("trace", "Looking for the price"),
            ];
            assert_eq!(shown, expected, "{}", app.name);

            let log = browser.open(&logs[2].link).await;
            log.shows("<dt>Severity</dt><dd>warn</dd>");
            log.shows(&format!("<dt>Release</dt><dd>{RELEASE}</dd>"));
            log.shows(&format!("<dt>Environment</dt><dd>{ENVIRONMENT}</dd>"));
            log.shows("<dt>Trace id</dt>");
            log.shows("<code>The price is old</code>");
            log.shows("<dt>shop.name</dt><dd>Zoë’s ☕</dd>");
            log.shows("<dt>shop.open</dt><dd>true</dd>");
            log.shows("<dt>shop.orders</dt><dd>3</dd>");
            log.shows("<dt>shop.rate</dt><dd>0.5</dd>");
            log.shows(&format!(
                "<dt>sentry.sdk.name</dt><dd>{}</dd>",
                app.sdk.name
            ));
        }
    }
    // Not every SDK says which version its batch has.
    assert_eq!(versions, BTreeSet::from([None, Some(2)]));
}

/// PHP sends what a whole request logged at once.
#[tokio::test]
async fn the_largest_batch_of_a_real_sdk_is_listed_in_full() {
    let mut sizes = Vec::new();
    for app in apps() {
        let Some(size) = app.sdk.largest_batch else {
            continue;
        };
        sizes.push(size);
        let captures = app.captures();
        let sent = items_of(&captures, Step::ManyLogs).await;
        let batch = sent[0].json();
        let last = &batch["items"][size - 1];
        let server = TestServer::start_when(last["timestamp"].as_f64().unwrap() + 60.0).await;
        let (mut browser, _) = set_up(&server).await;
        let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
        for request in captures.iter().filter(|it| it.step == Step::ManyLogs) {
            assert_eq!(request.send(&sdk).await.status, 200, "{}", app.name);
        }

        let last = last["body"].as_str().unwrap();
        let mut page = open_until_it_shows(&mut browser, "/projects/1/logs", last).await;
        let mut listed = Vec::new();
        loop {
            listed.extend(page.logs().into_iter().map(|log| log.message));
            let Some(older) = page.link("Older Logs") else {
                break;
            };
            page = browser.open(&older).await;
        }
        let expected = (1..=size)
            .rev()
            .map(|order| format!("Packed order {order}"));
        assert_eq!(listed, expected.collect::<Vec<_>>(), "{}", app.name);
    }
    assert_eq!(sizes, [1000]);
}

/// What the list at `address` shows, as "00:12:03.000 Paid", once it shows `last`.
async fn listed(browser: &mut Browser, address: &str, last: &str) -> Vec<String> {
    let list = open_until_it_shows(browser, address, last).await;
    let logs = list.logs().into_iter();
    logs.map(|log| format!("{} {}", log.time, log.message))
        .collect()
}

#[tokio::test]
async fn logs_show_where_they_belong_in_time_however_late_they_come() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let shop = Sdk::new(&create_project(&mut browser, "Shop").await);
    let stock = Sdk::new(&create_project(&mut browser, "Stock").await);
    server.clock.advance(Duration::from_secs(10 * 60));
    shop.log(&[log(590.0, "Third"), log(580.0, "Second")]).await;
    stock.log(&[log(585.5, "Counted")]).await;
    // Before midnight, which is in another file.
    shop.log(&[log(595.0, "Fourth"), log(-60.25, "First")])
        .await;
    stock.log(&[log(-70.0, "Opened")]).await;
    // Too long ago for this page.
    shop.log(&[log(-3001.0, "Earlier"), log(600.0, "Last")])
        .await;
    stock.log(&[log(600.0, "Closed")]).await;

    let logs = listed(&mut browser, "/projects/1/logs", "Last").await;
    let expected = [
        "00:10:00.000 Last",
        "00:09:55.000 Fourth",
        "00:09:50.000 Third",
        "00:09:40.000 Second",
        "23:58:59.750 First",
    ];
    assert_eq!(logs, expected);
    open_until_it_shows(&mut browser, "/projects/2/logs", "Closed").await;
    let all = browser.open("/logs").await.logs();
    let all: Vec<_> = all
        .iter()
        .map(|log| format!("{}: {}", log.project, log.message))
        .collect();
    let expected = [
        "Stock: Closed",
        "Shop: Last",
        "Shop: Fourth",
        "Shop: Third",
        "Stock: Counted",
        "Shop: Second",
        "Shop: First",
        "Stock: Opened",
    ];
    assert_eq!(all, expected);

    let mut files = Vec::new();
    for entry in fs::read_dir(server.data_dir().join("logs")).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        files.extend(name.ends_with(".sqlite3").then_some(name));
    }
    files.sort();
    let expected = [
        "p1-d2029-12-31.sqlite3",
        "p1-d2030-01-01.sqlite3",
        "p2-d2029-12-31.sqlite3",
        "p2-d2030-01-01.sqlite3",
    ];
    assert_eq!(files, expected);
}

/// A clock that is wrong must not hide a Log, or start a file for a day that nobody looks at.
#[tokio::test]
async fn a_log_with_a_time_that_cannot_be_has_the_one_when_it_was_received() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    server.clock.advance(Duration::from_secs(60));
    let mut logs = Vec::new();
    for time in [
        json!(START + 61.0),
        json!(START - 30.0 * 86400.0),
        json!(0),
        json!(-1e300),
        json!("yesterday"),
        Value::Null,
    ] {
        let mut log = log(0.0, "Paid");
        log["timestamp"] = time;
        logs.push(log);
    }
    logs.push(json!({ "body": "Paid" }));
    logs.push(json!({ "timestamp": "2030-01-01T00:00:59.5Z", "body": "Right" }));
    sdk.log(&logs).await;
    let logs = listed(&mut browser, "/projects/1/logs", "Right").await;
    let mut expected = ["00:01:00.000 Paid"; 8];
    expected[7] = "00:00:59.500 Right";
    assert_eq!(logs, expected);
}

#[tokio::test]
async fn what_an_sdk_sends_twice_is_stored_once() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    server.clock.advance(Duration::from_secs(60));
    // On both sides of midnight.
    let batch = [log(-1.0, "First"), log(1.0, "Second"), log(1.0, "Second")];
    let event = envelope(&event_id(1), &json!({ "message": "It broke" }));
    let with_event = |logs: &[Value]| {
        let logs = logs_envelope(logs);
        format!("{event}{}", logs.split_once('\n').unwrap().1)
    };
    sdk.log(&batch).await;
    open_until_it_shows(&mut browser, "/projects/1/logs", "Second").await;
    sdk.log(&batch).await;
    server.clock.advance(Duration::from_secs(60));
    sdk.log(&batch).await;
    // The Event is known the second time, but the Logs are new.
    for logs in [
        &[log(2.0, "Third")][..],
        &[log(3.0, "Fourth")],
        &[log(3.0, "Fourth")],
    ] {
        assert_eq!(sdk.send(with_event(logs)).await.status, 200);
    }
    // Without a time, they can be different ones that say the same.
    let mut tick = log(0.0, "Tick");
    tick["timestamp"] = Value::Null;
    sdk.log(&[tick.clone()]).await;
    server.clock.advance(Duration::from_secs(1));
    sdk.log(&[tick]).await;
    sdk.log(&[log(121.0, "Last")]).await;
    let logs = listed(&mut browser, "/projects/1/logs", "Last").await;
    let expected = [
        "00:02:01.000 Last",
        "00:02:01.000 Tick",
        "00:02:00.000 Tick",
        "00:00:03.000 Fourth",
        "00:00:02.000 Third",
        "00:00:01.000 Second",
        "00:00:01.000 Second",
        "23:59:59.000 First",
    ];
    assert_eq!(logs, expected);
    // Logs are listed a moment before the Events that came with them are stored.
    until_processed(&mut browser, &sdk, 2).await;
    let issues = browser.open("/projects/1/issues").await.issues();
    let broken = issues.iter().find(|issue| issue.title == "It broke");
    assert_eq!(broken.unwrap().events, "1 Event");
}

#[tokio::test]
async fn older_logs_follow_on_the_next_pages_without_gaps_or_repeats() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let shop = Sdk::new(&create_project(&mut browser, "Shop").await);
    let stock = Sdk::new(&create_project(&mut browser, "Stock").await);
    server.clock.advance(Duration::from_secs(60));
    // Many at the same time, in both Projects and around midnight.
    for (sdk, name) in [(&shop, "Shop"), (&stock, "Stock")] {
        let logs: Vec<_> = (0..180)
            .map(|number| log(f64::from(number / 60) - 1.0, &format!("{name} {number}")))
            .collect();
        for logs in logs.chunks(100) {
            sdk.log(logs).await;
        }
        let last = format!("{name} 179<");
        open_until_it_shows(&mut browser, "/logs", &last).await;
    }
    // With one more, a page ends between two Logs of the same time in different Projects.
    shop.log(&[log(59.0, "One more")]).await;
    open_until_it_shows(&mut browser, "/logs", "One more").await;
    for (address, names, sizes) in [
        ("/projects/1/logs", &["Shop"][..], &[100, 81][..]),
        ("/logs", &["Stock", "Shop"], &[100, 100, 100, 61]),
    ] {
        let mut expected = vec!["One more".to_owned()];
        for second in (0..3).rev() {
            for number in (second * 60..(second + 1) * 60).rev() {
                expected.extend(names.iter().map(|name| format!("{name} {number}")));
            }
        }
        let mut page = browser.open(address).await;
        assert!(!page.html.contains("Newest Logs"));
        let mut seen = Vec::new();
        let mut pages = Vec::new();
        loop {
            let logs = page.logs();
            pages.push(logs.len());
            seen.extend(logs.into_iter().map(|log| log.message));
            let Some(older) = page.link("Older Logs") else {
                break;
            };
            page = browser.open(&older).await;
            page.shows("Newest Logs");
        }
        assert_eq!(pages, sizes);
        assert_eq!(seen, expected);
    }
    let wrong = browser.open("/logs?before=nonsense").await;
    assert_eq!(wrong.status, 404);
}

/// ADR 0020 says how little it is. A file can be compressed well once there is another one of the Project.
#[tokio::test]
async fn a_day_of_logs_takes_about_a_third_of_the_bytes_that_the_sdk_sent() {
    const LOGS: u32 = 10_000;
    const DAY: f64 = 86400.0;
    let server = TestServer::start_when(START - 60.0).await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    let backlog = Connection::open(server.data_dir().join("backlog.sqlite3")).unwrap();
    let mut random = Random::new(1);
    let mut sent = Vec::new();
    for day in [0.0, DAY] {
        server.clock.advance(Duration::from_secs(86400));
        let mut bytes = 0;
        for batch in 0..LOGS / 100 {
            let logs: Vec<_> = (0..100)
                .map(|number| {
                    let progress = f64::from(batch * 100 + number) / f64::from(LOGS);
                    // The applications send what they have every few seconds. The day still has a minute.
                    let seconds = progress * (DAY - 70.0) + random.seconds(5.0);
                    shop_log(&mut random, START + day + seconds, progress)
                })
                .collect();
            bytes += logs.iter().map(|it| it.to_string().len()).sum::<usize>();
            sdk.log(&logs).await;
            // Batches that wait are stored together. How many do decides when the index of words is merged, and so
            // how much free space the file has at the end. One at a time, that is always the same.
            let is_processed = async {
                let mut waiting = backlog.prepare_cached("SELECT 1 FROM envelopes").unwrap();
                while waiting.exists([]).unwrap() {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            };
            soon(is_processed).await;
        }
        sent.push(bytes as f64);
    }
    sdk.log(&[log(2.0 * DAY - 61.0, "The last one")]).await;
    open_until_it_shows(&mut browser, "/projects/1/logs", "The last one").await;
    // Then all of it is in the files themselves.
    let stopped = server.stop().await;
    let [first, second] = ["2030-01-01", "2030-01-02"].map(|day| {
        let file = format!("logs/p1-d{day}.sqlite3");
        let size = stopped.data_dir().join(file).metadata().unwrap().len();
        size as f64 / sent.remove(0)
    });
    // With the dictionary that Warder ships, and with one made from the first day.
    assert!(first < 0.4 && second < 0.3, "{first} and {second}");
}

/// The files of Logs do not commit together with the Backlog.
#[tokio::test]
async fn logs_are_stored_once_although_processing_failed_after_they_were() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    let backlog = Connection::open(server.data_dir().join("backlog.sqlite3")).unwrap();
    let refuse = "CREATE TRIGGER held BEFORE DELETE ON envelopes
        BEGIN SELECT raise(ABORT, 'refused by the test'); END";
    backlog.execute_batch(refuse).unwrap();
    sdk.log(&[log(0.0, "First"), log(-1.0, "Yesterday")]).await;
    open_until_it_shows(&mut browser, "/projects/1/logs", "First").await;
    for _ in 0..3 {
        soon(server.clock.next_deadline()).await;
        server.clock.advance(Duration::from_secs(10));
    }
    let server = server.stop().await.start().await;
    let mut browser = browser.on(&server);
    soon(server.clock.next_deadline()).await;
    backlog.execute_batch("DROP TRIGGER held").unwrap();
    server.clock.advance(Duration::from_secs(10));
    let sdk = Sdk::new(&browser.open("/projects/1/settings").await);
    sdk.log(&[log(1.0, "Second")]).await;
    let logs = listed(&mut browser, "/projects/1/logs", "Second").await;
    let expected = [
        "00:00:01.000 Second",
        "00:00:00.000 First",
        "23:59:59.000 Yesterday",
    ];
    assert_eq!(logs, expected);
}

#[tokio::test]
async fn a_batch_that_cannot_be_read_is_refused_and_costs_nothing_else() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    for (number, wrong) in [
        "",
        "[]",
        "{\"items\":{}}",
        "{\"items\":[1]}",
        "{\"items\":[{}",
    ]
    .into_iter()
    .enumerate()
    {
        let event = envelope(&event_id(number), &json!({ "message": "It broke" }));
        let (header, event) = event.split_once('\n').unwrap();
        let logs = logs_envelope(&[log(0.0, &format!("Paid {number}"))]);
        let logs = logs.split_once('\n').unwrap().1;
        let wrong = format!("{{\"type\":\"log\",\"item_count\":2}}\n{wrong}\n");
        let answer = sdk.send(format!("{header}\n{wrong}{event}{logs}")).await;
        assert_eq!(answer.status, 400, "{wrong}");
        assert!(answer.body.contains(&event_id(number)), "{answer:?}");
    }
    open_until_it_shows(&mut browser, "/projects/1/issues", "5 Events").await;
    assert_eq!(browser.open("/projects/1/logs").await.logs().len(), 5);
    soon(server.clock.next_deadline()).await;
    server.clock.advance(Duration::from_secs(10));
    let line = "10 Logs that could not be read.";
    open_until_it_shows(&mut browser, "/projects/1/logs", line).await;
}

#[tokio::test]
async fn a_log_is_shown_as_it_was_sent_whatever_is_in_it() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    create_project(&mut browser, "Stock").await;
    let trace = "0af7651916cd43dd8448eb211c80319c";
    let message = format!("<b>Paid</b> &\n{}", "é".repeat(3000));
    let sent = json!({
        "timestamp": START,
        "level": "warning",
        "body": message,
        "trace_id": trace,
        "span_id": "b7ad6b7169203331",
        "attributes": {
            "big": { "value": "9223372036854775807", "type": "integer" },
            "whole": { "value": 3, "type": "double" },
            "list": { "value": [1, "two"], "type": "array" },
            "plain": "text",
            "nothing": null,
            "sentry.severity_text": { "value": "notice", "type": "string" },
            "sentry.environment": { "value": " ", "type": "string" },
            "sentry.message.template": { "value": "Paid {0}", "type": "string" },
        },
    });
    // As PHP writes no Attributes, and with text that JavaScript cut within a character.
    let bare = "{\"timestamp\":1893456000,\"body\":\"Cut \\ud83d\",\"attributes\":[]}";
    let batch = format!("{{\"version\":2,\"items\":[{sent},{bare}]}}");
    let answer = sdk
        .send(format!("{{}}\n{{\"type\":\"log\"}}\n{batch}"))
        .await;
    assert_eq!(answer.status, 200);

    let list = open_until_it_shows(&mut browser, "/projects/1/logs", "Cut \u{fffd}").await;
    let [cut, paid] = &list.logs()[..] else {
        panic!("{}", list.html)
    };
    assert_eq!(cut.severity, "unknown");
    // Only its start is listed.
    assert!(message.starts_with(&paid.message) && paid.message.len() < 1100);
    let page = browser.open(&paid.link).await;
    for (name, value) in [
        ("Severity", "warn"),
        ("Trace id", trace),
        ("Span id", "b7ad6b7169203331"),
        ("Template", "Paid {0}"),
        ("big", "9223372036854775807"),
        ("whole", "3.0"),
        ("plain", "text"),
        ("nothing", "null"),
        ("sentry.severity_text", "notice"),
        ("sentry.environment", " "),
    ] {
        page.shows(&format!("<dt>{name}</dt><dd>{value}</dd>"));
    }
    // What can be copied: the message, a link that works elsewhere too, and all of it.
    let [copied, link, json] = &page.code()[..] else {
        panic!("{}", page.html)
    };
    assert_eq!(*copied, message);
    assert_eq!(*link, format!("{}{}", server.origin(), paid.link));
    let expected = json!({
        "timestamp": "2030-01-01T00:00:00Z",
        "severity": "warn",
        "message": message,
        "template": "Paid {0}",
        "trace_id": trace,
        "span_id": "b7ad6b7169203331",
        "attributes": {
            "big": i64::MAX,
            "whole": 3.0,
            "list": [1, "two"],
            "plain": "text",
            "nothing": null,
            "sentry.severity_text": "notice",
            "sentry.environment": " ",
        },
    });
    assert_eq!(serde_json::from_str::<Value>(json).unwrap(), expected);
    browser
        .open(&cut.link)
        .await
        .shows("<code>Cut \u{fffd}</code>");

    // It is found only where it is.
    let elsewhere = paid.link.replace("/projects/1/", "/projects/2/");
    let other_day = paid.link.replace("2030-01-01", "2030-01-02");
    let other_id = format!("{}99", paid.link);
    let no_day = paid.link.replace("2030-01-01", "today");
    for wrong in [elsewhere, other_day, other_id, no_day] {
        assert_eq!(browser.open(&wrong).await.status, 404, "{wrong}");
    }
    let signed_out = Browser::new(&server).open(&paid.link).await;
    assert!(signed_out.address.starts_with("/sign-in"));
}
