//! How Events and Logs of the same trace lead to each other.

use std::{fs, time::Duration};

use serde_json::{Value, json};

use crate::support::{
    browser::{Browser, Page},
    captures::{Step, apps, items_of},
    log_files::{change, make_endless, mend, until_it_is_read},
    people::set_up,
    sdk::{START, Sdk, create_project, event_id, log, open_until_it_shows, until_processed},
    server::TestServer,
    soon,
};

const TRACE: &str = "0af7651916cd43dd8448eb211c80319c";
const OTHER: &str = "4bf92f3577b34da6a3ce929d0e0e4736";

const TITLE: &str = "Logs of the same trace";

/// A Log of the trace with the id `trace`.
fn traced(trace: &str, seconds: f64, message: &str) -> Value {
    let mut log = log(seconds, message);
    log["trace_id"] = trace.into();
    log
}

/// An Event of the trace with the id `trace`, which is in an Issue of its own for each `message`.
fn event(trace: &str, seconds: f64, message: &str) -> Value {
    json!({
        "message": message, "fingerprint": [message], "timestamp": START + seconds,
        "contexts": { "trace": { "trace_id": trace, "span_id": "b7ad6b7169203331" } },
    })
}

/// A server a minute after its start, with the Projects Shop and Stock.
async fn start() -> (TestServer, Browser, Sdk, Sdk) {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let shop = Sdk::new(&create_project(&mut browser, "Shop").await);
    let stock = Sdk::new(&create_project(&mut browser, "Stock").await);
    server.clock.advance(Duration::from_secs(60));
    (server, browser, shop, stock)
}

/// The Logs in a list, as "Shop: Paid".
fn listed(page: &Page) -> Vec<String> {
    let logs = page.logs().into_iter();
    logs.map(|log| format!("{}: {}", log.project, log.message))
        .collect()
}

/// What a person reads beside an Event about the Logs of its trace.
fn logs_of(page: &Page) -> String {
    let section = page.section(TITLE).unwrap();
    // It is hidden once something follows.
    let shown = section.strip_prefix("Reading… ");
    shown.unwrap_or(&section).to_owned()
}

#[tokio::test]
async fn an_event_shows_the_logs_of_its_trace_from_all_projects_and_both_sides_of_midnight() {
    let (_server, mut browser, shop, stock) = start().await;
    shop.log(&[
        traced(TRACE, -2.0, "Opened the cart"),
        traced(OTHER, 1.0, "Someone else"),
        log(1.0, "Nobody"),
        traced(TRACE, 5.0, "Told the customer"),
    ])
    .await;
    stock
        .log(&[
            traced(TRACE, -1.0, "Looked for the price"),
            traced(TRACE, 3.0, "Found no price"),
        ])
        .await;
    // SDKs write the id in different ways.
    let written = "0AF76519-16CD-43DD-8448-EB211C80319C";
    shop.capture(&event_id(1), &event(written, 4.0, "It broke"))
        .await;
    open_until_it_shows(&mut browser, "/projects/2/logs", "Found no price").await;

    let issue = open_until_it_shows(&mut browser, "/projects/1/issues/1", "Event id").await;
    assert_eq!(
        listed(&issue),
        [
            "Shop: Told the customer",
            "Stock: Found no price",
            "Stock: Looked for the price",
            "Shop: Opened the cart",
        ]
    );
    // It says which came before the error, and on which day.
    let section = issue.section(TITLE).unwrap();
    let parts = ["Told the customer", "This Event", "Found no price"];
    let places = parts.map(|part| section.find(part).unwrap());
    assert!(places.is_sorted(), "{section}");
    assert!(section.contains("31 Dec 23:59:58.000"), "{section}");

    // Each opens, and leads back to all Logs of the trace.
    let log = browser.open(&issue.logs()[1].link).await;
    log.shows("<code>Found no price</code>");
    let all = browser.open(&log.link("Back to All Logs").unwrap()).await;
    assert_eq!(listed(&all), listed(&issue));
    let all = browser
        .open(&issue.link("All Logs of this trace").unwrap())
        .await;
    assert_eq!(listed(&all), listed(&issue));
}

