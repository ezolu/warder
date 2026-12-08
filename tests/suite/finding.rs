//! How people find an Issue: the two lists, the search and the pages.

use std::time::Duration;

use rusqlite::Connection;
use serde_json::{Value, json};
use url::form_urlencoded;

use crate::support::{
    browser::{Browser, Page},
    people::set_up,
    sdk::{Sdk, create_project, event_id, open_until_it_shows, until_processed},
    server::TestServer,
};

/// An Event with a message that is also its Issue, at so many minutes before the server's start.
fn event(issue: &str, minutes: i64) -> Value {
    let at = 1_893_456_000 - minutes * 60;
    json!({ "message": issue, "fingerprint": [issue], "timestamp": at })
}

fn titles(page: &Page) -> Vec<String> {
    page.issues().into_iter().map(|issue| issue.title).collect()
}

/// The address of `page` with these fields.
fn address(page: &str, fields: &[(&str, &str)]) -> String {
    let mut query = form_urlencoded::Serializer::new(String::new());
    query.extend_pairs(fields);
    format!("{page}?{}", query.finish())
}

/// The titles on this page and all that follow it, each with a full page before it.
async fn rest_of_list(browser: &mut Browser, first: Page) -> Vec<String> {
    let mut page = first;
    let mut all = titles(&page);
    while let Some(older) = page.link("Older Issues") {
        assert_eq!(page.issues().len(), 50, "{}", page.address);
        page = browser.open(&older).await;
        assert!(!page.issues().is_empty(), "{}", page.address);
        all.extend(titles(&page));
    }
    all
}

fn change(server: &TestServer, sql: &str) {
    let main = Connection::open(server.data_dir().join("warder.sqlite3")).unwrap();
    main.busy_timeout(Duration::from_secs(20)).unwrap();
    main.execute_batch(sql).unwrap();
}

#[tokio::test]
async fn both_lists_show_what_each_issue_is_whose_it_is_and_how_often_and_when_it_came() {
    let server = TestServer::start().await;
    let (mut browser, dashboard) = set_up(&server).await;
    let all = dashboard.link_in_rail("All Issues").unwrap();
    browser.open(&all).await.shows("No Issues yet");
    let shop = Sdk::new(&create_project(&mut browser, "Shop <1>").await);
    let till = Sdk::new(&create_project(&mut browser, "Till").await);
    // Hours are those of the clock. The first is too long ago for the sparkline, which has 24 of them.
    for (number, minutes) in [25 * 60, 180, 61, 60, 1].into_iter().enumerate() {
        shop.capture(&event_id(number), &event("Not paid", minutes))
            .await;
    }
    till.capture(&event_id(1), &event("Drawer stuck", 2)).await;
    until_processed(&mut browser, &shop, 100).await;
    until_processed(&mut browser, &till, 100).await;

    let of_all = browser.open(&all).await;
    let of_shop = browser.open("/projects/1/issues").await;
    let of_till = browser.open("/projects/2/issues").await;
    of_all.shows("<h1>All Issues</h1>");
    assert_eq!(
        titles(&of_all),
        ["Marker 100.", "Marker 100.", "Not paid", "Drawer stuck"]
    );
    assert_eq!(titles(&of_shop), ["Marker 100.", "Not paid"]);
    assert_eq!(titles(&of_till), ["Marker 100.", "Drawer stuck"]);
    for (page, link) in [
        (&of_all, "/issues?preview=1#issue-1"),
        (&of_shop, "/projects/1/issues?preview=1#issue-1"),
    ] {
        let issues = page.issues();
        let issue = issues.iter().find(|it| it.title == "Not paid").unwrap();
        assert_eq!(issue.link, link);
        assert_eq!(issue.project, "Shop <1>");
        assert_eq!(issue.events, "5 Events");
        assert_eq!(issue.first_seen, "30 Dec 2029, 23:00 UTC");
        assert_eq!(issue.last_seen, "31 Dec 2029, 23:59 UTC");
        // The last bar is the hour from 23:00. The highest is 100.
        let mut hours = vec![0; 24];
        (hours[21], hours[22], hours[23]) = (50, 50, 100);
        assert_eq!(issue.hours, hours);
        assert_eq!(
            issue.described,
            "Events in each of 24 hours, up to 31 Dec 2029, 23:59 UTC: 4 in all, at most 2 in an hour"
        );
    }
}

