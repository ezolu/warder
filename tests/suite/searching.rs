//! How people search Logs.

use std::time::Duration;

use rusqlite::Connection;
use serde_json::{Map, Value, json};
use url::form_urlencoded;

use crate::support::{
    browser::{Browser, Page},
    log_files::{change, make_endless, mend},
    people::{PASSWORD, set_up},
    sdk::{Sdk, create_project, log, open_until_it_shows},
    server::TestServer,
    soon,
};

/// The address of the search for `text`, with what else is to be in it.
fn address(page: &str, text: &str, more: &[(&str, &str)]) -> String {
    let mut query = form_urlencoded::Serializer::new(String::new());
    query.append_pair("q", text).extend_pairs(more);
    format!("{page}?{}", query.finish())
}

fn messages(page: &Page) -> Vec<String> {
    page.logs().into_iter().map(|log| log.message).collect()
}

/// What the search for `text` finds in the Logs of the first Project of the last hour.
async fn found(browser: &mut Browser, text: &str) -> Vec<String> {
    let page = browser.open(&address("/projects/1/logs", text, &[])).await;
    assert_eq!(page.status, 200, "{text}: {}", page.html);
    messages(&page)
}

/// A Log with Attributes, each with its type in JSON.
fn log_with(seconds: f64, level: &str, message: &str, attributes: &Value) -> Value {
    let mut log = log(seconds, message);
    log["level"] = level.into();
    let attributes = attributes.as_object().unwrap().iter();
    let attributes: Map<_, _> = attributes
        .map(|(key, value)| (key.clone(), json!({ "value": value })))
        .collect();
    log["attributes"] = attributes.into();
    log
}