#[tokio::test]
async fn an_event_shows_the_logs_that_are_closest_to_it() {
    let (_server, mut browser, shop, stock) = start().await;
    let logs = |from: u32, name: &str| -> Vec<_> {
        let seconds = (from..from + 40).step_by(2);
        let log = |second| traced(TRACE, f64::from(second), &format!("{name} {second}"));
        seconds.map(log).collect()
    };
    shop.log(&logs(0, "Second")).await;
    stock.log(&logs(1, "Second")).await;
    // Close to the second Event only.
    shop.log(&[traced(TRACE, -90_000.0, "Long ago")]).await;
    for (number, second) in [(1, 20.0), (2, -80_000.0)] {
        let event = event(TRACE, second, &format!("Broken {number}"));
        shop.capture(&event_id(number), &event).await;
    }
    until_processed(&mut browser, &shop, 99).await;
    until_processed(&mut browser, &stock, 99).await;
    let messages = |page: &Page| {
        let logs = page.logs().into_iter().map(|log| log.message);
        logs.collect::<Vec<_>>().join(" ").replace("Second ", "")
    };

    // One of the same moment led to it.
    let issue = browser.open("/projects/1/issues/1").await;
    let expected = "25 24 23 22 21 20 19 18 17 16 15 14 13 12 11";
    assert_eq!(messages(&issue), expected);
    let section = issue.section(TITLE).unwrap();
    let (after, before) = section.split_once("This Event").unwrap();
    assert!(after.ends_with("Stock 00:00:20.000 "), "{section}");
    assert!(before.contains("Second 20 Shop"), "{section}");

    // The first Logs after it are those of the next day, and not the latest of that.
    let issue = browser.open("/projects/1/issues/2").await;
    assert_eq!(messages(&issue), "4 3 2 1 0 Long ago");
}

#[tokio::test]
async fn one_line_says_why_an_event_has_no_logs() {
    let (server, mut browser, shop, _) = start().await;
    shop.log(&[log(1.0, "Nobody"), traced(TRACE, 2.0, "Paid")])
        .await;
    // Some SDKs write an id of zeros where there is no trace.
    let zeros = "0".repeat(32);
    shop.log(&[traced(&zeros, 3.0, "Nobody either")]).await;
    let without = json!({ "message": "Without", "timestamp": START + 4.0 });
    shop.capture(&event_id(1), &without).await;
    shop.capture(&event_id(2), &event(&zeros, 4.0, "Zeros"))
        .await;
    shop.capture(&event_id(3), &event(OTHER, 4.0, "Other"))
        .await;
    shop.capture(&event_id(4), &event(TRACE, 4.0, "Traced"))
        .await;
    until_processed(&mut browser, &shop, 99).await;

    let no_trace = "This Event has no trace, so it is not known which Logs belong to it.";
    let no_logs = "No Logs of this trace are kept. None were sent, or they have expired.";
    for (issue, expected) in [(1, no_trace), (2, no_trace), (3, no_logs)] {
        let page = browser.open(&format!("/projects/1/issues/{issue}")).await;
        assert_eq!(logs_of(&page), expected);
        assert_eq!(page.html.matches("</html>").count(), 1);
    }
    let page = browser.open("/projects/1/issues/4").await;
    assert_eq!(listed(&page), ["Shop: Paid"]);
    // This is how a day of Logs expires.
    fs::remove_file(server.data_dir().join("logs/p1-d2030-01-01.sqlite3")).unwrap();
    let page = browser.open("/projects/1/issues/4").await;
    assert_eq!(logs_of(&page), no_logs);
}

/// Opens `address`, whose Logs take longer than there is time, and returns the answer with what came at once.
async fn open_at_once(browser: &Browser, address: &str) -> (reqwest::Response, String) {
    let mut page = soon(browser.request_live(address)).await;
    assert_eq!(page.status(), 200);
    let mut start = String::new();
    while !start.contains(&format!(">{TITLE}</h2>")) {
        let more = soon(page.chunk()).await.unwrap().unwrap();
        start.push_str(std::str::from_utf8(&more).unwrap());
    }
    (page, start)
}