#[tokio::test]
async fn a_sparkline_moves_on_with_the_latest_event_and_takes_late_ones() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    // At first the latest hour is that of 19:00 two days before. Then Events come from an
    // hour before it, from 24 hours before it, from 22 hours later, and from long after.
    let steps: [(i64, &[(usize, u32)]); 5] = [
        (2 * 1440 + 300, &[(23, 100)]),
        (2 * 1440 + 360, &[(22, 100), (23, 100)]),
        (2 * 1440 + 360 + 23 * 60, &[(22, 100), (23, 100)]),
        (2 * 1440 + 300 - 22 * 60, &[(0, 100), (1, 100), (23, 100)]),
        (0, &[(23, 100)]),
    ];
    for (number, (minutes, expected)) in steps.into_iter().enumerate() {
        sdk.capture(&event_id(number), &event("Not paid", minutes))
            .await;
        let count = format!("<b>{} Event", number + 1);
        let page = open_until_it_shows(&mut browser, "/projects/1/issues", &count).await;
        let mut hours = vec![0; 24];
        for (hour, height) in expected {
            hours[*hour] = *height;
        }
        assert_eq!(page.issues()[0].hours, hours, "after {number}");
    }
    server.clock.advance(Duration::from_secs(48 * 60 * 60));
    let page = browser.open("/issues").await;
    assert_eq!(page.issues()[0].hours[23], 100);
}

/// The fields of a search, and the titles of the Issues that it finds.
type Case = (
    &'static [(&'static str, &'static str)],
    &'static [&'static str],
);

