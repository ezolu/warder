//! The Patterns view of the Logs.

use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use serde_json::json;
use tokio::task::JoinHandle;

use crate::support::{
    browser::{Browser, Page},
    log_files::{make_endless, mend},
    people::set_up,
    sdk::{Sdk, create_project, log, log_with, made_from, open_until_it_shows, until_processed},
    server::TestServer,
    soon,
};

/// Each Log pattern as "Paid {order}: 3 Logs".
fn patterns(page: &Page) -> Vec<String> {
    assert_eq!(page.status, 200, "{}", page.html);
    let patterns = page.patterns().into_iter();
    patterns
        .map(|it| format!("{}: {}", it.template, it.logs))
        .collect()
}

const HOUR: f64 = 3600.0;

#[tokio::test]
async fn the_patterns_view_counts_what_the_list_finds_and_leads_to_it() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let shop = Sdk::new(&create_project(&mut browser, "Shop").await);
    let stock = Sdk::new(&create_project(&mut browser, "Stock").await);
    // It is 1 January, 03:30.
    server.clock.advance(Duration::from_secs(3 * 3600 + 1800));
    let paid = json!({ "sentry.message.template": "Paid {order}", "shop": "Leeds" });
    let late = json!({ "sentry.message.template": "Late <b> \"x\"", "shop": "Leeds" });
    shop.log(&[
        log_with(3.0 * HOUR + 60.0, "info", &paid),
        log_with(2.0 * HOUR + 2000.0, "error", &paid),
        // Before the last hour.
        log_with(2.0 * HOUR, "info", &paid),
        log_with(-20.0 * HOUR, "info", &paid),
        log_with(3.0 * HOUR, "warn", &late),
        log(3.0 * HOUR, "Paid without a template"),
    ])
    .await;
    stock.log(&[made_from(3.0 * HOUR, "Paid {order}")]).await;
    until_processed(&mut browser, &shop, 1).await;
    until_processed(&mut browser, &stock, 2).await;
    for (address, expected) in [
        (
            "/projects/1/logs",
            &["Paid {order}: 2 Logs", "Late <b> \"x\": 1 Log"][..],
        ),
        ("/logs", &["Paid {order}: 3 Logs", "Late <b> \"x\": 1 Log"]),
        (
            "/logs?range=24h",
            &["Paid {order}: 5 Logs", "Late <b> \"x\": 1 Log"],
        ),
        (
            "/projects/1/logs?range=24h&q=severity:info",
            &["Paid {order}: 3 Logs"],
        ),
        // These are counted by reading Logs.
        (
            "/logs?range=24h&q=shop:Leeds",
            &["Paid {order}: 4 Logs", "Late <b> \"x\": 1 Log"],
        ),
        (
            "/logs?range=24h&q=severity:warn+OR+shop:York",
            &["Late <b> \"x\": 1 Log"],
        ),
        (
            "/projects/1/logs?from=2030-01-01T02:00&until=2030-01-01T03:00&q=paid",
            &["Paid {order}: 2 Logs"],
        ),
        ("/logs?q=lost", &[]),
    ] {
        let list = browser.open(address).await;
        let view = browser.open(&list.link("Patterns").unwrap()).await;
        assert_eq!(patterns(&view), expected, "{address}");
        assert!(!view.html.contains("Counted back to"));
        for pattern in view.patterns() {
            let logs = browser.open(&pattern.link.unwrap()).await;
            let found = logs.logs().len().to_string();
            assert_eq!(found, pattern.logs.split(' ').next().unwrap(), "{address}");
            assert!(logs.address.starts_with(address.split('?').next().unwrap()));
        }
        // The way back, and another search, keep the rest.
        let back = browser.open(&view.link("List").unwrap()).await;
        assert_eq!(back.logs().len(), list.logs().len());
        assert_eq!(back.field("q").attributes, list.field("q").attributes);
        let searched = browser
            .submit(&view, "Search", &[("q", "severity:warn")])
            .await;
        assert!(searched.link("List").is_some());
        assert!(searched.logs().is_empty());
        let warnings = patterns(&searched);
        assert!(
            warnings.is_empty() || warnings == ["Late <b> \"x\": 1 Log"],
            "{warnings:?}"
        );
    }
}