#[tokio::test]
async fn a_search_finds_words_and_values_and_what_is_combined_of_them_typed_or_saved() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    server.clock.advance(Duration::from_secs(60));
    let mut traced = log_with(
        5.0,
        "fatal",
        "Five: the Café is closed",
        &json!({ "a key": "a \"b\"", "environment": "mine", "places": ["Leeds", "Lyon"] }),
    );
    traced["trace_id"] = "0af7651916cd43dd8448eb211c80319c".into();
    traced["span_id"] = "1234567812345678".into();
    let long = "x".repeat(200);
    sdk.log(&[
        log_with(
            1.0,
            "info",
            "One: the card was declined",
            &json!({
                "sentry.environment": "production", "sentry.release": "1.2.0",
                "user.id": 42, "ms": 99.5, "paid": false, "note": format!("{long}1"),
                "sentry.message.template": "{number}: the card was declined",
            }),
        ),
        log_with(
            2.0,
            "warn",
            "Two: declined the card",
            &json!({
                "sentry.environment": "staging", "sentry.release": "42",
                "user.id": "42", "ms": 100, "paid": true, "note": format!("{long}2"),
                "server.address": "web-1",
            }),
        ),
        log_with(
            3.0,
            "error",
            "Three: timeout",
            &json!({
                "sentry.environment": "production", "user.id": 42.0, "ms": 100.5,
                "big": u64::MAX, "server.address": "web-2", "thread.id": 7,
                "service.name": "till", "url": "http://shop.example/a?b=c",
            }),
        ),
        log_with(
            4.0,
            "error",
            "Four: TimeoutError",
            &json!({ "ms": -5, "big": i64::MAX, "paid": "true", "list": [1, 900] }),
        ),
        traced,
    ])
    .await;
    open_until_it_shows(&mut browser, "/projects/1/logs", "Five").await;
    for (text, expected) in [
        // Words of the message.
        ("", "Five Four Three Two One"),
        ("declined", "Two One"),
        ("DECLINED card", "Two One"),
        ("\"card was declined\"", "One"),
        ("cafe", "Five"),
        ("timeout", "Three"),
        ("card,was", "One"),
        ("-timeout", "Three"),
        ("[timeout]", "Three"),
        ("nothing", ""),
        // What every Log can have.
        ("severity:error", "Four Three"),
        ("severity:17", "Four Three"),
        ("severity>=warn", "Five Four Three Two"),
        ("severity>warn", "Five Four Three"),
        ("severity<=warning", "Two One"),
        ("severity<9", ""),
        ("severity<=10", "One"),
        ("severity>=18", "Five"),
        ("severity>unknown", "Five Four Three Two One"),
        ("severity<unknown", ""),
        ("severity>fatal", ""),
        ("severity:unknown", ""),
        ("environment:production", "Three One"),
        ("environment:nowhere", ""),
        ("release:1.2.0", "One"),
        ("release:42", "Two"),
        ("pattern:\"{number}: the card was declined\"", "One"),
        ("trace_id:0AF76519-16cd43dd8448eb211c80319c", "Five"),
        ("span_id:1234567812345678", "Five"),
        // Attributes, whose values have types.
        ("user.id:42", "One"),
        ("user.id=42", "One"),
        ("user.id:\"42\"", "Two"),
        ("user.id:string:42", "Two"),
        ("user.id:i64:42", "One"),
        ("user.id:42.0", "Three"),
        ("user.id:double:42", "Three"),
        ("paid:true", "Two"),
        ("paid:boolean:false", "One"),
        ("paid:\"true\"", "Four"),
        ("\"a key\":\"a \\\"b\\\"\"", "Five"),
        ("environment:mine", ""),
        ("attr.environment:mine", "Five"),
        ("service:till", "Three"),
        ("url:http://shop.example/a?b=c", "Three"),
        ("missing:1", ""),
        ("missing:json:null", ""),
        ("missing:json:\"{\\\"a\\\": 1}\"", ""),
        ("\"-b\":1 \"OR\":2 attr.:3", ""),
        ("url:\"string:a\"", ""),
        // Only their starts are in the index.
        (&format!("note:{long}2"), "Two"),
        (&format!("note:{long}"), ""),
        // A list, and one of the values in it.
        ("places:Lyon", "Five"),
        ("places:[\"Leeds\",\"Lyon\"]", "Five"),
        ("places:[\"Lyon\",\"Leeds\"]", ""),
        ("list>800", "Four"),
        // Numbers compare whatever their type.
        ("ms>=100", "Three Two"),
        ("ms>100", "Three"),
        ("ms<99.75", "Four One"),
        ("ms <= 100", "Four Two One"),
        ("big>18446744073709551614", "Three"),
        ("big>9223372036854775807", "Three"),
        ("big>=9223372036854775807", "Four Three"),
        ("big:u64:18446744073709551615", "Three"),
        // Those that are not in the index.
        ("server.address:web-1", "Two"),
        ("thread.id>6", "Three"),
        ("NOT server.address:web-1", "Five Four Three One"),
        // Combined.
        ("card environment:production", "One"),
        ("card AND environment:production", "One"),
        ("timeout OR declined", "Three Two One"),
        ("cafe OR user.id:42 OR thread.id:7", "Five Three One"),
        ("cafe OR declined user.id:\"42\"", "Five Two"),
        ("(cafe OR declined) user.id:\"42\"", "Two"),
        ("NOT environment:production", "Five Four Two"),
        ("-environment:production", "Five Four Two"),
        ("-user.id:42 card", "Two"),
        ("NOT declined", "Five Four Three"),
        ("NOT cafe OR severity:fatal", "Five Four Three Two One"),
        ("NOT (declined OR severity>=error)", ""),
        ("NOT NOT timeout", "Three"),
        ("\"NOT\" timeout", ""),
        ("ms>0 ms<100", "One"),
        ("user.id:42 ms>1 paid:false \"was declined\"", "One"),
    ] {
        let typed = browser.open(&address("/projects/1/logs", text, &[])).await;
        assert_eq!(typed.status, 200, "{text}: {}", typed.html);
        let found = messages(&typed);
        let numbers: Vec<_> = found
            .iter()
            .map(|it| it.split(':').next().unwrap())
            .collect();
        assert_eq!(numbers.join(" "), expected, "{text}");

        // It is opened from its stored form, which is written anew.
        let fields = [("name", "Saved")];
        let saved = browser.submit(&typed, "Save search", &fields).await;
        assert_eq!(saved.status, 200, "{text}: {}", saved.html);
        let opened = browser.open(&saved.link("Saved").unwrap()).await;
        assert_eq!(messages(&opened), found, "{text}");
        browser.submit(&opened, "Delete saved search", &[]).await;
    }
}

