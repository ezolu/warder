//! The Purge, which removes a deleted Project and everything it owns for good (ADR 0013): by itself seven days after it was
//! deleted, or at once when an Owner deletes it permanently.

use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

use rusqlite::Connection;
use serde_json::json;

use crate::support::{
    authenticator::set_up_2fa,
    browser::{Browser, Page},
    leftovers::{dangling, left_of},
    people::{PASSWORD, set_up, sign_in},
    sdk::{Sdk, check_in_envelope, create_project, envelope, event_id, log, open_until_it_shows},
    server::TestServer,
    soon,
};

const PENDING: &str = "/projects?show=pending";
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// What `fill` puts into the tables of a Project, and its files.
pub const FILLED: [&str; 37] = [
    "alert_rule_channels",
    "alert_rules",
    "alerted_issues",
    "channels",
    "counted_envelopes",
    "counted_logs",
    "cron_environments",
    "cron_issues",
    "cron_monitors",
    "event_hours",
    "event_index",
    "event_names",
    "event_tags",
    "events",
    "grouping_keys",
    "issue_history",
    "issue_labels",
    "issue_tags",
    "issues",
    "judgements",
    "log_counts",
    "log_names",
    "losses",
    "mute_arrivals",
    "mutes",
    "notifications",
    "notified_issues",
    "project_keys",
    "projects",
    "recorded_check_ins",
    "regressions",
    "releases",
    "runs",
    "saved_searches",
    "taken_hours",
    "events/p",
    "logs/p",
];

