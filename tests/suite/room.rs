//! How Projects share the room there is for what they send: 32 MB in memory while it is received, and
//! 256 MB in the Backlog until it is processed.

use std::{io::ErrorKind, time::Duration};

use async_compression::tokio::write::BrotliEncoder;
use rusqlite::Connection;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    task::JoinHandle,
};

use crate::support::{
    jobs::{Job, crontab},
    people::set_up,
    sdk::{
        Answer, Sdk, answer, check_in_envelope, create_project, envelope, event_id, log,
        logs_envelope, open_until, open_until_it_shows, open_until_listed, open_until_marked,
    },
    server::TestServer,
    soon,
};

const MB: usize = 1024 * 1024;

/// An envelope with an Event of nearly 1 MB, which is the most it may have.
fn large(number: usize) -> String {
    let event = json!({ "message": "It broke", "extra": "a".repeat(MB - 100) });
    envelope(&event_id(number), &event)
}

fn small(number: usize) -> String {
    envelope(&event_id(number), &json!({ "message": "It broke" }))
}

fn send(sdk: &Sdk, envelope: String) -> JoinHandle<Answer> {
    let sdk = sdk.clone();
    tokio::spawn(async move { sdk.send(envelope).await })
}

async fn brotli(text: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    let mut encoder = BrotliEncoder::new(&mut body);
    encoder.write_all(text).await.unwrap();
    encoder.shutdown().await.unwrap();
    body
}

const EVENTS: &[&str] = &["error"];
const LOGS: &[&str] = &["log_item;log_byte"];
/// What a request may have had if nobody could read it.
const ANYTHING: &[&str] = &["error", "log_item;log_byte"];

/// Checks that only `refused` was refused, for lack of room.
#[track_caller]
fn had_no_room(answer: &Answer, refused: &[&str]) {
    assert_eq!(answer.status, 429, "{answer:?}");
    let limits = answer.header("x-sentry-rate-limits").unwrap();
    let (seconds, _) = limits.split_once(':').unwrap();
    let expected = refused.iter();
    let expected: String = expected
        .map(|it| format!("{seconds}:{it}:project:no_room,"))
        .collect();
    let stop_list = limits.strip_prefix(&expected[..]);
    let stop_list = stop_list.unwrap_or_else(|| panic!("not {expected}: {answer:?}"));
    assert!(stop_list.starts_with("86400:transaction;"), "{answer:?}");
    assert!((5..=15).contains(&seconds.parse().unwrap()), "{answer:?}");
    assert_eq!(answer.header("retry-after"), Some(seconds));
    assert!(!answer.body.contains("\"id\""), "{answer:?}");
}

/// How many requests wait for room, which they do for a second.
fn waiting(server: &TestServer) -> usize {
    waiting_for(server, 1)
}

fn waiting_for(server: &TestServer, seconds: u64) -> usize {
    let until = server.clock.now() + Duration::from_secs(seconds);
    let deadlines = server.clock.deadlines();
    deadlines.iter().filter(|it| **it == until).count()
}