#[tokio::test]
async fn a_mistake_is_explained_and_what_was_typed_stays() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    sdk.log(&[log(0.0, "Paid")]).await;
    let list = open_until_it_shows(&mut browser, "/projects/1/logs", "Paid").await;
    let long = "a".repeat(5000);
    let nested = format!("{}a{}", "(".repeat(10), ")".repeat(10));
    let many = "a ".repeat(65);
    for (text, explanation) in [
        ("\"card declined", "A “&#34;” is missing."),
        ("(a OR b", "There is a “(” without a “)” after it."),
        ("a OR b)", "There is a “)” without a “(” before it."),
        ("()", "Something is missing."),
        ("a AND", "Something is missing."),
        ("OR a", "Something is missing."),
        ("a AND OR b", "Something is missing."),
        ("NOT", "Something is missing."),
        ("(NOT) a", "Something is missing."),
        ("user.id:", "There is no value after “user.id:”."),
        (":42", "There is nothing before “:”."),
        (
            "ms>fast",
            "“ms&#62;” needs a number after it, as in ms&#62;100.",
        ),
        ("ms>\"100\"", "“ms&#62;” needs a number after it"),
        ("severity:bad", "“bad” is not a severity. Use trace, debug,"),
        ("severity:25", "“25” is not a severity."),
        ("environment>a", "“environment” has no order."),
        (
            "trace_id:12",
            "The id of a trace has 32 digits from 0 to f.",
        ),
        ("span_id:x", "The id of a span has 16 digits from 0 to f."),
        ("ms:i64:1.5", "“1.5” is not of the type i64."),
        (
            "ms:18446744073709551616",
            "The number after “ms” is too large.",
        ),
        ("ms:1e999", "The number after “ms” is too large."),
        ("places:[1", "A “]” is missing at the end of a list."),
        (
            "\"\\x\"",
            "Something in quotes or in a list cannot be read.",
        ),
        ("☕", "“☕” has no letter or digit."),
        (&long, "This search is too long."),
        (&long[..600], "The text to search for is too long."),
        (
            &format!("{}:1", &long[..300]),
            "The name of a value can have up to 256 bytes.",
        ),
        (
            &format!("a:{}", &long[..2100]),
            "The value of “a” is too long.",
        ),
        (&nested, "This search has too many brackets or NOTs"),
        (&many, "This search has too many conditions."),
    ] {
        let wrong = browser.submit(&list, "Search", &[("q", text)]).await;
        assert_eq!(wrong.status, 422, "{text}");
        assert!(wrong.html.contains(explanation), "{text}: {}", wrong.html);
        let field = wrong.field("q").attributes;
        assert_eq!(field["value"], text.trim());
        assert_eq!(field["aria-invalid"], "true");
        assert!(wrong.logs().is_empty(), "{text}");
        // It can be corrected there.
        let right = browser.submit(&wrong, "Search", &[("q", "paid")]).await;
        assert_eq!(
            (right.address.as_str(), right.logs().len()),
            ("/projects/1/logs?q=paid", 1)
        );
    }
    // Nothing that is typed means anything to SQL, or to the index of words.
    for harmless in [
        "x' OR 1=1",
        "\"a* OR b\"",
        "\"NEAR(a b)\"",
        "\"a \\u0000 \\\" b\"",
        "message:a",
        "a'b:\"c'd\"",
        "\"\\u0000a\":\"\\u0000\"",
    ] {
        assert!(found(&mut browser, harmless).await.is_empty(), "{harmless}");
    }
}

/// Opens `address`, which cannot be read in time, and lets the time pass.
async fn open_until_time_is_up(server: &TestServer, browser: &Browser, address: &str) -> Page {
    let (mut browser, address) = (browser.clone(), address.to_owned());
    let now = server.clock.now();
    let page = tokio::spawn(async move { browser.open(&address).await });
    let ends_at = soon(server.clock.next_deadline()).await;
    assert_eq!(ends_at.duration_since(now).as_millis(), 1000);
    server.clock.advance(Duration::from_millis(999));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!page.is_finished());
    server.clock.advance(Duration::from_millis(1));
    let page = soon(page).await.unwrap();
    assert_eq!(page.status, 200);
    page
}

