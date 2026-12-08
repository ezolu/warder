//! Mutes: forever, until a time and until a volume, and how each ends.

use std::{fs, time::Duration};

use rusqlite::Connection;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::support::{
    browser::{Browser, Page},
    sdk::{envelope, event_id, open_until_it_shows},
    server::{Stopped, TestServer},
    shop::{ISSUE, Shop, history, state},
    soon,
};

const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(60 * 60);

impl Shop {
    /// Mutes the Issue at `address` until then, in UTC.
    async fn mute_until(&mut self, address: &str, until: &str) -> Page {
        let page = self.see(address).await;
        let fields = [("until", until)];
        let muted = self.browser.submit(&page, "Mute until then", &fields).await;
        assert_eq!((muted.status, &state(&muted)[..]), (200, "Muted"));
        muted
    }

    /// Mutes the first Issue until so many Events arrive within an hour.
    async fn mute_until_volume(&mut self, events: &str) -> Page {
        let page = self.see(ISSUE).await;
        let fields = [("events", events), ("within", "3600")];
        let button = "Mute until that many";
        let muted = self.browser.submit(&page, button, &fields).await;
        assert_eq!((muted.status, &state(&muted)[..]), (200, "Muted"));
        muted
    }
}

/// Waits until the server sleeps until exactly these times of 1 January.
async fn until_it_waits_for(server: &TestServer, times: &[&str]) {
    let times = times.iter().map(|time| format!("2030-01-01T{time}Z"));
    let times: Vec<jiff::Timestamp> = times.map(|time| time.parse().unwrap()).collect();
    let is_so = async {
        while server.clock.deadlines() != times {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    soon(is_so).await;
}

async fn until_open(browser: &mut Browser, address: &str) -> Page {
    open_until_it_shows(browser, address, "class=\"issue-state\">Open<").await
}

/// Changes one of the server's databases behind its back.
fn change(server: &TestServer, database: &str, sql: &str) {
    let database = Connection::open(server.data_dir().join(database)).unwrap();
    database.busy_timeout(Duration::from_secs(5)).unwrap();
    database.execute_batch(sql).unwrap();
}

#[tokio::test]
async fn a_muted_issue_takes_events_and_stays_muted_until_someone_ends_that() {
    let mut shop = Shop::open().await;
    shop.send("It broke", "1.0.0").await;
    shop.send("Another", "1.0.0").await;
    let muted = shop.press("Mute forever").await;
    assert_eq!(state(&muted), "Muted");
    assert_eq!(
        history(&muted),
        ["Muted forever by Amira Khan", "New Issue"]
    );
    assert!(!muted.offers("Mute forever") && !muted.offers("Open again"));

    for release in ["", "1.0.0", "2.0.0"] {
        shop.send("It broke", release).await;
    }
    let issue = shop.see(ISSUE).await;
    assert_eq!(state(&issue), "Muted");
    issue.shows("<b>4 Events</b>");
    assert_eq!(history(&issue), history(&muted));
    for list in ["/issues", "/projects/1/issues"] {
        let muted = shop.browser.open(&format!("{list}?state=muted")).await;
        let listed: Vec<_> = muted.issues().into_iter().collect();
        assert_eq!(listed.len(), 1, "{list}");
        assert_eq!(
            (&listed[0].title[..], &listed[0].events[..]),
            ("It broke", "4 Events")
        );
        let open = shop.browser.open(list).await.issues();
        assert!(open.iter().all(|issue| issue.title != "It broke"), "{list}");
    }

    let opened = shop.press("End Mute").await;
    assert_eq!(state(&opened), "Open");
    let expected = [
        "Mute ended by Amira Khan",
        "Muted forever by Amira Khan",
        "New Issue",
    ];
    assert_eq!(history(&opened), expected);
}

#[tokio::test]
async fn resolving_a_muted_issue_ends_its_mute_and_the_history_says_so() {
    let mut shop = Shop::open().await;
    shop.send("It broke", "1.0.0").await;
    for (button, resolved, now) in [
        ("Resolve now", "Resolved", "Resolved"),
        ("Resolve in this Release", "Resolved", "Resolved"),
        (
            "Resolve in next Release",
            "Set to be resolved in the next Release",
            "Open",
        ),
    ] {
        let muted = shop.press("Mute forever").await;
        let fix = [("fixed_in", "1")];
        let done = shop.browser.submit(&muted, button, &fix).await;
        assert_eq!(state(&done), now, "{button}");
        let expected = [
            format!("{resolved} by Amira Khan"),
            "Mute ended by Amira Khan".to_owned(),
            "Muted forever by Amira Khan".to_owned(),
        ];
        assert_eq!(history(&done)[..3], expected);
        let said = done.section("History").unwrap();
        assert!(said.contains("The Issue was resolved"), "{said}");
    }
    // A Mute takes the place of what it was resolved in.
    let muted = shop.press("Mute forever").await;
    assert_eq!(state(&muted), "Muted");
    shop.send("It broke", "2.0.0").await;
    assert_eq!(state(&shop.see(ISSUE).await), "Muted");
}

#[tokio::test]
async fn a_mute_until_a_time_ends_then_although_nothing_arrives() {
    const ANOTHER: &str = "/projects/1/issues/2";
    let mut shop = Shop::open().await;
    shop.send("It broke", "").await;
    shop.send("Another", "").await;
    let muted = shop.mute_until(ISSUE, "2030-01-01T06:00").await;
    muted.shows("It is muted until 1 Jan 2030, 06:00 UTC.");
    let set = "Muted until 1 Jan 2030, 06:00 UTC by Amira Khan";
    assert_eq!(history(&muted), [set, "New Issue"]);
    until_it_waits_for(&shop.server, &["06:00:00"]).await;
    // There is one timer, for the first of them.
    shop.mute_until(ANOTHER, "2030-01-01T03:00").await;
    until_it_waits_for(&shop.server, &["03:00:00"]).await;

    shop.server.clock.advance(3 * HOUR);
    until_open(&mut shop.browser, ANOTHER).await;
    until_it_waits_for(&shop.server, &["06:00:00"]).await;
    shop.server
        .clock
        .advance(3 * HOUR - Duration::from_millis(1));
    shop.send("It broke", "").await;
    assert_eq!(state(&shop.see(ISSUE).await), "Muted");
    shop.server.clock.advance(Duration::from_millis(1));
    let opened = until_open(&mut shop.browser, ISSUE).await;
    assert_eq!(history(&opened), ["Mute ended", set, "New Issue"]);
    let said = opened.section("History").unwrap();
    assert!(
        said.contains("1 Jan 2030, 06:00 UTC · Its time had come"),
        "{said}"
    );
    until_it_waits_for(&shop.server, &[]).await;
}

#[tokio::test]
async fn nothing_waits_for_a_mute_that_was_ended_or_changed() {
    let mut shop = Shop::open().await;
    shop.send("It broke", "").await;
    for button in ["End Mute", "Resolve now", "Mute forever"] {
        shop.mute_until(ISSUE, "2030-01-01T06:00").await;
        until_it_waits_for(&shop.server, &["06:00:00"]).await;
        shop.mute_until(ISSUE, "2030-01-01T07:00").await;
        until_it_waits_for(&shop.server, &["07:00:00"]).await;
        shop.press(button).await;
        until_it_waits_for(&shop.server, &[]).await;
    }
    let before = history(&shop.see(ISSUE).await);
    shop.server.clock.advance(8 * HOUR);
    let after = shop.see(ISSUE).await;
    assert_eq!((state(&after), history(&after)), ("Muted".into(), before));
}

#[tokio::test]
async fn a_mute_until_a_time_ends_after_a_restart_and_if_the_time_came_before_it() {
    let mut shop = Shop::open().await;
    shop.send("It broke", "").await;
    shop.mute_until(ISSUE, "2030-01-01T02:00").await;
    let mut shop = shop.restart(|_| {}).await;
    assert_eq!(state(&shop.browser.open(ISSUE).await), "Muted");
    until_it_waits_for(&shop.server, &["02:00:00"]).await;
    shop.server.clock.advance(2 * HOUR);
    until_open(&mut shop.browser, ISSUE).await;

    shop.mute_until(ISSUE, "2030-01-01T04:00").await;
    let mut shop = shop
        .restart(|stopped| stopped.clock.advance(3 * HOUR))
        .await;
    let opened = until_open(&mut shop.browser, ISSUE).await;
    assert_eq!(history(&opened)[0], "Mute ended");
    let said = opened.section("History").unwrap();
    assert!(
        said.contains("1 Jan 2030, 04:00 UTC · Its time had come"),
        "{said}"
    );
    until_it_waits_for(&shop.server, &[]).await;
}

#[tokio::test]
async fn a_mute_that_could_not_be_ended_is_tried_again() {
    let mut shop = Shop::open().await;
    shop.send("It broke", "").await;
    shop.mute_until(ISSUE, "2030-01-01T01:00").await;
    let refuse = "CREATE TRIGGER refuse BEFORE INSERT ON issue_history
        BEGIN SELECT raise(ABORT, 'refused by the test'); END";
    change(&shop.server, "warder.sqlite3", refuse);
    until_it_waits_for(&shop.server, &["01:00:00"]).await;
    shop.server.clock.advance(HOUR);
    until_it_waits_for(&shop.server, &["01:00:10"]).await;
    assert_eq!(state(&shop.browser.open(ISSUE).await), "Muted");
    change(&shop.server, "warder.sqlite3", "DROP TRIGGER refuse");
    shop.server.clock.advance(Duration::from_secs(10));
    let opened = until_open(&mut shop.browser, ISSUE).await;
    assert_eq!(history(&opened).len(), 3);
}

#[tokio::test]
async fn a_mute_until_a_volume_ends_when_so_many_events_arrive_within_its_time() {
    let mut shop = Shop::open().await;
    // These do not count, and neither do those of another Issue.
    for title in ["It broke", "It broke", "It broke", "Another"] {
        shop.send(title, "").await;
    }
    let muted = shop.mute_until_volume("3").await;
    muted.shows("It is muted until 3 Events arrive within 1 hour.");
    let set = "Muted until 3 Events arrive within 1 hour by Amira Khan";
    assert_eq!(history(&muted), [set, "New Issue"]);
    for _ in 0..2 {
        shop.send("It broke", "").await;
        shop.send("Another", "").await;
    }
    assert_eq!(state(&shop.see(ISSUE).await), "Muted");
    // They are too long ago by now.
    shop.server.clock.advance(HOUR);
    shop.send("It broke", "").await;
    assert_eq!(state(&shop.see(ISSUE).await), "Muted");
    shop.server.clock.advance(MINUTE);
    // When an Event happened does not matter, only when it arrived.
    let event = json!({
        "message": "It broke", "fingerprint": ["It broke"], "timestamp": "2029-12-01T00:00:00Z",
    });
    shop.sdk.capture(&event_id(501), &event).await;
    assert_eq!(state(&shop.see(ISSUE).await), "Muted");
    shop.server.clock.advance(58 * MINUTE);
    shop.sdk.capture(&event_id(502), &event).await;
    shop.sdk.capture(&event_id(503), &event).await;
    let opened = shop.see(ISSUE).await;
    assert_eq!(state(&opened), "Open");
    assert_eq!(history(&opened), ["Mute ended", set, "New Issue"]);
    let said = opened.section("History").unwrap();
    assert!(said.contains("3 Events arrived within 1 hour"), "{said}");
    let last = format!("{ISSUE}/events/{}", event_id(502));
    assert_eq!(opened.link("Its Event").unwrap(), last);
    opened.shows("<b>9 Events</b>");

    // The next Mute starts to count anew.
    shop.mute_until_volume("2").await;
    shop.send("It broke", "").await;
    assert_eq!(state(&shop.see(ISSUE).await), "Muted");
    shop.send("It broke", "").await;
    assert_eq!(state(&shop.see(ISSUE).await), "Open");
}

#[tokio::test]
async fn the_same_mute_again_goes_on_counting_and_another_one_starts_anew() {
    let mut shop = Shop::open().await;
    shop.send("It broke", "").await;
    let first = shop.mute_until_volume("2").await;
    shop.send("It broke", "").await;
    let again = shop.mute_until_volume("2").await;
    assert_eq!(history(&again), history(&first));
    shop.send("It broke", "").await;
    assert_eq!(state(&shop.see(ISSUE).await), "Open");

    shop.mute_until_volume("2").await;
    shop.send("It broke", "").await;
    let other = shop.mute_until_volume("3").await;
    // It was muted all the time.
    let set =
        [3, 2].map(|it| format!("Muted until {it} Events arrive within 1 hour by Amira Khan"));
    assert_eq!(history(&other)[..2], set);
    shop.send("It broke", "").await;
    shop.send("It broke", "").await;
    assert_eq!(state(&shop.see(ISSUE).await), "Muted");
    shop.send("It broke", "").await;
    assert_eq!(state(&shop.see(ISSUE).await), "Open");
}

#[tokio::test]
async fn an_event_that_is_sent_again_does_not_count_for_a_mute() {
    let mut shop = Shop::open().await;
    shop.send("It broke", "").await;
    shop.mute_until_volume("2").await;
    let event = json!({ "message": "It broke", "fingerprint": ["It broke"] });
    for id in [1, 500, 500, 500] {
        shop.sdk.capture(&event_id(id), &event).await;
    }
    assert_eq!(state(&shop.see(ISSUE).await), "Muted");
    shop.sdk.capture(&event_id(500), &event).await;
    assert_eq!(state(&shop.see(ISSUE).await), "Muted");
    shop.sdk.capture(&event_id(501), &event).await;
    assert_eq!(state(&shop.see(ISSUE).await), "Open");
}

/// Time stands still, so that they arrived in the same moment in which the Issue is muted.
#[tokio::test]
async fn events_that_wait_in_the_backlog_do_not_count_for_a_mute() {
    let mut shop = Shop::open().await;
    shop.send("It broke", "").await;
    let seen = shop.see(ISSUE).await;
    let refuse = "CREATE TRIGGER refuse BEFORE INSERT ON events
        BEGIN SELECT raise(ABORT, 'refused by the test'); END";
    change(&shop.server, "warder.sqlite3", refuse);
    for _ in 0..3 {
        shop.send("It broke", "").await;
    }
    // The first of them failed, so the others wait with it.
    soon(shop.server.clock.next_deadline()).await;
    let fields = [("events", "2"), ("within", "3600")];
    let button = "Mute until that many";
    let muted = shop.browser.submit(&seen, button, &fields).await;
    muted.shows("<b>1 Event</b>");
    change(&shop.server, "warder.sqlite3", "DROP TRIGGER refuse");
    shop.server.clock.advance(Duration::from_secs(1));
    shop.send("It broke", "").await;
    let issue = shop.see(ISSUE).await;
    issue.shows("<b>5 Events</b>");
    assert_eq!(state(&issue), "Muted");
    shop.send("It broke", "").await;
    assert_eq!(state(&shop.see(ISSUE).await), "Open");
}

#[tokio::test]
async fn an_event_that_began_to_arrive_before_a_mute_does_not_count() {
    let mut shop = Shop::open().await;
    shop.send("It broke", "").await;
    shop.see(ISSUE).await;
    let event = json!({ "message": "It broke", "fingerprint": ["It broke"] });
    let body = envelope(&event_id(500), &event);
    // A request that is stalled has ten bytes to come.
    let (start, rest) = body.split_at(body.len() - 10);
    let mut slow = shop.sdk.stall("identity", start.as_bytes()).await;
    // Its time is up 30 seconds after it began.
    soon(shop.server.clock.next_deadline()).await;
    shop.server.clock.advance(Duration::from_secs(1));
    shop.mute_until_volume("1").await;
    slow.write_all(rest.as_bytes()).await.unwrap();
    let mut answer = [0; 12];
    soon(slow.read_exact(&mut answer)).await.unwrap();
    assert_eq!(&answer, b"HTTP/1.1 200");
    let issue = shop.see(ISSUE).await;
    issue.shows("<b>2 Events</b>");
    assert_eq!(state(&issue), "Muted");
    shop.send("It broke", "").await;
    let opened = shop.see(ISSUE).await;
    let said = opened.section("History").unwrap();
    assert!(said.contains("1 Event arrived within 1 hour"), "{said}");
}

/// The Backlog does not commit together with the main database.
#[tokio::test]
async fn an_event_that_is_processed_again_counts_once_for_a_mute() {
    let mut shop = Shop::open().await;
    shop.send("It broke", "").await;
    shop.mute_until_volume("2").await;
    let refuse = "CREATE TRIGGER held BEFORE DELETE ON envelopes
        BEGIN SELECT raise(ABORT, 'refused by the test'); END";
    change(&shop.server, "backlog.sqlite3", refuse);
    shop.send("It broke", "").await;
    open_until_it_shows(&mut shop.browser, ISSUE, "<b>2 Events</b>").await;
    for _ in 0..3 {
        soon(shop.server.clock.next_deadline()).await;
        shop.server.clock.advance(Duration::from_secs(10));
    }
    let mut shop = shop.restart(|_| {}).await;
    soon(shop.server.clock.next_deadline()).await;
    change(&shop.server, "backlog.sqlite3", "DROP TRIGGER held");
    shop.server.clock.advance(Duration::from_secs(10));
    assert_eq!(state(&shop.see(ISSUE).await), "Muted");
    shop.send("It broke", "").await;
    let opened = shop.see(ISSUE).await;
    assert_eq!(state(&opened), "Open");
    opened.shows("<b>3 Events</b>");
}

#[tokio::test]
async fn a_mute_until_a_volume_goes_on_without_its_events_and_with_a_new_backlog() {
    let mut shop = Shop::open().await;
    shop.send("It broke", "").await;
    shop.mute_until_volume("3").await;
    shop.send("It broke", "").await;
    shop.see(ISSUE).await;
    // Nothing deletes them yet.
    change(&shop.server, "warder.sqlite3", "DELETE FROM events");
    shop.server.clock.advance(MINUTE);
    shop.send("It broke", "").await;
    assert_eq!(state(&shop.see(ISSUE).await), "Muted");
    let remove = |stopped: &Stopped| {
        fs::remove_file(stopped.data_dir().join("backlog.sqlite3")).unwrap();
    };
    let mut shop = shop.restart(remove).await;
    assert_eq!(state(&shop.see(ISSUE).await), "Muted");
    shop.send("It broke", "").await;
    assert_eq!(state(&shop.see(ISSUE).await), "Open");
}

#[tokio::test]
async fn a_mute_that_cannot_be_is_refused_with_what_was_typed() {
    let mut shop = Shop::open().await;
    shop.send("It broke", "").await;
    let issue = shop.see(ISSUE).await;
    let preview = shop.browser.open("/issues?q=broke&preview=1").await;
    let until = "Enter a date and a time that are still to come.";
    let events = "Enter a whole number from 1 to 1,000,000.";
    for (button, name, problem, wrong) in [
        (
            "Mute until then",
            "until",
            until,
            ["", "never", "2029-12-31T23:59", "2030-01-01T00:00"],
        ),
        (
            "Mute until that many",
            "events",
            events,
            ["", "many", "0", "1000001"],
        ),
    ] {
        for wrong in wrong {
            for page in [&issue, &preview] {
                let fields = [(name, wrong), ("within", "3600")];
                let refused = shop.browser.submit(page, button, &fields).await;
                assert_eq!(refused.status, 422, "{name}: {wrong:?}");
                for shown in [problem, "<details class=\"inline\" open>"] {
                    assert!(refused.html.contains(shown), "{}", refused.html);
                }
                assert_eq!(refused.field(name).attributes["value"], wrong);
                // It can be put right from there.
                assert!(refused.offers(button));
            }
        }
    }
    let nonsense = [("events", "5"), ("within", "61")];
    let button = "Mute until that many";
    let refused = shop.browser.submit(&issue, button, &nonsense).await;
    assert_eq!(refused.status, 404);
    assert_eq!(history(&shop.see(ISSUE).await), ["New Issue"]);

    // From the preview, one stays beside the list. Whoever saw the Issue before is told.
    let muted = shop.browser.submit(&preview, "Mute forever", &[]).await;
    assert_eq!(muted.address, "/issues?q=broke&preview=1#issue-1");
    assert!(muted.offers("End Mute"));
    for button in ["Mute forever", "Mute until then", button] {
        let within = [("within", "3600")];
        let stale = shop.browser.submit(&issue, button, &within).await;
        assert_eq!(stale.status, 409, "{button}");
    }
}