async fn until(is_so: impl Fn() -> bool) {
    let wait = async {
        while !is_so() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    soon(wait).await;
}

/// A body in brotli can ask for 4 MB to be decompressed in, however small it is, and gets them at once.
#[tokio::test]
async fn a_project_that_fills_its_share_of_the_memory_waits_a_second_and_is_refused() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let noisy = Sdk::new(&create_project(&mut browser, "Checkout").await);
    let quiet = Sdk::new(&create_project(&mut browser, "Storefront").await);
    let body = brotli(small(1).as_bytes()).await;
    let compressed = |sdk: &Sdk| {
        let request = sdk.post().header("content-encoding", "br");
        tokio::spawn(answer(request.body(body.clone())))
    };
    let mut stalled = Vec::new();
    // Each takes 3 MB more for an Event and Logs. While 14 MB are held, 18 MB are free. The last three
    // wait.
    for _ in 0..6 {
        stalled.push(noisy.stall("br", &body[..10]).await);
    }
    until(|| waiting(&server) == 3).await;
    let mut refused = vec![(EVENTS, send(&noisy, small(1)))];
    let store = format!(
        "{}?sentry_key={}",
        noisy.store_address(),
        noisy.dsn.username()
    );
    let alone = reqwest::Client::new().post(store).body("{}");
    refused.push((EVENTS, tokio::spawn(answer(alone))));
    refused.push((LOGS, send(&noisy, logs_envelope(&[log(0.0, "Paid")]))));
    until(|| waiting(&server) == 6).await;
    for number in 0..10 {
        assert_eq!(quiet.send(large(number)).await.status, 200);
        assert_eq!(soon(compressed(&quiet)).await.unwrap().status, 200);
    }
    server.clock.advance(Duration::from_millis(999));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(refused.iter().all(|(_, it)| !it.is_finished()));
    server.clock.advance(Duration::from_millis(1));
    for (what, refused) in refused {
        had_no_room(&soon(refused).await.unwrap(), what);
    }
    // The three that stalled may have had a Check-in, for which two of them get other room. The
    // third waits for as long as the server does before it saves what it refused.
    until(|| waiting_for(&server, 10) == 2).await;
    let refused = compressed(&noisy);
    until(|| waiting(&server) == 1).await;
    server.clock.advance(Duration::from_secs(1));
    until(|| waiting_for(&server, 10) == 1).await;
    // Others still get some, and whatever is not brotli needs none.
    let body_with_check_in = brotli(check_in_envelope(&check_in("backup")).as_bytes()).await;
    let request = quiet.post().header("content-encoding", "br");
    let taken = soon(answer(request.body(body_with_check_in))).await;
    assert_eq!(taken.status, 200);
    noisy.check_in(&check_in("backup")).await;
    server.clock.advance(Duration::from_secs(10));
    had_no_room(&soon(refused).await.unwrap(), ANYTHING);
    // What takes no room is taken.
    let others = "{}\n{\"type\":\"client_report\"}\n{}\n{\"type\":\"session\"}\n{}\n";
    assert_eq!(noisy.send(others).await.status, 200);

    // One that waits gets the room that others give back when they go.
    let waits = send(&noisy, large(2));
    until(|| waiting(&server) == 1).await;
    drop(stalled);
    assert_eq!(soon(waits).await.unwrap().status, 200);
    for number in 3..40 {
        assert_eq!(noisy.send(large(number)).await.status, 200);
        assert_eq!(soon(compressed(&noisy)).await.unwrap().status, 200);
    }
    server.clock.advance(Duration::from_secs(10));
    // One of those that stalled was refused as well.
    let line = "4 Events that Warder had no room for, 1 Log that Warder had no room for.";
    open_until_it_shows(&mut browser, "/projects/1/issues", line).await;
    let other = browser.open("/projects/2/issues").await;
    assert!(!other.html.contains("Refused in the last"));
}

/// Those that were let in must never wait for each other. Time stands still, so they would for ever.
#[tokio::test]
async fn requests_that_come_at_once_wait_for_room_and_are_all_taken() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    for encoding in ["", "br"] {
        let mut requests = Vec::new();
        for number in 0..40 {
            let mut body = large(number).into_bytes();
            if encoding == "br" {
                body = brotli(&body).await;
            }
            let request = sdk.post().header("content-encoding", encoding);
            requests.push(tokio::spawn(answer(request.body(body))));
        }
        for request in requests {
            assert_eq!(soon(request).await.unwrap().status, 200, "{encoding:?}");
        }
    }
    open_until_it_shows(&mut browser, "/projects/1/issues", "40 Events").await;
}