/// The rest of the page.
async fn rest(page: reqwest::Response) -> String {
    soon(page.text()).await.unwrap()
}

#[tokio::test]
async fn everything_else_of_an_event_shows_before_its_logs_are_read() {
    let (server, mut browser, shop, stock) = start().await;
    let mut event = event(TRACE, 4.0, "It broke");
    event["tags"] = json!({ "region": "eu" });
    stock.log(&[traced(TRACE, 1.0, "Looked")]).await;
    shop.log(&[traced(TRACE, 2.0, "Paid")]).await;
    shop.capture(&event_id(1), &event).await;
    until_processed(&mut browser, &shop, 99).await;
    until_processed(&mut browser, &stock, 99).await;
    let address = "/projects/1/issues/1";

    // Those of the Event's own Project are read first.
    for (file, expected) in [
        ("p2-d2030-01-01.sqlite3", "Paid"),
        ("p1-d2030-01-01.sqlite3", ""),
    ] {
        make_endless(&server, file);
        let now = server.clock.now();
        // Time stands still, so nothing here waited for the Logs.
        let (page, start) = open_at_once(&browser, address).await;
        for part in [
            "<h1>It broke</h1>",
            "Event id",
            "Tags of all Events",
            ">eu<",
        ] {
            assert!(start.contains(part), "no {part} in {start}");
        }
        assert!(!start.contains("Paid") && !start.contains("</main>"));
        assert_eq!(page.headers()["x-accel-buffering"], "no");
        // By then, the files before it were read.
        until_it_is_read(&server, file).await;
        // The server also waits for the end of the session, and perhaps for that first.
        let is_second = async {
            while server
                .clock
                .next_deadline()
                .await
                .duration_since(now)
                .as_millis()
                != 1000
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        soon(is_second).await;
        server.clock.advance(Duration::from_secs(1));
        let rest = rest(page).await;
        assert!(rest.contains("There was no time to look for Logs in every Project."));
        assert!(rest.contains(">All Logs of this trace</a>"));
        assert_eq!(rest.contains("Paid"), !expected.is_empty());
        assert!(!rest.contains("Looked") && rest.contains("</html>"));
        mend(&server, file);
    }
    assert_eq!(
        listed(&browser.open(address).await),
        ["Shop: Paid", "Stock: Looked"]
    );
}

#[tokio::test]
async fn an_event_shows_although_a_file_of_logs_is_damaged() {
    let (server, mut browser, shop, stock) = start().await;
    shop.log(&[traced(TRACE, 2.0, "Paid")]).await;
    stock.log(&[traced(TRACE, 1.0, "Looked")]).await;
    shop.capture(&event_id(1), &event(TRACE, 4.0, "It broke"))
        .await;
    until_processed(&mut browser, &shop, 99).await;
    until_processed(&mut browser, &stock, 99).await;
    change(
        &server,
        "p1-d2030-01-01.sqlite3",
        "DROP TABLE logs; CREATE TABLE logs (id)",
    );
    let issue = browser.open("/projects/1/issues/1").await;
    issue.shows("<h1>It broke</h1>");
    assert_eq!(listed(&issue), ["Stock: Looked"]);
    issue.shows("Some Logs cannot be read. The server’s log says why.");
    assert_eq!(issue.html.matches("</html>").count(), 1);
}

#[tokio::test]
async fn nobody_gets_the_logs_of_an_event_after_signing_out() {
    let (server, mut browser, shop, _) = start().await;
    shop.log(&[traced(TRACE, 2.0, "Paid")]).await;
    shop.capture(&event_id(1), &event(TRACE, 4.0, "It broke"))
        .await;
    until_processed(&mut browser, &shop, 99).await;
    make_endless(&server, "p1-d2030-01-01.sqlite3");
    let dashboard = browser.open("/").await;
    let (page, _) = open_at_once(&browser, "/projects/1/issues/1").await;
    browser.submit(&dashboard, "Sign out", &[]).await;
    // It does not wait for the time to be up.
    let rest = rest(page).await;
    assert!(rest.contains("Open this page again to see them."), "{rest}");
    assert!(!rest.contains("Logs of this trace") && rest.contains("</html>"));
}

#[tokio::test]
async fn whoever_leaves_an_event_no_longer_reads_its_logs() {
    let (server, mut browser, shop, stock) = start().await;
    shop.log(&[traced(TRACE, 2.0, "Paid")]).await;
    stock.log(&[log(1.0, "Counted")]).await;
    shop.capture(&event_id(1), &event(TRACE, 4.0, "It broke"))
        .await;
    until_processed(&mut browser, &shop, 99).await;
    until_processed(&mut browser, &stock, 99).await;
    make_endless(&server, "p1-d2030-01-01.sqlite3");
    // More than can read at the same time.
    for _ in 0..6 {
        let (page, _) = open_at_once(&browser, "/projects/1/issues/1").await;
        until_it_is_read(&server, "p1-d2030-01-01.sqlite3").await;
        drop(page);
    }
    let page = soon(browser.open("/projects/2/logs")).await;
    assert_eq!(page.logs().len(), 1);
}

/// The Issues on the page of a Log, as "It broke: Shop · Open".
fn issues(page: &Page) -> Vec<String> {
    let (_, list) = page.html.split_once("<ul class=\"rows\">").unwrap();
    let (list, _) = list.split_once("</ul>").unwrap();
    let rows = list.split("<li>").skip(1);
    rows.map(|row| {
        let after = |start: &str| {
            let (_, rest) = row.split_once(start).unwrap();
            rest.split('<').next().unwrap()
        };
        format!("{}: {}", after("<b>"), after("<p class=\"help\">"))
    })
    .collect()
}

#[tokio::test]
async fn a_log_leads_to_all_logs_of_its_trace_and_to_the_issues_in_it() {
    let (server, mut browser, shop, stock) = start().await;
    shop.log(&[
        traced(TRACE, -2.0, "Opened the cart"),
        log(1.0, "Nobody"),
        traced(OTHER, 2.0, "Someone else"),
    ])
    .await;
    stock.log(&[traced(TRACE, 3.0, "Found no price")]).await;
    let sent = [
        (&shop, 1, event(TRACE, 4.0, "Not paid")),
        (&shop, 2, event(TRACE, 5.0, "Not paid")),
        // The latest Event of the Issue is of another trace.
        (&shop, 3, event(OTHER, 6.0, "Not paid")),
        (&stock, 4, event(TRACE, 2.0, "No price")),
        (&stock, 5, json!({ "message": "Without" })),
    ];
    for (sdk, number, event) in &sent {
        sdk.capture(&event_id(*number), event).await;
        let project = if std::ptr::eq(*sdk, &shop) { 1 } else { 2 };
        let title = event["message"].as_str().unwrap();
        let address = format!("/projects/{project}/issues?q=%22{title}%22");
        open_until_it_shows(&mut browser, &address, &format!("<b>{title}</b>")).await;
    }
    until_processed(&mut browser, &shop, 99).await;
    until_processed(&mut browser, &stock, 99).await;

    let logs = browser.open("/projects/1/logs").await.logs();
    let messages: Vec<_> = logs.iter().map(|log| log.message.as_str()).collect();
    assert_eq!(messages, ["Someone else", "Nobody", "Opened the cart"]);

    // Long after, the links still lead to the time of the Log.
    server.clock.advance(Duration::from_secs(3 * 24 * 60 * 60));
    let log = browser.open(&logs[2].link).await;
    let all = browser
        .open(&log.link("All Logs of this trace").unwrap())
        .await;
    assert_eq!(
        listed(&all),
        ["Stock: Found no price", "Shop: Opened the cart"]
    );
    assert_eq!(
        issues(&log),
        ["No price: Stock · Open", "Not paid: Shop · Open"]
    );
    // They open at the latest Event of this trace.
    for (title, project, issue, number) in [("No price", 2, 2, 4), ("Not paid", 1, 1, 2)] {
        let link = log.link(&format!("<b>{title}</b>")).unwrap();
        let expected = format!(
            "/projects/{project}/issues/{issue}/events/{}",
            event_id(number)
        );
        assert_eq!(link, expected);
        browser
            .open(&link)
            .await
            .shows(&format!("<h1>{title}</h1>"));
    }

    let nobody = browser.open(&logs[1].link).await;
    nobody.shows("This Log has no trace.");
    assert_eq!(nobody.link("All Logs of this trace"), None);
}

#[tokio::test]
async fn a_log_shows_at_most_20_issues_of_its_trace_and_says_if_there_is_none() {
    let (_server, mut browser, shop, _) = start().await;
    shop.log(&[traced(TRACE, 1.0, "Many"), traced(OTHER, 2.0, "None")])
        .await;
    for number in 0..20 {
        let event = event(TRACE, 3.0, &format!("Issue {number}"));
        shop.capture(&event_id(number), &event).await;
    }
    until_processed(&mut browser, &shop, 99).await;
    let logs = browser.open("/projects/1/logs").await.logs();
    let none = browser.open(&logs[0].link).await;
    none.shows("No Event of this trace is kept.");
    let more = "There are more Issues in this trace.";
    let many = browser.open(&logs[1].link).await;
    assert_eq!(issues(&many).len(), 20);
    assert!(!many.html.contains(more));
    shop.capture(&event_id(20), &event(TRACE, 3.0, "Issue 20"))
        .await;
    until_processed(&mut browser, &shop, 98).await;
    let many = browser.open(&logs[1].link).await;
    assert_eq!(issues(&many).len(), 20);
    assert_eq!(issues(&many)[0], "Issue 20: Shop · Open");
    many.shows(more);
}

#[tokio::test]
async fn the_events_and_logs_of_real_sdks_are_linked() {
    for app in apps().into_iter().filter(|app| app.sdk.logs) {
        let captures = app.captures();
        let logs = items_of(&captures, Step::Logs).await;
        let batch = logs[0].json();
        let last = batch["items"][5]["timestamp"].as_f64().unwrap();
        let server = TestServer::start_when(last + 60.0).await;
        let (mut browser, _) = set_up(&server).await;
        let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
        for request in &captures {
            if matches!(request.step, Step::Event | Step::Logs) {
                assert_eq!(request.send(&sdk).await.status, 200, "{}", app.name);
            }
        }
        until_processed(&mut browser, &sdk, 99).await;
        let issue = browser.open("/projects/1/issues/1").await;
        let logs = issue.logs();
        // The application wrote them after the error, and the first five are closest to it.
        let messages: Vec<_> = logs.iter().map(|log| log.message.as_str()).collect();
        let expected = [
            "The price is missing",
            "The price is old",
            "Order 17 took 0.25 s",
            "The cache is cold",
            "Looking for the price",
        ];
        assert_eq!(messages, expected, "{}", app.name);
        let log = browser.open(&logs[0].link).await;
        assert_eq!(issues(&log).len(), 1, "{}", app.name);
    }
}

#[tokio::test]
async fn nothing_that_an_sdk_sends_becomes_a_part_of_these_pages() {
    let (_server, mut browser, shop, _) = start().await;
    let hostile = "</main></html><script>alert(1)</script>";
    shop.log(&[traced(TRACE, 1.0, hostile)]).await;
    shop.capture(&event_id(1), &event(TRACE, 2.0, hostile))
        .await;
    until_processed(&mut browser, &shop, 99).await;
    let issue = browser.open("/projects/1/issues/1").await;
    assert_eq!(issue.logs()[0].message, hostile);
    let log = browser.open(&issue.logs()[0].link).await;
    assert_eq!(issues(&log).len(), 1);
    for page in [issue, log] {
        assert_eq!(page.html.matches("<script").count(), 0);
        assert_eq!(page.html.matches("</main>").count(), 1);
        assert!(page.html.trim_end().ends_with("</html>"));
    }
}