/// Time stands still in the test, so only a query that does not end shows that the limit ends it.
#[tokio::test]
async fn a_search_ends_after_a_second_and_can_go_on_from_there() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let shop = Sdk::new(&create_project(&mut browser, "Shop").await);
    let stock = Sdk::new(&create_project(&mut browser, "Stock").await);
    server.clock.advance(Duration::from_secs(60));
    shop.log(&[
        log(50.0, "Paid 4"),
        log(-1.0, "Paid 2"),
        log(-70000.0, "Paid 0"),
    ])
    .await;
    stock
        .log(&[
            log(40.0, "Paid 3"),
            log(-60000.0, "Paid 1"),
            log(60.0, "Last"),
        ])
        .await;
    open_until_it_shows(&mut browser, "/projects/1/logs", "Paid 4").await;
    open_until_it_shows(&mut browser, "/projects/2/logs", "Last<").await;
    let day = [("range", "24h")];
    let [shops, stocks] = ["p1-d2029-12-31.sqlite3", "p2-d2029-12-31.sqlite3"];
    let midnight = "1 Jan 2030, 00:00:00 UTC";
    // An index of its own finds the words, and so the search gets to the next Log that has them.
    let next = "31 Dec 2029, 07:20:00 UTC";
    for (text, page, file, first, back_to, rest) in [
        (
            "severity:info NOT last",
            "/logs",
            stocks,
            "4 3",
            midnight,
            "2 1 0",
        ),
        ("", "/projects/1/logs", shops, "4", midnight, "2 0"),
        (
            "paid OR last",
            "/projects/2/logs",
            stocks,
            "Last 3",
            next,
            "1",
        ),
    ] {
        let back_to = format!("Searched back to {back_to}.");
        let numbers = |page: &Page| messages(page).join(" ").replace("Paid ", "");
        make_endless(&server, file);
        let address = address(page, text, &day);
        let part = open_until_time_is_up(&server, &browser, &address).await;
        // The Logs of the other Project from before midnight are left for later, or they would be there twice.
        assert_eq!(numbers(&part), first, "{text}");
        part.shows(&back_to);
        let older = part.link("Search older Logs").unwrap();
        let none = open_until_time_is_up(&server, &browser, &older).await;
        assert_eq!(numbers(&none), "");
        none.shows("No Logs found yet");
        none.shows(&back_to);
        let older = none.link("Search older Logs").unwrap();
        mend(&server, file);
        let others = browser.open(&older).await;
        assert_eq!(numbers(&others), rest, "{text}");
        assert!(!others.html.contains("Searched back to"));
        assert_eq!(others.link("Search older Logs"), None);
        assert_eq!(others.link("Older Logs"), None);
    }
}

#[tokio::test]
async fn a_page_that_gets_nowhere_in_its_second_repeats_nothing_on_the_next() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let shop = Sdk::new(&create_project(&mut browser, "Shop").await);
    let stock = Sdk::new(&create_project(&mut browser, "Stock").await);
    server.clock.advance(Duration::from_secs(60));
    // The first page ends between two Logs of the same time.
    let logs = |name: &str| -> Vec<_> {
        let log = |number: u32| log(f64::from(number / 10), &format!("{name} {number}"));
        (0..80).map(log).collect()
    };
    shop.log(&logs("Shop")).await;
    stock.log(&logs("Stock")).await;
    open_until_it_shows(&mut browser, "/projects/1/logs", "Shop 79<").await;
    open_until_it_shows(&mut browser, "/projects/2/logs", "Stock 79<").await;
    let expected = messages(&browser.open("/logs").await);
    for file in ["p1-d2030-01-01.sqlite3", "p2-d2030-01-01.sqlite3"] {
        let first = browser.open("/logs").await;
        let mut seen = messages(&first);
        assert_eq!((seen.len(), &seen), (100, &expected));
        make_endless(&server, file);
        let older = first.link("Older Logs").unwrap();
        let nowhere = open_until_time_is_up(&server, &browser, &older).await;
        assert!(nowhere.logs().is_empty());
        mend(&server, file);
        let older = nowhere.link("Search older Logs").unwrap();
        seen.extend(messages(&browser.open(&older).await));
        assert_eq!(seen.len(), 160);
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 160);
    }
}

#[tokio::test]
async fn a_search_stops_when_the_person_leaves() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let shop = Sdk::new(&create_project(&mut browser, "Shop").await);
    let stock = Sdk::new(&create_project(&mut browser, "Stock").await);
    shop.log(&[log(0.0, "Paid")]).await;
    stock.log(&[log(0.0, "Counted")]).await;
    open_until_it_shows(&mut browser, "/projects/1/logs", "Paid").await;
    open_until_it_shows(&mut browser, "/projects/2/logs", "Counted").await;
    make_endless(&server, "p1-d2030-01-01.sqlite3");
    // More than can read at the same time. Their second never ends, as time stands still.
    for _ in 0..6 {
        let mut browser = browser.clone();
        let search = tokio::spawn(async move { browser.open("/projects/1/logs").await });
        soon(server.clock.next_deadline()).await;
        search.abort();
        assert!(search.await.is_err_and(|error| error.is_cancelled()));
    }
    let page = soon(browser.open("/projects/2/logs")).await;
    assert_eq!(messages(&page), ["Counted"]);
}