/// No SDK sends them together, but if one did, it would need room for the Logs while it has some for the
/// Event.
#[tokio::test]
async fn requests_with_an_event_and_logs_do_not_wait_for_each_other_either() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    for (round, encoding) in ["", "br"].into_iter().enumerate() {
        let mut requests = Vec::new();
        for number in 0..30 {
            let number = round * 30 + number;
            let mut more = log(0.0, &format!("Paid {number}"));
            more["attributes"]["more"] = json!({ "value": "a".repeat(2 * MB - 1000) });
            let logs = logs_envelope(&[more]);
            let (_, logs) = logs.split_once('\n').unwrap();
            let mut body = format!("{}{logs}", large(number)).into_bytes();
            if encoding == "br" {
                body = brotli(&body).await;
            }
            let request = sdk.post().header("content-encoding", encoding);
            requests.push(tokio::spawn(answer(request.body(body))));
        }
        for request in requests {
            assert_eq!(soon(request).await.unwrap().status, 200, "{encoding:?}");
        }
    }
    open_until_it_shows(&mut browser, "/projects/1/issues", "60 Events").await;
    let logs = browser.open("/projects/1/logs").await.logs();
    assert_eq!(logs.len(), 60);
}

fn check_in(slug: &str) -> Value {
    let schedule = json!({ "type": "crontab", "value": "@daily" });
    json!({ "monitor_slug": slug, "status": "ok", "monitor_config": { "schedule": schedule } })
}

/// Nobody can tell what is in a brotli body before there is memory to read it.
#[tokio::test]
async fn a_project_that_fills_its_share_of_the_memory_can_still_check_in() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    let mut stalled = Vec::new();
    for number in 0..30 {
        let sdk = sdk.clone();
        stalled.push(tokio::spawn(async move {
            let start = &large(number)[..MB - 200];
            sdk.stall("", start.as_bytes()).await
        }));
    }
    until(|| server.clock.deadlines().len() == 30 && waiting(&server) > 0).await;
    let without_room = waiting(&server);
    sdk.check_in(&check_in("plain")).await;

    // With an Event, which is refused, and alone.
    let (_, item) = small(1)
        .split_once('\n')
        .map(|(a, b)| (a.to_owned(), b.to_owned()))
        .unwrap();
    let mixed = format!("{}{item}", check_in_envelope(&check_in("mixed")));
    let alone = check_in_envelope(&check_in("alone"));
    let mut sent = Vec::new();
    for (encoding, body, status) in [("", &mixed, 429), ("br", &mixed, 429), ("br", &alone, 200)] {
        let mut body = body.clone().into_bytes();
        if encoding == "br" {
            body = brotli(&body).await;
        }
        let request = sdk.post().header("content-encoding", encoding);
        sent.push((status, tokio::spawn(answer(request.body(body)))));
    }
    until(|| waiting(&server) == without_room + 3).await;
    server.clock.advance(Duration::from_secs(1));
    for (status, sent) in sent {
        let answer = soon(sent).await.unwrap();
        assert_eq!(answer.status, status, "{answer:?}");
        if status == 429 {
            had_no_room(&answer, EVENTS);
        }
    }
    for slug in ["plain", "mixed", "alone"] {
        open_until_it_shows(&mut browser, "/projects/1/cron-monitors", slug).await;
    }
    // It was sent twice. The three came at once, so either of them can have been the first.
    let list = browser.open("/projects/1/cron-monitors").await;
    let mixed = list.link_of_row("mixed").unwrap();
    open_until(&mut browser, &mixed, "second run", |page| {
        page.listed_runs().len() > 1
    })
    .await;
}

/// It may have held the Check-in of the job, whether it was refused or the sender gave up.
#[tokio::test]
async fn no_run_is_missed_while_there_is_no_room_to_read_what_a_project_sends() {
    for is_refused in [true, false] {
        let mut job = Job::with(crontab("0 * * * *")).await;
        job.send("ok", json!({})).await;
        job.until_recorded().await;
        job.pass(3600);
        let body = brotli(small(1).as_bytes()).await;
        let mut stalled = Vec::new();
        for _ in 0..6 {
            stalled.push(job.sdk.stall("br", &body[..10]).await);
        }
        until(|| waiting(&job.server) == 3).await;
        job.pass(1);
        // Two of them get other room, and one does not.
        until(|| waiting_for(&job.server, 10) == 1).await;
        if is_refused {
            job.pass(10);
            let is_counted = || waiting_for(&job.server, 10) == 1;
            until(is_counted).await;
        }
        drop(stalled);
        job.pass(60);
        let first = "00:00 | Succeeded | 00:00 | Not reported";
        job.until("production", "02:00", &[first]).await;
    }
}