#[tokio::test]
async fn a_search_finds_text_and_tags_that_one_event_has_together() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    let other = Sdk::new(&create_project(&mut browser, "Till").await);
    let events = [
        json!({
            "fingerprint": ["1"], "message": "One: the Café is closed",
            "environment": "production", "release": "shop@1", "tags": { "region": "eu", "a key": "a \"b\"" },
        }),
        // Of the same Issue, so that it has all of these values, but no Event does.
        json!({
            "fingerprint": ["1"], "message": "Nothing left to pay",
            "environment": "staging", "release": "shop@2", "tags": { "region": "west europe", "time": "12:30" },
        }),
        json!({
            "fingerprint": ["2"], "transaction": "/cart/{id}", "environment": "production", "release": "shop@2",
            "exception": { "values": [
                { "type": "SocketError", "value": "reset by peer" },
                { "type": "App\\PaymentError", "value": "card was declined", "stacktrace": { "frames": [
                    { "in_app": true, "module": "shop.till", "function": "charge" },
                    { "in_app": false, "module": "requests", "function": "send" },
                ] } },
            ] },
        }),
        json!({ "fingerprint": ["3"], "message": "Three: \0 declined card", "tags": { "region": "EU" } }),
    ];
    for (number, mut event) in events.into_iter().enumerate() {
        event["timestamp"] = format!("2029-12-31T12:0{number}:00Z").into();
        sdk.capture(&event_id(number), &event).await;
    }
    let of_other = json!({ "message": "Four: card was declined", "tags": { "region": "eu" } });
    other.capture(&event_id(1), &of_other).await;
    until_processed(&mut browser, &sdk, 100).await;
    until_processed(&mut browser, &other, 100).await;

    const ONE: &str = "One: the Café is closed";
    const TWO: &str = "App\\PaymentError: card was declined";
    const THREE: &str = "Three: \0 declined card";
    const FOUR: &str = "Four: card was declined";
    let cases: &[Case] = &[
        (&[("q", "closed")], &[ONE]),
        (&[("q", "CAFE")], &[ONE]),
        (&[("q", "clos")], &[]),
        (&[("q", "pay")], &[ONE]),
        (&[("q", "card declined")], &[FOUR, THREE, TWO]),
        (&[("q", "\"declined card\"")], &[THREE]),
        (&[("q", "\"card was declined\"")], &[FOUR, TWO]),
        // Copied from the list.
        (&[("q", "\"App\\PaymentError: card was declined\"")], &[TWO]),
        (&[("q", "SocketError")], &[TWO]),
        (&[("q", "\"reset by peer\"")], &[TWO]),
        (&[("q", "charge")], &[TWO]),
        (&[("q", "shop.till")], &[TWO]),
        (&[("q", "/cart/")], &[TWO]),
        (&[("q", "requests")], &[]),
        (&[("q", "region:eu")], &[FOUR, ONE]),
        (&[("q", "region:EU")], &[THREE]),
        (&[("q", "Region:eu")], &[]),
        (&[("q", "region:e")], &[]),
        (&[("q", "region:\"west europe\"")], &[ONE]),
        (&[("q", "\"a key\":\"a \\\"b\\\"\"")], &[ONE]),
        (&[("q", "time:12:30")], &[ONE]),
        (&[("q", "environment:production")], &[TWO, ONE]),
        (&[("environment", "production")], &[TWO, ONE]),
        (&[("release", " shop@2 ")], &[TWO, ONE]),
        // Not of the same Event.
        (&[("q", "closed pay")], &[]),
        (&[("q", "closed region:eu")], &[ONE]),
        (&[("q", "pay region:eu")], &[]),
        (&[("q", "region:eu time:12:30")], &[]),
        (
            &[("environment", "production"), ("release", "shop@2")],
            &[TWO],
        ),
        (
            &[
                ("environment", "production"),
                ("release", "shop@1"),
                ("q", "closed region:eu"),
            ],
            &[ONE],
        ),
        (&[("environment", "staging"), ("q", "closed")], &[]),
        // What means something to the index, and not to people.
        (&[("q", "i1")], &[]),
        (&[("q", "NOT closed")], &[]),
        (&[("q", "closed*")], &[ONE]),
        (&[("q", "\"closed\0\"")], &[ONE]),
    ];
    let form = browser.open("/issues").await;
    for (fields, expected) in cases {
        let page = browser.open(&address("/issues", fields)).await;
        assert_eq!(page.status, 200, "{fields:?}");
        assert_eq!(titles(&page), *expected, "{fields:?}");
        // The same once it is typed, and it stays in the form and in the address.
        let typed = browser.submit(&form, "Search", fields).await;
        assert_eq!(titles(&typed), *expected, "{fields:?}");
        assert!(typed.address.starts_with("/issues?"), "{}", typed.address);
        for (name, value) in *fields {
            assert_eq!(typed.field(name).attributes["value"], value.trim());
        }
        let of_project = browser.open(&address("/projects/1/issues", fields)).await;
        let expected: Vec<_> = expected.iter().filter(|it| **it != FOUR).collect();
        assert_eq!(
            titles(&of_project).iter().collect::<Vec<_>>(),
            expected,
            "{fields:?}"
        );
        if expected.is_empty() {
            of_project.shows("No Issues match");
        }
    }
    // The filters offer what came, the newest first.
    let offers = |page: &Page| {
        // Those of a `select` belong to something else.
        let mut tags = page.tags().into_iter();
        let mut offers = Vec::new();
        while let Some(list) = tags.find(|tag| tag.name == "datalist") {
            assert!(list.attributes["id"].ends_with("-offers"));
            let options = tags.by_ref().take_while(|tag| tag.name == "option");
            offers.extend(options);
        }
        let tags = offers.into_iter();
        tags.map(|tag| tag.attributes["value"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(offers(&form), ["staging", "production", "shop@2", "shop@1"]);
    let of_till = browser.open("/projects/2/issues").await;
    assert_eq!(offers(&of_till), [""; 0]);
}

#[tokio::test]
async fn a_mistake_in_a_search_is_explained() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    create_project(&mut browser, "Shop").await;
    let many_tags = "a:1 ".repeat(9);
    let many_words = "a ".repeat(17);
    let long = "a".repeat(1025);
    for (text, explained) in [
        ("\"card declined", "A “\"” is missing."),
        ("region:\"eu", "A “\"” is missing."),
        (":eu", "There is nothing before “:”."),
        (
            "TypeError: x",
            "There is no value after “TypeError:”. To search for text with “:” in it, put it in quotes",
        ),
        ("region:\"\"", "There is no value after “region:”."),
        ("card -", "“-” has no letter or digit."),
        (&many_tags, "up to 8."),
        (&many_words, "It can have up to 16"),
        (&long, "up to 1,024 bytes."),
    ] {
        for list in ["/issues", "/projects/1/issues"] {
            let page = browser.open(&address(list, &[("q", text)])).await;
            assert_eq!(page.status, 422, "{text}");
            let shown = page.html.replace("&#34;", "\"");
            assert!(shown.contains(explained), "{text}: {shown}");
            let field = page.field("q");
            assert_eq!(field.attributes["value"], text);
            assert_eq!(field.attributes["aria-invalid"], "true");
        }
    }
    for wrong in ["state=lost", "after=1", "after=1.2.3.4", "after=1.2.x"] {
        let page = browser.open(&format!("/issues?{wrong}")).await;
        assert_eq!(page.status, 404, "{wrong}");
    }
}

#[tokio::test]
async fn a_list_shows_open_issues_or_those_in_another_state_or_all() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    for (number, title) in ["Card one", "Card two", "Card three"]
        .into_iter()
        .enumerate()
    {
        sdk.capture(&event_id(number), &event(title, 10 - number as i64))
            .await;
    }
    let page = open_until_it_shows(&mut browser, "/projects/1/issues", "Card three").await;
    assert_eq!(titles(&page), ["Card three", "Card two", "Card one"]);
    let resolved = browser.open(&page.link("Resolved").unwrap()).await;
    resolved.shows("No Issues in this state");

    // No page can do that yet.
    change(
        &server,
        "UPDATE issues SET state = 'resolved' WHERE title = 'Card two';
        UPDATE issues SET state = 'muted' WHERE title = 'Card three'",
    );
    for list in ["/issues", "/projects/1/issues"] {
        for q in ["", "card"] {
            let page = browser.open(&address(list, &[("q", q)])).await;
            assert_eq!(titles(&page), ["Card one"]);
            for (state, expected) in [
                ("Resolved", &["Card two"][..]),
                ("Muted", &["Card three"]),
                ("Open", &["Card one"]),
                ("All", &["Card three", "Card two", "Card one"]),
            ] {
                let page = browser.open(&page.link(state).unwrap()).await;
                assert_eq!(titles(&page), expected, "{}", page.address);
                assert_eq!(page.field("q").attributes["value"], q);
                // It stays when someone searches on.
                let found = browser.submit(&page, "Search", &[("q", "card")]).await;
                assert_eq!(titles(&found), expected, "{}", found.address);
            }
        }
    }
}