#[tokio::test]
async fn searches_do_not_wait_for_the_writer() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    sdk.log(&[log(0.0, "Paid")]).await;
    open_until_it_shows(&mut browser, "/projects/1/logs", "Paid").await;
    // The writer waits a few seconds for someone else who writes.
    let main = Connection::open(server.data_dir().join("warder.sqlite3")).unwrap();
    main.execute_batch("BEGIN IMMEDIATE").unwrap();
    let mut other = browser.clone();
    let creating = tokio::spawn(async move { create_project(&mut other, "Stock").await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    for text in ["", "paid", "severity:info", "missing:1"] {
        let expected = usize::from(text != "missing:1");
        assert_eq!(found(&mut browser, text).await.len(), expected);
    }
    assert!(!creating.is_finished());
    main.execute_batch("ROLLBACK").unwrap();
    soon(creating).await.unwrap();
}

/// Those of a page are found in different ways, and end at any of them.
#[tokio::test]
async fn the_pages_of_a_search_have_every_log_once() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let shop = Sdk::new(&create_project(&mut browser, "Shop").await);
    let stock = Sdk::new(&create_project(&mut browser, "Stock").await);
    server.clock.advance(Duration::from_secs(60));
    // Many have the same time, and some are from before midnight.
    let logs_of = |name: &str| -> Vec<Value> {
        let log = |number: u32| {
            let even = number.is_multiple_of(2);
            log_with(
                f64::from(number / 50) * 1.5 - 20.0,
                if even { "error" } else { "info" },
                &format!("{name} {number} {}", if even { "even" } else { "odd" }),
                &json!({ "even": even, "server.even": even, "number": number }),
            )
        };
        (0..1500).map(log).collect()
    };
    for (sdk, name) in [(&shop, "Shop"), (&stock, "Stock")] {
        for logs in logs_of(name).chunks(100) {
            sdk.log(logs).await;
        }
        let last = format!("{name} 1499 ");
        open_until_it_shows(&mut browser, "/logs", &last).await;
    }
    let all: Vec<u32> = (0..1500).rev().collect();
    let even = |number: &u32| number.is_multiple_of(2);
    let of_both = |numbers: Vec<u32>| -> Vec<String> {
        // With the same time, the one that came later is first, and then that of the later Project.
        let of_both = numbers.into_iter().flat_map(|number| {
            let kind = if even(&number) { "even" } else { "odd" };
            ["Stock", "Shop"].map(|name| format!("{name} {number} {kind}"))
        });
        of_both.collect()
    };
    let evens: Vec<_> = all.iter().copied().filter(even).collect();
    let lowest: Vec<_> = all.iter().copied().filter(|it| *it < 300).collect();
    for (text, expected) in [
        ("", &all),
        ("even", &evens),
        ("even:true", &evens),
        ("server.even:true", &evens),
        ("severity:error", &evens),
        ("NOT odd", &evens),
        ("even even:true", &evens),
        ("even OR server.even:true", &evens),
        ("number<300", &lowest),
        ("number>=0", &all),
        ("even:true OR odd", &all),
    ] {
        let mut page = browser.open(&address("/logs", text, &[])).await;
        let mut seen = messages(&page);
        while let Some(older) = page.link("Older Logs") {
            assert_eq!(page.logs().len(), 100, "{text}");
            page = browser.open(&older).await;
            seen.extend(messages(&page));
        }
        assert!(seen == of_both(expected.clone()), "{text}: {}", seen.len());
        assert_eq!(page.link("Search older Logs"), None);
    }
}

#[tokio::test]
async fn the_next_page_has_what_came_meanwhile_and_the_same_hour_as_the_first() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    server.clock.advance(Duration::from_secs(3600));
    let logs: Vec<_> = (0..130)
        .map(|number| log(f64::from(number), &format!("Paid {number}")))
        .collect();
    sdk.log(&logs[..100]).await;
    sdk.log(&logs[100..]).await;
    let page = address("/projects/1/logs", "paid", &[]);
    let first = open_until_it_shows(&mut browser, &page, "Paid 129<").await;
    server.clock.advance(Duration::from_secs(1800));
    // Both on the page that is open and before it, with a time that another Log has and with one of its own.
    let late = [
        (29.0, "Paid late"),
        (12.5, "Paid too"),
        (30.0, "Paid above"),
        (99.5, "Paid so"),
    ];
    sdk.log(&late.map(|(time, message)| log(time, message)))
        .await;
    open_until_it_shows(&mut browser, "/projects/1/logs?from=1893456000", "Paid so").await;
    let second = browser.open(&first.link("Older Logs").unwrap()).await;
    let numbered = |numbers: std::ops::Range<u32>| -> Vec<String> {
        numbers
            .rev()
            .map(|number| format!("Paid {number}"))
            .collect()
    };
    assert_eq!(messages(&first), numbered(30..130));
    let mut expected = numbered(0..30);
    expected.insert(17, "Paid too".to_owned());
    expected.insert(0, "Paid late".to_owned());
    assert_eq!(messages(&second), expected);
    // It starts again with the hour that it is now.
    let newest = browser.open(&second.link("Newest Logs").unwrap()).await;
    assert_eq!(messages(&newest), [""; 0]);
}