#[tokio::test]
async fn those_with_the_most_logs_or_the_newest_come_first() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    server.clock.advance(Duration::from_secs(3 * 3600 + 1800));
    sdk.log(&[
        made_from(-20.2 * HOUR, "Loud"),
        made_from(-2.0 * HOUR, "Loud"),
        made_from(3.1 * HOUR, "Loud"),
        made_from(3.0 * HOUR, "New"),
        made_from(-1.0, "Before"),
        made_from(3.2 * HOUR, "Before"),
        made_from(-1.0, "Alike"),
        made_from(3.2 * HOUR, "Alike"),
        log(1.0, "None"),
    ])
    .await;
    until_processed(&mut browser, &sdk, 1).await;
    let loud = "Loud: 3 Logs, Since 31 Dec 2029, 03:00 UTC";
    let alike = "Alike: 2 Logs, Since 31 Dec 2029, 23:00 UTC";
    let before = "Before: 2 Logs, Since 31 Dec 2029, 23:00 UTC";
    let new = "New: 1 Log, Since 1 Jan 2030, 03:00 UTC";
    // From the hourly counts with a part of an hour, and from all Logs.
    for query in ["", "&q=NOT+lost"] {
        let address = format!("/projects/1/logs?range=24h&view=patterns{query}");
        let all = |page: &Page| -> Vec<String> {
            let patterns = page.patterns().into_iter();
            patterns
                .map(|it| format!("{}: {}, {}", it.template, it.logs, it.since))
                .collect()
        };
        let loudest = browser.open(&address).await;
        assert_eq!(all(&loudest), [loud, alike, before, new], "{query}");
        loudest.shows("1 Log without a Log pattern.");
        let newest = browser.open(&loudest.link("Newest").unwrap()).await;
        assert_eq!(all(&newest), [new, alike, before, loud], "{query}");
        // Another range and other dates keep the view and its order.
        let shorter = browser.open(&newest.link("7 days").unwrap()).await;
        assert_eq!(all(&shorter), all(&newest));
        let dates = [("from", "2030-01-01T00:00"), ("until", "2030-01-01T04:00")];
        let dates = browser.submit(&newest, "Use these dates", &dates).await;
        // All have one Log there, in the same hour.
        let templates = dates.patterns().into_iter().map(|it| it.template);
        let templates: Vec<_> = templates.collect();
        assert_eq!(templates, ["Alike", "Before", "Loud", "New"]);
        let loudest = browser.open(&shorter.link("Most Logs").unwrap()).await;
        assert_eq!(all(&loudest)[0], loud);
    }
    for wrong in ["view=other", "view=patterns&order=other"] {
        let page = browser.open(&format!("/logs?{wrong}")).await;
        assert_eq!(page.status, 404);
    }
    let mistake = browser.open("/logs?view=patterns&q=(").await;
    assert_eq!(mistake.status, 422);
    let corrected = browser
        .submit(&mistake, "Search", &[("q", "severity:info")])
        .await;
    assert_eq!(corrected.patterns()[0].template, "Alike");
}

#[tokio::test]
async fn log_patterns_after_the_first_1000_are_one_row_without_a_link() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    server.clock.advance(Duration::from_secs(3 * 3600));
    for numbers in [1..501, 501..1004, 1000..1004] {
        let logs = numbers.map(|it| made_from(HOUR, &format!("Pattern {it}.")));
        sdk.log(&logs.collect::<Vec<_>>()).await;
    }
    until_processed(&mut browser, &sdk, 1).await;
    for (query, others) in [
        // The hourly counts keep the first that came.
        ("", "6 Logs"),
        // All are known here, and those with the fewest Logs are left out.
        ("&q=paid", "3 Logs"),
    ] {
        let address = format!("/logs?range=24h&view=patterns{query}");
        let page = browser.open(&address).await;
        let rows = patterns(&page);
        assert_eq!(rows.len(), 1001, "{query}");
        assert_eq!(rows[0], "Pattern 1000.: 2 Logs");
        assert_eq!(rows[1000], format!("Other patterns: {others}"), "{query}");
        assert_eq!(page.patterns()[1000].link, None);
        assert!(!page.html.contains("without a Log pattern"));
    }
}