/// Waits until the Project with the id `project` has something in each of `tables`, as [`left_of`] names them without its
/// id.
pub async fn until_filled(server: &TestServer, project: i64, tables: &[&str]) {
    let named = |table: &String| {
        let start = format!("p{project}");
        table
            .replace(&format!("/{start}-d"), "/p")
            .replace(&format!("/{start}"), "/p")
    };
    let missing = || {
        let left = left_of(server.data_dir(), project);
        let has: BTreeSet<String> = left.keys().map(named).collect();
        let missing = tables.iter().filter(|table| !has.contains(**table));
        missing.count()
    };
    soon(async {
        while missing() > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
}

/// The id of the Project whose settings `page` shows.
fn id_of(page: &Page) -> i64 {
    let id = page.address.strip_prefix("/projects/").unwrap();
    id.split('/').next().unwrap().parse().unwrap()
}

/// Presses `button` in the preview of the Issue called `title` in `list`, with `fields`.
async fn press(
    browser: &mut Browser,
    list: &str,
    title: &str,
    button: &str,
    fields: &[(&str, &str)],
) {
    let page = open_until_it_shows(browser, list, title).await;
    let issue = page
        .issues()
        .into_iter()
        .find(|issue| issue.title == title)
        .unwrap();
    let preview = browser.open(&issue.link).await;
    let done = browser.submit(&preview, button, fields).await;
    assert_eq!(done.status, 200, "{}", done.html);
}

/// Creates a Project called `name`, with something in each table of [`FILLED`], and returns its SDK and id.
pub async fn fill(server: &TestServer, browser: &mut Browser, name: &str) -> (Sdk, i64) {
    let settings = create_project(browser, name).await;
    let (sdk, id) = (Sdk::new(&settings), id_of(&settings));
    let notifications = browser.open(&format!("/projects/{id}/notifications")).await;
    let fields = [("name", "On call"), ("address", "https://example.com/")];
    let added = browser
        .submit(&notifications, "Add webhook Channel", &fields)
        .await;
    let ruled = browser
        .submit(&added, "Save new Alert rule", &[("name", "All")])
        .await;
    ruled.shows("The Alert rule was saved.");

    let send = async |number: usize, title: &str| {
        let event = json!({
            "message": title,
            "release": "1.0.0",
            "environment": "production",
            "tags": { "card": "visa" },
        });
        sdk.capture(&event_id(id as usize * 100 + number), &event)
            .await;
    };
    let list = format!("/projects/{id}/issues?state=all");
    send(1, "It broke").await;
    send(2, "Out of stock").await;
    press(browser, &list, "It broke", "Add Label", &[("name", "Card")]).await;
    press(browser, &list, "It broke", "Resolve now", &[]).await;
    let volume = [("events", "100"), ("within", "3600")];
    press(
        browser,
        &list,
        "Out of stock",
        "Mute until that many",
        &volume,
    )
    .await;
    send(3, "It broke").await;
    send(4, "Out of stock").await;

    let mut declined = log(0.0, "The card was declined");
    declined["attributes"]["sentry.environment"] =
        json!({ "value": "production", "type": "string" });
    sdk.log(&[declined]).await;
    let logs = format!("/projects/{id}/logs?q=card");
    let found = open_until_it_shows(browser, &logs, "The card was declined").await;
    browser
        .submit(&found, "Save search", &[("name", "Cards")])
        .await;
    let schedule = json!({ "schedule": { "type": "crontab", "value": "@daily" } });
    sdk.check_in(
        &json!({ "monitor_slug": "backup", "status": "error", "monitor_config": schedule }),
    )
    .await;
    let report = json!({
        "timestamp": "2030-01-01T00:00:00Z",
        "discarded_events": [{ "quantity": 3, "category": "error", "reason": "sample_rate" }],
    });
    let answer = sdk
        .send(format!("{{}}\n{{\"type\":\"client_report\"}}\n{report}\n"))
        .await;
    assert_eq!(answer.status, 200);
    // What SDKs dropped is saved by then.
    server.clock.advance(Duration::from_secs(10));
    until_filled(server, id, &FILLED).await;
    (sdk, id)
}

/// The server's Backlog.
fn backlog(server: &TestServer) -> Connection {
    Connection::open(server.data_dir().join("backlog.sqlite3")).unwrap()
}

/// Waits until `sql` on the Backlog counts `count`.
async fn until_counted(server: &TestServer, sql: &str, count: i64) {
    let is_so = async {
        while backlog(server)
            .query_row(sql, [], |row| row.get::<_, i64>(0))
            .unwrap()
            != count
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    soon(is_so).await;
}

/// Leaves an envelope of `sdk`'s Project in the Backlog that was set aside, and one that waits to be tried again.
async fn leave_in_backlog(server: &TestServer, sdk: &Sdk) {
    let main = Connection::open(server.data_dir().join("warder.sqlite3")).unwrap();
    main.execute_batch(
        "CREATE TRIGGER refuse BEFORE INSERT ON issues WHEN new.title = 'Bad'
        BEGIN SELECT raise(ABORT, 'refused by the test'); END",
    )
    .unwrap();
    let bad = json!({ "message": "Bad" });
    sdk.capture(&event_id(901), &bad).await;
    for tries in 1..3 {
        until_counted(server, "SELECT coalesce(sum(failed), 0) FROM tries", tries).await;
        soon(server.clock.next_deadline()).await;
        server.clock.advance(Duration::from_secs(1));
    }
    until_counted(server, "SELECT count(*) FROM set_aside", 1).await;
    sdk.capture(&event_id(902), &bad).await;
    until_counted(server, "SELECT coalesce(sum(failed), 0) FROM tries", 1).await;
}

/// Waits until the list of Projects pending deletion has none of them any more: they are purged.
async fn until_purged(browser: &mut Browser) -> Page {
    open_until_it_shows(browser, PENDING, "No Projects are pending deletion.").await
}

async fn delete(browser: &mut Browser, id: i64, name: &str) -> Page {
    let settings = browser.open(&format!("/projects/{id}/settings")).await;
    let typed = [("name", name), ("password", PASSWORD)];
    let deleted = browser.submit(&settings, "Delete Project", &typed).await;
    assert_eq!(deleted.address, PENDING, "{}", deleted.html);
    deleted
}

#[tokio::test]
async fn everything_a_project_owns_is_purged_by_itself_seven_days_after_it_was_deleted() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let (checkout, checkout_id) = fill(&server, &mut browser, "Checkout").await;
    let (_, stock_id) = fill(&server, &mut browser, "Stock").await;
    leave_in_backlog(&server, &checkout).await;
    let stock = left_of(server.data_dir(), stock_id);
    let backlog = ["backlog:envelopes", "backlog:set_aside", "backlog:tries"].map(str::to_owned);
    let left = left_of(server.data_dir(), checkout_id);
    assert!(
        backlog.iter().all(|table| left.contains_key(table)),
        "{left:?}"
    );

    delete(&mut browser, checkout_id, "Checkout").await;
    // Refused now, and counted.
    let event = envelope(&event_id(999), &json!({ "message": "It broke" }));
    assert_eq!(checkout.send(&event).await.status, 429);
    let check_in = json!({ "monitor_slug": "backup", "status": "ok" });
    assert_eq!(
        checkout.send(check_in_envelope(&check_in)).await.status,
        429
    );
    server.clock.advance(Duration::from_secs(10));

    server.clock.advance(7 * DAY - Duration::from_secs(11));
    // So long that the session has ended.
    let (mut browser, _) = sign_in(&server, "amira@example.com").await;
    let pending = browser.open(PENDING).await;
    pending.shows("Checkout");
    pending.shows("(1 day left)");
    assert!(!left_of(server.data_dir(), checkout_id).is_empty());
    server.clock.advance(Duration::from_secs(1));
    until_purged(&mut browser).await;

    let left = left_of(server.data_dir(), checkout_id);
    assert!(left.is_empty(), "{left:?}");
    assert_eq!(dangling(server.data_dir()), Vec::<String>::new());
    // Nothing of the other Project is gone, but what waited for a day to be sent.
    let after = left_of(server.data_dir(), stock_id);
    let kept = stock
        .iter()
        .filter(|(table, _)| !table.starts_with("notifi"));
    for (table, count) in kept {
        assert!(after.get(table) >= Some(count), "{table}: {after:?}");
    }
    let issues = browser
        .open(&format!("/projects/{stock_id}/issues?state=all"))
        .await;
    issues.shows("Out of stock");
    let logs = format!("/projects/{stock_id}/logs?range=30d");
    browser.open(&logs).await.shows("The card was declined");

    // Its DSN is as unknown as any other key, and its address finds nothing.
    assert_eq!(checkout.send(&event).await.status, 403);
    let gone = browser
        .open(&format!("/projects/{checkout_id}/settings"))
        .await;
    assert_eq!(gone.status, 404);
    assert!(!gone.html.contains("Checkout"), "{}", gone.html);

    // One row stays, without the name, and the id is never given again.
    let main = Connection::open(server.data_dir().join("warder.sqlite3")).unwrap();
    let sql = "SELECT id, purged_at - deleted_at, deleted_by_name FROM purged_projects";
    let row = main.query_row(sql, [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)));
    let week = 7 * 24 * 60 * 60 * 1000;
    assert_eq!(row.unwrap(), (checkout_id, week, "Amira Khan".to_owned()));
    let sql = "SELECT group_concat(name) FROM pragma_table_info('purged_projects')";
    let columns: String = main.query_row(sql, [], |row| row.get(0)).unwrap();
    assert!(
        !columns.split(',').any(|column| column == "name"),
        "{columns}"
    );
    let created = create_project(&mut browser, "Checkout").await;
    assert_eq!(id_of(&created), stock_id + 1);
}

#[tokio::test]
async fn an_owner_deletes_a_project_permanently_at_once_with_the_same_confirmation() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let (app, _) = set_up_2fa(&mut browser, &server).await;
    let (checkout, checkout_id) = fill(&server, &mut browser, "Checkout").await;
    let settings = create_project(&mut browser, "Stock").await;
    let (stock, stock_id) = (Sdk::new(&settings), id_of(&settings));
    browser.submit(&settings, "Archive Project", &[]).await;

    server.clock.advance(Duration::from_secs(30));
    let typed = [
        ("name", "Checkout"),
        ("password", PASSWORD),
        ("code", &app.code(&server)),
    ];
    let settings = browser
        .open(&format!("/projects/{checkout_id}/settings"))
        .await;
    browser.submit(&settings, "Delete Project", &typed).await;
    // Both are refused, and counted, but not saved yet.
    let event = envelope(&event_id(999), &json!({ "message": "It broke" }));
    assert_eq!(checkout.send(&event).await.status, 429);
    assert_eq!(stock.send(&event).await.status, 429);

    let pending = browser.open(PENDING).await;
    pending.shows("Delete permanently now");
    pending.shows("cannot be restored");
    let purge = async |browser: &mut Browser, typed: &[(&str, &str)]| {
        let pending = browser.open(PENDING).await;
        browser.submit(&pending, "Delete permanently", typed).await
    };
    for (typed, why) in [
        (
            [("name", "checkout"), ("password", PASSWORD), ("code", "")],
            "Type the name exactly as it is shown.",
        ),
        (
            [("name", "Checkout"), ("password", "wrong"), ("code", "")],
            "This password is wrong.",
        ),
        (
            [
                ("name", "Checkout"),
                ("password", PASSWORD),
                ("code", "000000"),
            ],
            "This code is wrong.",
        ),
    ] {
        let refused = purge(&mut browser, &typed).await;
        assert_eq!(refused.status, 422, "{}", refused.html);
        assert!(refused.html.contains(why), "{why}: {}", refused.html);
        assert!(
            refused.html.contains("<details class=\"inline\" open>"),
            "{}",
            refused.html
        );
    }
    assert!(!left_of(server.data_dir(), checkout_id).is_empty());

    server.clock.advance(Duration::from_secs(30));
    let typed = [
        ("name", "Checkout"),
        ("password", PASSWORD),
        ("code", &app.code(&server)),
    ];
    let purged = purge(&mut browser, &typed).await;
    assert_eq!(purged.address, PENDING, "{}", purged.html);
    until_purged(&mut browser).await;
    let left = left_of(server.data_dir(), checkout_id);
    assert!(left.is_empty(), "{left:?}");
    assert_eq!(checkout.send(&event).await.status, 403);

    // What was refused of the other Project is saved, although what was refused of this one is not.
    server.clock.advance(Duration::from_secs(10));
    let refused = "Refused in the last 24 hours:</b> 1 Event while the Project was archived.";
    open_until_it_shows(
        &mut browser,
        &format!("/projects/{stock_id}/settings"),
        refused,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn other_projects_are_taken_and_processed_on_time_while_a_large_one_is_purged() {
    const EVENTS: usize = 1200;
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let settings = create_project(&mut browser, "Checkout").await;
    let (checkout, checkout_id) = (Sdk::new(&settings), id_of(&settings));
    let stock = Sdk::new(&create_project(&mut browser, "Stock").await);
    let mut sending = tokio::task::JoinSet::new();
    for number in 0..EVENTS {
        let sdk = checkout.clone();
        sending.spawn(async move {
            let title = format!("Issue {number}");
            let tags: serde_json::Map<_, _> = (0..8)
                .map(|tag| (format!("tag{tag}"), json!(format!("{number}-{tag}"))))
                .collect();
            let event = json!({ "message": title, "fingerprint": [title], "tags": tags });
            sdk.capture(&event_id(number), &event).await;
        });
        if sending.len() >= 16 {
            sending.join_next().await.unwrap().unwrap();
        }
    }
    sending.join_all().await;
    let all = format!("/projects/{checkout_id}/issues?state=all");
    open_until_it_shows(&mut browser, &all, &format!(">Issue {}<", EVENTS - 1)).await;

    delete(&mut browser, checkout_id, "Checkout").await;
    let pending = browser.open(PENDING).await;
    let typed = [("name", "Checkout"), ("password", PASSWORD)];
    browser.submit(&pending, "Delete permanently", &typed).await;
    let mut slowest = Duration::ZERO;
    for number in 0..5 {
        let sent = Instant::now();
        let title = format!("Out of stock {number}");
        let event = json!({ "message": title, "fingerprint": [title] });
        stock.capture(&event_id(number), &event).await;
        slowest = slowest.max(sent.elapsed());
    }
    open_until_it_shows(&mut browser, "/projects/2/issues", "Out of stock 4").await;
    // It was still being purged then.
    let pending = browser.open(PENDING).await;
    pending.shows("Being purged now");
    assert!(!pending.offers("Restore"));
    let closed = browser
        .open(&format!("/projects/{checkout_id}/settings"))
        .await;
    assert_eq!(closed.status, 404);
    assert!(
        closed.html.contains("It is being purged now."),
        "{}",
        closed.html
    );
    assert!(!closed.offers("Restore Project"));
    assert!(slowest < Duration::from_secs(1), "{slowest:?}");
    until_purged(&mut browser).await;
}