/// The titles of so many Issues, in the order in which the list has them.
fn numbered(count: usize) -> Vec<String> {
    (0..count).map(|number| format!("Issue {number}")).collect()
}

#[tokio::test]
async fn pages_have_every_issue_once_whatever_arrives_between_them() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let shop = Sdk::new(&create_project(&mut browser, "Shop").await);
    let till = Sdk::new(&create_project(&mut browser, "Till").await);
    // Issue 0 was seen an hour ago, and each other ten minutes before the last. Every third is of the Till.
    let of = |number: usize| {
        if number.is_multiple_of(3) {
            &till
        } else {
            &shop
        }
    };
    let issues = numbered(160);
    for (number, title) in issues.iter().enumerate() {
        let mut event = event(title, 60 + 10 * number as i64);
        event["environment"] = "production".into();
        of(number).capture(&event_id(number), &event).await;
    }
    until_processed(&mut browser, &shop, 1000).await;
    until_processed(&mut browser, &till, 1000).await;
    // The Events of some are gone, as they were too old. Nothing deletes them yet.
    change(
        &server,
        "CREATE TEMP TABLE old AS SELECT id FROM issues WHERE title IN ('Issue 70', 'Issue 159');
        DELETE FROM events WHERE issue_id IN old;
        DELETE FROM event_index WHERE rowid IN (SELECT id * 4294967296 + 1 FROM old);",
    );
    let mut first = Vec::new();
    for list in [
        "/issues?q=issue",
        "/issues",
        "/projects/1/issues",
        "/issues?environment=production",
    ] {
        first.push(browser.open(list).await);
    }

    // Some that come later in the lists get a new Event, one gets an older one that still moves it up by 60
    // places, and one gets more than one. Some that were on the first page get one too, and one is new.
    let mut number = 2000;
    for (issue, minutes) in [
        (3, 0),
        (49, 0),
        (50, 0),
        (51, 1),
        (70, 0),
        (100, 2),
        (100, 1),
        (140, 60 + 10 * 80 - 5),
        (158, 0),
        (999, 0),
    ] {
        number += 1;
        of(issue)
            .capture(
                &event_id(number),
                &event(&format!("Issue {issue}"), minutes),
            )
            .await;
    }
    until_processed(&mut browser, &shop, 3000).await;
    until_processed(&mut browser, &till, 3000).await;

    let is_of_shop = |title: &&String| title[6..].parse::<usize>().unwrap() % 3 != 0;
    let of_shop: Vec<_> = issues.iter().filter(is_of_shop).cloned().collect();
    let [searched, all, shops, produced] = first.try_into().ok().unwrap();
    assert_eq!(rest_of_list(&mut browser, searched).await, issues);
    let without_markers = |titles: Vec<String>| {
        let titles = titles.into_iter().filter(|it| !it.starts_with("Marker"));
        titles.collect::<Vec<_>>()
    };
    assert_eq!(
        without_markers(rest_of_list(&mut browser, all).await),
        issues
    );
    assert_eq!(
        without_markers(rest_of_list(&mut browser, shops).await),
        of_shop
    );
    let mut with_events = issues.clone();
    with_events.remove(159);
    with_events.remove(70);
    assert_eq!(rest_of_list(&mut browser, produced).await, with_events);

    // A list that is opened now has them where they belong now.
    let now = browser.open("/issues?q=issue").await;
    assert_eq!(
        titles(&now)[..8],
        [
            "Issue 999",
            "Issue 158",
            "Issue 70",
            "Issue 50",
            "Issue 49",
            "Issue 3",
            "Issue 100",
            "Issue 51"
        ]
    );
    let now = rest_of_list(&mut browser, now).await;
    let mut sorted = now.clone();
    sorted.sort();
    let mut all = issues;
    all.push("Issue 999".to_owned());
    all.sort();
    assert_eq!(sorted, all);
}

