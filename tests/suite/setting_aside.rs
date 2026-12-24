//! What cannot be processed: an envelope that fails each time, and a disk that does.

use std::{fs, path::Path, time::Duration};

use rusqlite::Connection;
use serde_json::json;

use crate::support::{
    people::set_up,
    sdk::{Sdk, create_project, event_id, log, open_until_it_shows},
    server::TestServer,
    soon,
};

/// Makes every Event fail whose Issue would be called `title`, as if Warder had a bug.
fn refuse(server: &TestServer, title: &str) {
    let main = Connection::open(server.data_dir().join("warder.sqlite3")).unwrap();
    let sql = format!(
        "CREATE TRIGGER refuse BEFORE INSERT ON issues WHEN new.title = '{title}'
        BEGIN SELECT raise(ABORT, 'refused by the test'); END"
    );
    main.execute_batch(&sql).unwrap();
}

/// The server's Backlog, to see what no page shows yet, and to damage it.
fn backlog(data_dir: &Path) -> Connection {
    Connection::open(data_dir.join("backlog.sqlite3")).unwrap()
}

fn set_aside(data_dir: &Path) -> i64 {
    let sql = "SELECT count(*) FROM set_aside";
    let count = backlog(data_dir).query_row(sql, [], |row| row.get(0));
    count.unwrap()
}

async fn until_set_aside(server: &TestServer, count: i64) {
    let is_so = async {
        while set_aside(server.data_dir()) != count {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    soon(is_so).await;
}

/// Lets what failed be tried again.
async fn try_again(server: &TestServer) {
    soon(server.clock.next_deadline()).await;
    server.clock.advance(Duration::from_secs(1));
}

/// Time stands still at first, so nobody waits for the bad one.
#[tokio::test]
async fn an_envelope_that_fails_holds_up_no_other_project_and_its_own_only_for_three_tries() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    let other = Sdk::new(&create_project(&mut browser, "Storefront").await);
    refuse(&server, "Bad");
    for (number, message) in ["Before", "Bad", "After"].into_iter().enumerate() {
        let event = json!({ "message": message });
        sdk.capture(&event_id(number), &event).await;
        other
            .capture(&event_id(number), &json!({ "message": "It broke" }))
            .await;
    }
    open_until_it_shows(&mut browser, "/projects/2/issues", "3 Events").await;
    open_until_it_shows(&mut browser, "/projects/1/issues", "Before").await;

    for _ in 0..2 {
        let issues = browser.open("/projects/1/issues").await;
        assert!(!issues.html.contains("After"));
        try_again(&server).await;
    }
    let issues = open_until_it_shows(&mut browser, "/projects/1/issues", "After").await;
    assert!(!issues.html.contains("Bad"));
}

#[tokio::test]
async fn a_failure_of_the_disk_is_never_the_envelopes_fault() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    server.break_disk();
    for number in 1..=3 {
        let event = json!({ "message": format!("It broke {number} times") });
        sdk.capture(&event_id(number), &event).await;
    }
    for tries in 1..=5 {
        let next_try = soon(server.clock.next_deadline()).await;
        let seconds = next_try.duration_since(server.clock.now()).as_secs();
        assert_eq!(seconds, 10, "after {tries} tries");
        let issues = browser.open("/projects/1/issues").await;
        issues.shows("No Issues yet");
        if tries < 5 {
            server.clock.advance(Duration::from_secs(10));
        }
    }
    server.mend_disk();
    server.clock.advance(Duration::from_secs(10));
    open_until_it_shows(&mut browser, "/projects/1/issues", "3 Events").await;
    assert_eq!(server.clock.deadlines(), []);
}

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

#[tokio::test]
async fn tries_are_counted_over_a_restart_and_what_was_set_aside_is_kept_for_7_days() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    refuse(&server, "Bad");
    let bad = json!({ "message": "Bad" });
    sdk.capture(&event_id(1), &bad).await;
    try_again(&server).await;
    soon(server.clock.next_deadline()).await;
    assert_eq!(set_aside(server.data_dir()), 0);

    let server = server.stop().await.start().await;
    until_set_aside(&server, 1).await;
    let first = soon(server.clock.next_deadline()).await;
    assert_eq!(first, server.clock.now() + 7 * DAY);

    // Nothing else wakes the server until then.
    server.clock.advance(DAY);
    let mut browser = browser.on(&server);
    let sdk = Sdk::new(&browser.open("/projects/1/settings").await);
    sdk.capture(&event_id(2), &bad).await;
    for _ in 0..2 {
        let again = server.clock.now() + Duration::from_secs(1);
        let failed = async {
            while !server.clock.deadlines().contains(&again) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        soon(failed).await;
        server.clock.advance(Duration::from_secs(1));
    }
    until_set_aside(&server, 2).await;
    server.clock.advance(6 * DAY - Duration::from_millis(2001));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(set_aside(server.data_dir()), 2);
    server.clock.advance(Duration::from_millis(1));
    until_set_aside(&server, 1).await;

    // The other one is due while the server does not run.
    let stopped = server.stop().await;
    stopped.clock.advance(DAY + Duration::from_secs(2));
    let server = stopped.start().await;
    until_set_aside(&server, 0).await;
    assert_eq!(server.clock.deadlines(), []);
}