/// Every Log that a search looks at without a need costs time, so here all but a few make it fail.
#[tokio::test]
async fn words_with_an_attribute_start_from_whichever_is_shorter_in_each_file() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    server.clock.advance(Duration::from_secs(600));
    // Yesterday, few had the word and nearly all the Attribute. Today it is the other way around.
    let logs_from = |start: f64, word: u32, attribute: u32| -> Vec<Value> {
        let log = |number: u32| {
            let message = if number.is_multiple_of(word) {
                "Declined"
            } else {
                "Paid"
            };
            let shop = if number.is_multiple_of(attribute) {
                "Leeds"
            } else {
                "Lyon"
            };
            let attributes = json!({ "shop": shop });
            let message = format!("{message} {number}");
            log_with(
                start + f64::from(number) / 10.0,
                "info",
                &message,
                &attributes,
            )
        };
        (1..=1200).map(log).collect()
    };
    for logs in [logs_from(-600.0, 500, 1), logs_from(0.0, 1, 500)] {
        for logs in logs.chunks(100) {
            sdk.log(logs).await;
        }
    }
    sdk.log(&[log(600.0, "Last")]).await;
    open_until_it_shows(&mut browser, "/projects/1/logs", "Last<").await;
    for day in ["2029-12-31", "2030-01-01"] {
        let trap = "ALTER TABLE logs RENAME TO kept;
            CREATE TABLE needed AS
                SELECT rowid AS id FROM words WHERE words MATCH 'declined AND (500 OR 1000)';
            CREATE VIEW logs AS SELECT id, template, environment, release, trace_id, span_id, message,
                attributes, iif(id IN (SELECT id FROM needed), severity, abs(-9223372036854775808))
                AS severity FROM kept";
        change(&server, &format!("p1-d{day}.sqlite3"), trap);
    }
    let expected = [
        "Declined 1000",
        "Declined 500",
        "Declined 1000",
        "Declined 500",
    ];
    assert_eq!(found(&mut browser, "declined shop:Leeds").await, expected);
    assert_eq!(
        found(&mut browser, "shop:Leeds NOT paid declined").await,
        expected
    );
    // The trap works.
    let page = browser
        .open(&address("/projects/1/logs", "NOT paid", &[]))
        .await;
    assert_eq!(page.status, 500);
}