#[tokio::test]
async fn the_few_issues_that_match_are_found_among_many_others() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let shop = Sdk::new(&create_project(&mut browser, "Shop").await);
    let till = Sdk::new(&create_project(&mut browser, "Till").await);
    let issues = numbered(300);
    let mut number = 0;
    for (place, title) in issues.iter().enumerate() {
        // One in five matches. The first of them has so many Events that the others must not wait for them, and
        // those that do not match have each value in an Event of its own.
        let matches = place % 5 == 4;
        let events = match place {
            4 => 70,
            _ if matches => 1,
            _ => 2,
        };
        let sdk = if place % 2 == 0 { &shop } else { &till };
        for of_issue in 0..events {
            let mut event = event(title, 10 + place as i64);
            let tags = match (matches, of_issue) {
                (true, _) => json!({ "plan": "pro", "region": "eu" }),
                (false, 0) => json!({ "plan": "pro", "region": "us" }),
                (false, _) => json!({ "plan": "free", "region": "eu" }),
            };
            event["tags"] = tags;
            number += 1;
            sdk.capture(&event_id(number), &event).await;
        }
    }
    until_processed(&mut browser, &shop, 10_000).await;
    until_processed(&mut browser, &till, 10_000).await;
    let matching: Vec<_> = issues.iter().skip(4).step_by(5).cloned().collect();
    let first = browser.open("/issues?q=plan:pro+region:eu").await;
    // It moves to the top, and stays where it was in this list.
    let mut again = event("Issue 299", 0);
    again["tags"] = json!({ "plan": "pro", "region": "eu" });
    till.capture(&event_id(20_000), &again).await;
    until_processed(&mut browser, &till, 20_001).await;
    assert_eq!(rest_of_list(&mut browser, first).await, matching);

    let of_shop: Vec<_> = matching.iter().step_by(2).cloned().collect();
    let page = browser
        .open("/projects/1/issues?q=plan:pro+region:eu")
        .await;
    assert_eq!(titles(&page), of_shop);
    let one = browser.open("/issues?q=plan:pro+region:eu+249").await;
    assert_eq!(titles(&one), ["Issue 249"]);
    let none = browser.open("/issues?q=plan:free+region:us").await;
    none.shows("No Issues match");
}