#[tokio::test]
async fn check_ins_that_come_at_once_wait_for_room_and_are_all_taken() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    // Each takes all that a request may have of it. Some are large.
    let mut requests = Vec::new();
    for number in 0..100 {
        let mut check_in = check_in(&format!("job-{:02}", number % 50));
        check_in["modules"] = "a".repeat(if number % 2 == 0 { 90_000 } else { 10 }).into();
        let body = brotli(check_in_envelope(&check_in).as_bytes()).await;
        let request = sdk.post().header("content-encoding", "br");
        requests.push(tokio::spawn(answer(request.body(body))));
    }
    for request in requests {
        assert_eq!(soon(request).await.unwrap().status, 200);
    }
    let list = "/projects/1/cron-monitors";
    for number in 0..50 {
        let name = format!("job-{number:02}");
        open_until_listed(&mut browser, list, &name).await;
    }
}

#[tokio::test]
async fn whoever_takes_more_than_30_seconds_to_send_a_request_loses_its_room() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    let mut stalled = Vec::new();
    for number in 0..30 {
        let sdk = sdk.clone();
        // The server does not read on while it has no room.
        stalled.push(tokio::spawn(async move {
            let start = &large(number)[..MB - 200];
            sdk.stall("", start.as_bytes()).await
        }));
    }
    // All of them have begun, and some found no room.
    until(|| server.clock.deadlines().len() == 30 && waiting(&server) > 0).await;
    server.clock.advance(Duration::from_millis(29_999));
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut connections = Vec::new();
    for connection in stalled {
        let connection = soon(connection).await.unwrap();
        let read = connection.try_read(&mut [0]);
        assert!(read.is_err_and(|error| error.kind() == ErrorKind::WouldBlock));
        connections.push(connection);
    }
    server.clock.advance(Duration::from_millis(1));
    for mut connection in connections {
        let mut answer = vec![0; 1000];
        let length = soon(connection.read(&mut answer)).await.unwrap();
        let answer = String::from_utf8_lossy(&answer[..length]);
        assert!(answer.starts_with("HTTP/1.1 408 "), "{answer}");
        assert!(answer.contains("x-sentry-rate-limits: 86400:"), "{answer}");
    }
    for number in 0..30 {
        assert_eq!(sdk.send(large(number)).await.status, 200);
    }
}

/// Returns once processing has failed and waits for `seconds`.
async fn until_processing_failed(server: &TestServer, seconds: u64) {
    let again = server.clock.now() + Duration::from_secs(seconds);
    until(|| server.clock.deadlines().contains(&again)).await;
}