#[tokio::test]
async fn a_search_covers_the_last_hour_or_up_to_31_days() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    const HOUR: f64 = 3600.0;
    // It is now 1 January, 00:00. Each is a second inside of a range.
    let logs = [
        (0.0, "Now"),
        (1.0 - 0.25 * HOUR, "Quarter"),
        (1.0 - HOUR, "Hour"),
        (1.0 - 24.0 * HOUR, "Day"),
        (1.0 - 7.0 * 24.0 * HOUR, "Week"),
        (1.0 - 30.0 * 24.0 * HOUR, "Month"),
    ];
    sdk.log(&logs.map(|(time, message)| log(time, message)))
        .await;
    let mut page = open_until_it_shows(&mut browser, "/projects/1/logs", "Now<").await;
    page.shows("Logs in the last hour,");
    assert_eq!(messages(&page), ["Now", "Quarter", "Hour"]);
    page = browser.submit(&page, "Search", &[("q", "NOT now")]).await;
    let ranges = [
        ("15 minutes", 1),
        ("1 hour", 2),
        ("24 hours", 3),
        ("7 days", 4),
        ("30 days", 5),
    ];
    for (range, count) in ranges {
        // The search stays from one to the next.
        page = browser.open(&page.link(range).unwrap()).await;
        assert_eq!(page.field("q").attributes["value"], "NOT now");
        let expected: Vec<_> = logs[1..=count].iter().map(|it| it.1).collect();
        assert_eq!(messages(&page), expected, "{range}");
        // And the range from one search to the next.
        let other = browser.submit(&page, "Search", &[("q", "now")]).await;
        assert_eq!(messages(&other), ["Now"]);
        other.shows(&format!("aria-current=\"true\">{range}</a>"));
    }
    assert_eq!(page.logs()[4].time, "2 Dec 00:00:01.000");

    let mut dates = async |from: &str, until: &str| {
        let fields = [("from", from), ("until", until)];
        browser.submit(&page, "Use these dates", &fields).await
    };
    // As a browser writes them, and as other programs do. The end is not part of it.
    for (from, until, expected) in [
        (
            "2029-12-25T00:00",
            "2030-01-01T00:00",
            &["Quarter", "Hour", "Day", "Week"][..],
        ),
        ("2029-12-25T00:00:02", "2029-12-31T23:00:01", &["Day"]),
        ("2029-12-31T00:00:01+00:00", "1893452402", &["Hour", "Day"]),
        (
            "2029-12-01T00:00",
            "2030-01-01T00:00",
            &["Quarter", "Hour", "Day", "Week", "Month"],
        ),
        ("2029-12-31T23:30", "", &["Quarter"]),
    ] {
        let page = dates(from, until).await;
        assert_eq!(messages(&page), expected, "{from} to {until}");
        assert_eq!(page.field("q").attributes["value"], "NOT now");
    }
    for (from, until, field, problem) in [
        (
            "2029-12-01T00:00",
            "2030-01-01T00:00:01",
            "until",
            "This is more than 31 days",
        ),
        ("2029-11-30T23:59", "", "until", "This is more than 31 days"),
        (
            "2029-12-31T00:00",
            "2029-12-31T00:00",
            "until",
            "This has to be after the start.",
        ),
        (
            "soon",
            "2029-12-31T00:00",
            "from",
            "Enter a date and a time",
        ),
        ("", "2029-12-31T00:00", "from", "Enter a date and a time"),
        (
            "2029-12-31T00:00",
            "later",
            "until",
            "Enter a date and a time",
        ),
    ] {
        let page = dates(from, until).await;
        assert_eq!(page.status, 422, "{from} to {until}");
        assert!(
            page.html.contains(problem),
            "{from} to {until}: {}",
            page.html
        );
        // The form for the search has the dates too, where nobody sees them.
        let tags = page.tags().into_iter().map(|tag| tag.attributes);
        let mut tags = tags.filter(|tag| tag.get("id").is_some_and(|id| id == field));
        assert_eq!(tags.next().unwrap()["aria-invalid"], "true");
        assert_eq!(page.field("q").attributes["value"], "NOT now");
    }
    for wrong in [
        "range=2h",
        "at=now",
        "at=-009999-01-02T01:59:59Z",
        "before=2030-01-01.5",
    ] {
        let page = browser.open(&format!("/logs?{wrong}")).await;
        assert_eq!(page.status, 404, "{wrong}");
    }
    for far in ["-9223372036854775808.0", "9223372036854775807.9"] {
        let page = browser
            .open(&format!("/logs?before=2030-01-01.{far}"))
            .await;
        assert_eq!(page.status, 200, "{far}");
    }
}

/// Where the link to add the value called `name` to the search leads.
#[track_caller]
fn link_to_add(page: &Page, name: &str) -> String {
    let label = format!("Add to search: {name}");
    let tag = page.tags().into_iter().find(|tag| {
        let found = tag.attributes.get("aria-label");
        found.is_some_and(|found| *found == label)
    });
    tag.unwrap_or_else(|| panic!("no {label:?} in {}", page.html))
        .attributes["href"]
        .clone()
}