const YESTERDAY: &str = "p1-d2029-12-31.sqlite3";
const MONTH: &str = "/projects/1/logs?range=30d&view=patterns";

/// Starts a server at 05:30 whose Logs of yesterday take forever to read. One of the Log pattern "Old" is
/// there, and two of "New" are from today.
async fn start_with_endless_logs() -> (TestServer, Browser, Sdk) {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    server.clock.advance(Duration::from_secs(5 * 3600 + 1800));
    sdk.log(&[
        made_from(5.0 * HOUR, "New"),
        made_from(60.0, "New"),
        made_from(-18.4 * HOUR, "New"),
        made_from(-18.4 * HOUR, "Old"),
    ])
    .await;
    until_processed(&mut browser, &sdk, 1).await;
    make_endless(&server, YESTERDAY);
    (server, browser, sdk)
}

/// Opens `address` in a browser of its own.
fn start_opening(browser: &Browser, address: &str) -> JoinHandle<Page> {
    let (mut browser, address) = (browser.clone(), address.to_owned());
    tokio::spawn(async move { browser.open(&address).await })
}

/// Waits until the server waits for exactly these times. A count that runs ends a second after it started, and
/// one that waits gives up after ten.
async fn until_due(server: &TestServer, expected: &[Timestamp]) {
    let wait = async {
        while server.clock.deadlines() != expected {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let waited = tokio::time::timeout(Duration::from_secs(20), wait).await;
    let due = server.clock.deadlines();
    assert!(waited.is_ok(), "{due:?} and not {expected:?}");
}

async fn leave(opening: JoinHandle<Page>) {
    opening.abort();
    assert!(opening.await.is_err_and(|error| error.is_cancelled()));
}

/// Any search but for severities has to read each Log.
fn filtered(address: &str) -> String {
    format!("{address}&q=NOT+lost")
}

#[tokio::test]
async fn a_count_ends_after_a_second_and_is_exact_for_the_time_it_covers() {
    let (server, mut browser, _) = start_with_endless_logs().await;
    for (address, back_to) in [
        // Of whole hours, only the part of one at the start has to be read.
        (
            "/logs?range=24h&view=patterns".to_owned(),
            "31 Dec 2029, 06:00:00 UTC",
        ),
        (filtered(MONTH), "1 Jan 2030, 00:00:00 UTC"),
    ] {
        let opening = start_opening(&browser, &address);
        until_due(
            &server,
            &[server.clock.now() + SignedDuration::from_secs(1)],
        )
        .await;
        // Whatever can be counted has been by then.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!opening.is_finished());
        server.clock.advance(Duration::from_secs(1));
        let page = soon(opening).await.unwrap();
        assert_eq!(patterns(&page), ["New: 2 Logs"], "{address}");
        page.shows(&format!(
            "Counted back to {back_to}. Older Logs are not counted."
        ));
    }
    // The hourly counts know them all.
    let page = browser.open(MONTH).await;
    assert_eq!(patterns(&page), ["New: 3 Logs", "Old: 1 Log"]);
    mend(&server, YESTERDAY);
    let page = browser.open(&filtered(MONTH)).await;
    assert_eq!(patterns(&page), ["New: 3 Logs", "Old: 1 Log"]);
    assert!(!page.html.contains("Counted back to"));
}

#[tokio::test]
async fn one_count_runs_at_a_time_and_whoever_leaves_gives_up_their_turn() {
    let (server, mut browser, _) = start_with_endless_logs().await;
    let address = filtered(MONTH);
    let start = server.clock.now();
    let after = |seconds| start + SignedDuration::from_secs(seconds);
    let first = start_opening(&browser, &address);
    until_due(&server, &[after(1)]).await;
    let second = start_opening(&browser, &address);
    until_due(&server, &[after(1), after(10)]).await;
    let third = start_opening(&browser, &address);
    until_due(&server, &[after(1), after(10), after(10)]).await;
    let fourth = start_opening(&browser, &address);
    until_due(&server, &[after(1), after(10), after(10), after(10)]).await;

    // Whatever the first can count has been by then. The next one has a whole second, too.
    tokio::time::sleep(Duration::from_millis(300)).await;
    server.clock.advance(Duration::from_secs(1));
    assert_eq!(patterns(&soon(first).await.unwrap()), ["New: 2 Logs"]);
    until_due(&server, &[after(2), after(10), after(10)]).await;
    // One leaves while it waits, and then the one that counts. Time stands still.
    leave(third).await;
    until_due(&server, &[after(2), after(10)]).await;
    leave(second).await;
    until_due(&server, &[after(2)]).await;
    assert!(!fourth.is_finished());
    leave(fourth).await;
    until_due(&server, &[]).await;
    mend(&server, YESTERDAY);
    let page = soon(browser.open(&address)).await;
    assert_eq!(patterns(&page), ["New: 3 Logs", "Old: 1 Log"]);
}

#[tokio::test]
async fn nobody_waits_longer_than_ten_seconds_for_their_turn() {
    let (server, mut browser, _) = start_with_endless_logs().await;
    let address = filtered(MONTH);
    let start = server.clock.now();
    let after = |milliseconds| start + SignedDuration::from_millis(milliseconds);
    let mut counts = vec![start_opening(&browser, &address)];
    until_due(&server, &[after(1000)]).await;
    server.clock.advance(Duration::from_millis(500));
    for waiting in 1..=11 {
        counts.push(start_opening(&browser, &address));
        let mut due = vec![after(1000)];
        due.extend(vec![after(10_500); waiting]);
        until_due(&server, &due).await;
    }
    let last = counts.pop().unwrap();
    server.clock.advance(Duration::from_millis(500));
    for second in 2..=11 {
        // The time of the last to get a turn ends after the others have given up.
        let mut due = vec![after(10_500); 12 - second];
        due.push(after(second as i64 * 1000));
        due.sort();
        until_due(&server, &due).await;
        if second < 11 {
            server.clock.advance(Duration::from_secs(1));
        }
    }
    assert!(!last.is_finished());
    server.clock.advance(Duration::from_millis(500));
    let gave_up = soon(last).await.unwrap();
    gave_up.shows("Others are counting Log patterns");
    server.clock.advance(Duration::from_millis(500));
    for count in counts {
        // Each had its turn, however little it read before the test moved the time.
        soon(count).await.unwrap().shows("Counted back to");
    }
    mend(&server, YESTERDAY);
    let again = browser.open(&gave_up.link("Try again").unwrap()).await;
    assert_eq!(patterns(&again), ["New: 3 Logs", "Old: 1 Log"]);
}

#[tokio::test]
async fn data_is_taken_processed_and_shown_while_log_patterns_are_counted() {
    let (server, mut browser, sdk) = start_with_endless_logs().await;
    let mut counts = Vec::new();
    for _ in 0..6 {
        counts.push(start_opening(&browser, &filtered(MONTH)));
        let due = async {
            while server.clock.deadlines().len() < counts.len() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        soon(due).await;
    }
    sdk.log(&[log(5.1 * HOUR, "Meanwhile")]).await;
    until_processed(&mut browser, &sdk, 2).await;
    open_until_it_shows(&mut browser, "/projects/1/logs", "Meanwhile").await;
    create_project(&mut browser, "Stock").await;
    for count in counts {
        assert!(!count.is_finished());
        leave(count).await;
    }
}