#[tokio::test]
async fn a_project_that_fills_its_share_of_the_backlog_is_refused_until_it_is_processed() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let noisy = Sdk::new(&create_project(&mut browser, "Checkout").await);
    let quiet = Sdk::new(&create_project(&mut browser, "Storefront").await);
    server.break_disk();
    // While 128 MB are held, less than 128 MB are free.
    let mut taken = 0;
    let refused = loop {
        let mut sent = send(&noisy, large(taken));
        tokio::select! {
            answer = &mut sent => assert_eq!(answer.unwrap().status, 200),
            () = until(|| waiting(&server) == 1) => break sent,
        }
        taken += 1;
        assert!(taken <= 130, "there is no end to it");
    };
    assert!(taken >= 128, "{taken}");
    for number in 0..5 {
        assert_eq!(quiet.send(large(number)).await.status, 200);
    }
    // Check-ins are taken and processed meanwhile.
    noisy.check_in(&check_in("backup")).await;
    open_until_marked(&mut browser, "/projects/1/cron-monitors", "Succeeded").await;
    server.clock.advance(Duration::from_secs(1));
    had_no_room(&soon(refused).await.unwrap(), EVENTS);

    // What is in the Backlog still counts after a restart.
    let server = server.stop().await.start().await;
    let mut browser = browser.on(&server);
    let noisy = Sdk::new(&browser.open("/projects/1/settings").await);
    let quiet = Sdk::new(&browser.open("/projects/2/settings").await);
    until_processing_failed(&server, 10).await;
    let refused = send(&noisy, small(1000));
    until(|| waiting(&server) == 1).await;
    assert_eq!(quiet.send(large(5)).await.status, 200);
    server.clock.advance(Duration::from_secs(1));
    had_no_room(&soon(refused).await.unwrap(), EVENTS);

    // The one that waits gets the room that processing gives back.
    server.mend_disk();
    server.clock.advance(Duration::from_millis(8_500));
    let waits = send(&noisy, small(taken));
    until(|| waiting(&server) == 1).await;
    server.clock.advance(Duration::from_millis(500));
    assert_eq!(soon(waits).await.unwrap().status, 200);
    let all = format!("{} Events", taken + 1);
    open_until_it_shows(&mut browser, "/projects/1/issues", &all).await;
    open_until_it_shows(&mut browser, "/projects/2/issues", "6 Events").await;
}

#[tokio::test]
async fn what_could_not_be_saved_takes_no_room() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    let backlog = Connection::open(server.data_dir().join("backlog.sqlite3")).unwrap();
    let refuse = "CREATE TRIGGER full BEFORE INSERT ON envelopes
        BEGIN SELECT raise(ABORT, 'refused by the test'); END";
    backlog.execute_batch(refuse).unwrap();
    for number in 0..135 {
        assert_eq!(sdk.send(large(number)).await.status, 500);
    }
    let refused = sdk.send(check_in_envelope(&check_in("backup"))).await;
    assert_eq!(refused.status, 500);
    backlog.execute_batch("DROP TRIGGER full").unwrap();
    server.clock.advance(Duration::from_secs(10));
    let line = "135 Events that could not be saved, 1 Check-in that could not be saved.";
    open_until_it_shows(&mut browser, "/projects/1/cron-monitors", line).await;
    assert_eq!(sdk.send(large(1)).await.status, 200);
    open_until_it_shows(&mut browser, "/projects/1/issues", "It broke").await;
}

#[tokio::test]
async fn an_event_does_not_wait_until_all_that_another_project_sent_is_processed() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let noisy = Sdk::new(&create_project(&mut browser, "Checkout").await);
    server.break_disk();
    for number in 0..200 {
        assert_eq!(noisy.send(small(number)).await.status, 200);
    }
    for project in 2..5 {
        let quiet = Sdk::new(&create_project(&mut browser, "Quiet").await);
        assert_eq!(quiet.send(small(project)).await.status, 200);
    }
    until_processing_failed(&server, 10).await;
    // It stores 100 Events in all, and no more.
    let main = Connection::open(server.data_dir().join("warder.sqlite3")).unwrap();
    let stop = "CREATE TRIGGER stop BEFORE INSERT ON events
        WHEN (SELECT count(*) FROM events) >= 100
        BEGIN SELECT raise(ABORT, 'refused by the test'); END";
    main.execute_batch(stop).unwrap();
    server.mend_disk();
    server.clock.advance(Duration::from_secs(10));
    for project in 2..5 {
        let issues = format!("/projects/{project}/issues");
        open_until_it_shows(&mut browser, &issues, "It broke").await;
    }
    until_processing_failed(&server, 1).await;
    main.execute_batch("DROP TRIGGER stop").unwrap();
    server.clock.advance(Duration::from_secs(1));
    open_until_it_shows(&mut browser, "/projects/1/issues", "200 Events").await;
}