#[tokio::test]
async fn any_value_of_an_open_log_can_be_added_to_the_search() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    server.clock.advance(Duration::from_secs(60));
    let attributes = json!({
        "sentry.environment": "pro \"duction\"", "sentry.release": "42",
        "sentry.message.template": "Paid {order}\n(twice)",
        "text": "a b", "digits": "42", "yes": true, "whole": 3, "double": 3.0, "tiny": 1e-300,
        "exact": 0.1234567890123457, "big": u64::MAX, "negative": -7, "empty": "", "nothing": null,
        "list": [1, "two", 2.5, [true]], "object": { "a": [1] }, "no list": [], "line": "a\n\"b\"\\",
        "environment": "mine", "attr.x": 1, "NOT": 1, "-minus": 1, "a:b>(c)": 1, "": 1, "ключ": "да",
        "service": "till", "server.address": "web-1", "list-like": "[1]", "long": "é".repeat(500),
    });
    let mut this = log_with(10.0, "warn", "Paid \"17\"\n(twice) é \u{0}", &attributes);
    this["trace_id"] = "0af7651916cd43dd8448eb211c80319c".into();
    this["span_id"] = "b7ad6b7169203331".into();
    // The same keys with other values.
    let others = attributes.as_object().unwrap().keys();
    let others: Map<_, _> = others.map(|key| (key.clone(), json!("other"))).collect();
    let other = log_with(11.0, "info", "Other", &others.into());
    sdk.log(&[this, other, log(12.0, "Bare")]).await;
    let list = open_until_it_shows(&mut browser, "/projects/1/logs", "Bare").await;
    let log = browser.open(&list.logs()[2].link).await;
    let fixed = [
        "message",
        "Severity",
        "Environment",
        "Release",
        "Template",
        "Trace id",
        "Span id",
    ];
    let keys = attributes.as_object().unwrap().keys().map(String::as_str);
    let keys = keys.filter(|key| !key.starts_with("sentry."));
    let names: Vec<_> = fixed.into_iter().chain(keys).collect();
    for name in &names {
        let found = browser.open(&link_to_add(&log, name)).await;
        assert_eq!(found.status, 200, "{name}: {}", found.address);
        assert_eq!(found.logs().len(), 1, "{name}: {}", found.address);
        assert!(found.logs()[0].message.starts_with("Paid"), "{name}");
    }

    // It is added to the search through which the Log was found, in all Projects or in one.
    for (page, title) in [("/logs", "All Logs"), ("/projects/1/logs", "Shop Logs")] {
        let wide = [("range", "7d")];
        let list = browser.open(&address(page, "bare OR paid", &wide)).await;
        let log = browser.open(&list.logs()[1].link).await;
        let back = browser
            .open(&log.link(&format!("Back to {title}")).unwrap())
            .await;
        assert_eq!(back.address, list.address);
        let mut narrower = browser.open(&link_to_add(&log, "Severity")).await;
        let expected = address(page, "(bare OR paid) severity:warn", &wide);
        assert_eq!(narrower.address, expected);
        for _ in 0..2 {
            // The second time it is there already.
            let log = browser.open(&narrower.logs()[0].link).await;
            narrower = browser.open(&link_to_add(&log, "digits")).await;
            let expected = "(bare OR paid) severity:warn digits:\"42\"";
            assert_eq!(narrower.address, address(page, expected, &wide));
        }
    }

    // If that search cannot find it any more, the time changes. The Log is kept for longer than that.
    let settings = browser.open("/organisation/settings").await;
    let kept = [("event_days", "90"), ("log_days", "60")];
    browser
        .submit(&settings, "Save Retention periods", &kept)
        .await;
    let mut open_after = async |days: u64| {
        server.clock.advance(Duration::from_secs(days * 86400));
        let page = browser.open(&list.logs()[2].link).await;
        if !page.offers("Sign in") {
            return page;
        }
        let fields = [("email", "amira@example.com"), ("password", PASSWORD)];
        browser.submit(&page, "Sign in", &fields).await
    };
    for (days, range) in [(0, None), (1, Some("7d")), (10, Some("30d"))] {
        let log = open_after(days).await;
        let range = range.map(|range| ("range", range));
        let expected = address("/projects/1/logs", "severity:warn", range.as_slice());
        assert_eq!(link_to_add(&log, "Severity"), expected);
    }
    let log = open_after(30).await;
    let near = browser.open(&link_to_add(&log, "Severity")).await;
    near.shows("Logs in the time from 31 Dec 2029, 23:30 UTC to 1 Jan 2030, 00:30 UTC,");
    assert_eq!(near.logs().len(), 1);
}

#[tokio::test]
async fn of_a_long_message_the_start_is_added_and_a_long_value_says_why_it_is_not() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
    let long = "Paid für order ".repeat(100);
    let attributes = json!({ "note": long.repeat(2) });
    sdk.log(&[log_with(0.0, "info", &long, &attributes), log(0.0, "☕")])
        .await;
    let list = open_until_it_shows(&mut browser, "/projects/1/logs", "☕").await;
    let log = browser.open(&list.logs()[1].link).await;
    let found = browser.open(&link_to_add(&log, "message")).await;
    assert_eq!(found.logs().len(), 1, "{}", found.address);
    log.shows("<dd class=\"help\">Too long to search for</dd>");
    let log = browser.open(&list.logs()[0].link).await;
    log.shows("☕");
    assert!(!log.html.contains("Add to search: message"));
}