/// Each is damaged in another way, and some make Warder panic.
#[tokio::test]
async fn damaged_envelopes_stop_neither_the_server_from_starting_nor_the_ones_behind_them() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    server.break_disk();
    sdk.capture(&event_id(1), &json!({ "message": "It broke" }))
        .await;
    soon(server.clock.next_deadline()).await;
    server.mend_disk();
    let stopped = server.stop().await;
    let logs = r#"{"type":"log"}
{"items":[{"timestamp":1,"body":"Paid"}]}
"#;
    let event = "{\"type\":\"event\"}\n{}\n";
    let damaged: [(i64, i64, &[u8], &str); 7] = [
        (1, 0, &[1; 16], "\0\0\0\0"),
        (1, 0, &[1; 16], "{\"type\":\"event\",\"length\":100}\n{}\n"),
        (1, 0, &[1; 16], "{\"type\":\"event\"}\n{\"mess\n"),
        (1, i64::MAX, &[1; 16], event),
        (1, 0, &[1; 3], event),
        // The first time there is, from which Warder counts back.
        (1, -377_705_023_201_000, &[1; 16], logs),
        // There is no such Project, as after a Purge, so it is dropped and not set aside.
        (77, 0, &[1; 16], event),
    ];
    for (number, (project, received_at, event_id, items)) in damaged.iter().enumerate() {
        // Ahead of the good one.
        let add = "INSERT INTO envelopes
            (id, organisation_id, project_id, received_at, event_id, items)
            VALUES (?1, 1, ?2, ?3, ?4, ?5)";
        let values = (
            number as i64 - 10,
            project,
            received_at,
            event_id,
            items.as_bytes(),
        );
        backlog(stopped.data_dir()).execute(add, values).unwrap();
    }

    let server = stopped.start().await;
    let mut browser = browser.on(&server);
    for _ in 0..12 {
        browser
            .open("/projects/1/issues")
            .await
            .shows("No Issues yet");
        try_again(&server).await;
    }
    let issues = open_until_it_shows(&mut browser, "/projects/1/issues", "It broke").await;
    assert_eq!(issues.issues()[0].events, "1 Event");
    until_set_aside(&server, 6).await;
    let backlog = backlog(server.data_dir());
    let sql = "SELECT count(*) FROM set_aside WHERE reason LIKE '%panicked%'";
    let panicked: i64 = backlog.query_row(sql, [], |row| row.get(0)).unwrap();
    assert!(panicked > 0);
    let sql = "SELECT count(*) FROM envelopes UNION ALL SELECT count(*) FROM set_aside WHERE project_id = 77";
    let mut left = backlog.prepare(sql).unwrap();
    let left: Vec<i64> = left
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(left, [0, 0]);
}

/// A new day starts with what was learned from the last one.
#[tokio::test]
async fn logs_are_stored_although_those_of_the_day_before_are_damaged() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    sdk.log(&[log(0.0, "Paid")]).await;
    open_until_it_shows(&mut browser, "/projects/1/logs", "Paid").await;

    let stopped = server.stop().await;
    let file = stopped.data_dir().join("logs/p1-d2030-01-01.sqlite3");
    let length = fs::metadata(&file).unwrap().len() as usize;
    fs::write(&file, "no database".repeat(length / 11)).unwrap();
    stopped.clock.advance(DAY + DAY / 2);
    let server = stopped.start().await;
    let mut browser = browser.on(&server);
    let sdk = Sdk::new(&browser.open("/projects/1/settings").await);
    sdk.log(&[log(1.5 * DAY.as_secs_f64(), "Refunded")]).await;
    open_until_it_shows(&mut browser, "/projects/1/logs", "Refunded").await;
}

/// Without a time, nothing but that tells them apart.
#[tokio::test]
async fn equal_logs_without_a_time_are_all_stored() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    for _ in 0..3 {
        sdk.log(&[json!({ "level": "info", "body": "Paid" })]).await;
    }
    sdk.log(&[log(0.0, "Last")]).await;
    let logs = open_until_it_shows(&mut browser, "/projects/1/logs", "Last").await;
    assert_eq!(logs.logs().len(), 4);
}
