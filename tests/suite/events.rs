//! One Event on the page of its Issue: everything it carried, and the way to the others.

use std::fs;

use serde_json::{Map, Value, json};

use crate::support::{
    browser::{Browser, Page},
    captures::{Step, apps},
    people::set_up,
    sdk::{Sdk, create_project, event_id, open_until_it_shows, until_processed},
    server::TestServer,
};

/// The address of the Event with the id that `event_id` makes of `number`.
fn address(number: usize) -> String {
    format!("/projects/1/issues/1/events/{}", event_id(number))
}

#[tokio::test]
async fn a_member_steps_through_the_events_of_an_issue() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    // Not in the order in which they happened, and two of them at the same time.
    for (number, time) in [(1, "20:00"), (2, "18:00"), (3, "22:00"), (4, "20:00")] {
        let timestamp = format!("2029-12-31T{time}:00Z");
        let event = json!({ "message": "It broke", "timestamp": timestamp });
        sdk.capture(&event_id(number), &event).await;
    }
    sdk.capture(&event_id(5), &json!({ "message": "Another Issue" }))
        .await;
    until_processed(&mut browser, &sdk, 9).await;

    let issue = browser.open("/projects/1/issues/1").await;
    issue.shows(&format!("<dt>Event id</dt><dd>{}</dd>", event_id(3)));
    assert_eq!(issue.link("Link to this Event"), Some(address(3)));
    let steps = ["First", "Older", "Newer", "Latest"];
    assert_eq!(
        steps.map(|step| issue.link(step)),
        [Some(address(2)), Some(address(4)), None, None]
    );
    for (number, expected) in [
        (3, [Some(2), Some(4), None, None]),
        (4, [Some(2), Some(1), Some(3), Some(3)]),
        (1, [Some(2), Some(2), Some(4), Some(3)]),
        (2, [None, None, Some(1), Some(3)]),
    ] {
        let event = browser.open(&address(number)).await;
        event.shows("<h1>It broke</h1>");
        event.shows(&format!("<dt>Event id</dt><dd>{}</dd>", event_id(number)));
        let found = steps.map(|step| event.link(step));
        assert_eq!(found, expected.map(|it| it.map(address)), "{number}");
    }

    // An Event opens only in its own Issue and Project.
    let other = Sdk::new(&create_project(&mut browser, "Storefront").await);
    let event = json!({ "message": "It broke" });
    other.capture(&event_id(6), &event).await;
    open_until_it_shows(&mut browser, "/projects/2/issues", "It broke").await;
    for number in [5, 6, 7] {
        assert_eq!(browser.open(&address(number)).await.status, 404);
    }
    for wrong in [
        address(1).replace("issues/1", "issues/2"),
        address(1).replace("projects/1", "projects/2"),
        "/projects/1/issues/1/events/latest".to_owned(),
    ] {
        assert_eq!(browser.open(&wrong).await.status, 404, "{wrong}");
    }
}

/// Sends `event` to a Project of its own, and opens the Issue it becomes.
async fn open(event: &Value) -> (TestServer, Browser, Page) {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    sdk.capture(&event_id(1), event).await;
    let issue = open_until_it_shows(&mut browser, "/projects/1/issues/1", "Event id").await;
    assert_eq!(issue.status, 200);
    (server, browser, issue)
}

/// The text of a section, which must be there.
#[track_caller]
fn section(page: &Page, title: &str) -> String {
    let section = page.section(title);
    section.unwrap_or_else(|| panic!("no {title:?} in {}", page.html))
}

/// Fails the test unless `text` has all of `parts`, one after the other.
#[track_caller]
fn assert_in_order(text: &str, parts: &[&str]) {
    let mut rest = text;
    for part in parts {
        let (_, after) = rest
            .split_once(part)
            .unwrap_or_else(|| panic!("no {part:?} in {rest:?}, which is the end of {text:?}"));
        rest = after;
    }
}

fn chained() -> Value {
    json!({
        "exception": { "values": [
            {
                "type": "KeyError",
                "value": "17",
                "stacktrace": { "frames": [
                    { "function": "find_price", "filename": "shop/prices.py", "lineno": 12, "in_app": true },
                    { "function": "lookup", "filename": "cache.py", "lineno": 3, "in_app": false },
                ] },
            },
            {
                "type": "ValueError",
                "value": "order 17 has no price",
                "mechanism": { "type": "logging", "handled": false },
                "stacktrace": { "frames": [
                    { "function": "serve", "filename": "server.py", "lineno": 80, "in_app": false },
                    {
                        "function": "total",
                        "filename": "shop/cart.py",
                        "abs_path": "/srv/shop/cart.py",
                        "lineno": 41,
                        "colno": 9,
                        "in_app": true,
                        "pre_context": ["def total(order):", "    prices = {}\n"],
                        "context_line": "    return price_of(order)",
                        "post_context": ["", "def pay(order):"],
                        "vars": { "order": "17", "prices": { "tea": 3 }, "nothing": null },
                    },
                    { "function": "raise_it", "module": "errors", "in_app": false },
                ] },
            },
        ] },
    })
}

#[tokio::test]
async fn the_stack_trace_is_newest_first_with_source_lines_and_variables() {
    let (_server, _, issue) = open(&chained()).await;
    let stack = section(&issue, "Stack trace");
    // The exception that was reported comes first, and then its cause.
    assert_in_order(
        &stack,
        &[
            "ValueError Unhandled order 17 has no price",
            "raise_it errors",
            "total shop/cart.py:41:9 Own code",
            "39 def total(order): 40 prices = {} 41 return price_of(order) 42 43 def pay(order):",
            "Path /srv/shop/cart.py",
            "Variables nothing null order 17 prices {\"tea\":3}",
            "serve server.py:80",
            "Caused by KeyError 17",
            "lookup cache.py:3",
            "find_price shop/prices.py:12 Own code",
        ],
    );
    assert_eq!(stack.matches("Unhandled").count(), 1);
    // The line that failed stands out, and can be seen without opening anything.
    let (_, open) = issue.html.split_once("<details open>").unwrap();
    assert!(open.split("</details>").next().unwrap().contains("<mark>"));
    assert_eq!(issue.html.matches("<mark>").count(), 1);
}

#[tokio::test]
async fn a_filter_shows_only_the_applications_own_code() {
    let mut event = chained();
    event["timestamp"] = json!("2029-12-31T20:00:00Z");
    let (_server, mut browser, all) = open(&event).await;
    let own = browser.open(&all.link("Only own code").unwrap()).await;
    let stack = section(&own, "Stack trace");
    assert_in_order(&stack, &["ValueError", "total", "KeyError", "find_price"]);
    for other in ["raise_it", "serve", "lookup"] {
        assert!(!stack.contains(other), "{other} in {stack}");
    }
    let all = browser.open(&own.link("All frames").unwrap()).await;
    assert!(section(&all, "Stack trace").contains("raise_it"));

    // It stays while a Member steps on. An exception without own code says so.
    let sdk = Sdk::new(&browser.open("/projects/1/settings").await);
    event["timestamp"] = json!("2029-12-31T21:00:00Z");
    event["exception"]["values"][0]["stacktrace"]["frames"][0]["in_app"] = json!(false);
    sdk.capture(&event_id(2), &event).await;
    until_processed(&mut browser, &sdk, 9).await;
    let own = browser.open(&format!("{}?frames=own", address(1))).await;
    let newer = browser.open(&own.link("Newer").unwrap()).await;
    newer.shows(&event_id(2));
    let stack = section(&newer, "Stack trace");
    assert_in_order(&stack, &["total", "KeyError 17 None of its frames is in"]);
    assert!(!stack.contains("raise_it"), "{stack}");
    // On the page of one Event, the filter keeps to that Event.
    let older = browser.open(&newer.link("Older").unwrap()).await;
    let all = browser.open(&older.link("All frames").unwrap()).await;
    all.shows(&event_id(1));

    let wrong = browser.open("/projects/1/issues/1?frames=mine").await;
    assert_eq!(wrong.status, 404);
}

#[tokio::test]
async fn an_event_shows_everything_that_helps_and_leaves_out_what_is_empty() {
    let event = json!({
        "message": "Payment failed",
        "level": "fatal",
        "logger": "shop.payments",
        "transaction": "POST /pay",
        "platform": "python",
        "sdk": { "name": "sentry.python", "version": "3.0.2" },
        "release": "shop@1.4.2",
        "environment": "staging",
        "timestamp": "2029-12-31T20:00:00Z",
        "tags": { "region": "eu" },
        "breadcrumbs": { "values": [
            { "timestamp": "2029-12-30T23:59:59.5Z", "category": "boot", "message": "Started" },
            {
                "timestamp": 1_893_441_599.25,
                "type": "http",
                "level": "warning",
                "data": { "url": "https://bank.example.com", "status_code": 502 },
            },
        ] },
        "request": {
            "method": "POST",
            "url": "https://shop.example.com/pay",
            "query_string": [["step", "confirm"]],
            "headers": { "Accept": "*/*", "X-Empty": "" },
            "cookies": {},
            "data": { "amount": 12.5, "lines": [{ "sku": "tea", "count": 3 }] },
        },
        "user": { "id": 42, "email": "ada@example.com", "username": null, "geo": { "city": "Leeds" } },
        "contexts": {
            "os": { "name": "Linux", "version": "6.12\n" },
            "cloud_resource": {},
            "flag": { "is_on": false, "share": 0 },
        },
        "extra": { "attempt": 3, "cart": { "id": "c-1" } },
    });
    let (_server, _, issue) = open(&event).await;
    for (title, expected) in [
        ("Message", "Payment failed"),
        (
            "Breadcrumbs",
            "30 Dec 23:59:59.500 boot Started 19:59:59.250 http warning status_code 502 url \
            https://bank.example.com",
        ),
        (
            "Request",
            "method POST url https://shop.example.com/pay data amount 12.5 lines \
            [{\"count\":3,\"sku\":\"tea\"}] headers Accept */* query_string step confirm",
        ),
        ("User", "email ada@example.com id 42 geo city Leeds"),
        (
            "Contexts",
            "flag is_on false share 0 os name Linux version 6.12",
        ),
        ("Extra data", "attempt 3 cart id c-1"),
        (
            "Tags",
            "environment staging os Linux 6.12 region eu release shop@1.4.2",
        ),
    ] {
        assert_in_order(&section(&issue, title), &[expected]);
    }
    assert_in_order(
        &section(&issue, "Details"),
        &[
            "Happened 31 Dec 2029, 20:00 UTC",
            "Release shop@1.4.2",
            "Environment staging",
            "Level fatal",
            "Transaction POST /pay",
            "Logger shop.payments",
            "SDK sentry.python 3.0.2",
        ],
    );
    assert_eq!(issue.section("Stack trace"), None);

    let empty = json!({
        "exception": { "values": [] }, "breadcrumbs": { "values": [] }, "request": {}, "user": null,
        "contexts": { "trace": {} }, "extra": [], "tags": {}, "message": "",
    });
    let (_server, _, issue) = open(&empty).await;
    for title in [
        "Message",
        "Stack trace",
        "Breadcrumbs",
        "Request",
        "User",
        "Contexts",
        "Extra data",
        "Tags",
    ] {
        assert_eq!(issue.section(title), None);
    }
}

#[tokio::test]
async fn a_long_trail_of_breadcrumbs_shows_the_latest_and_opens_the_others() {
    let crumbs: Vec<_> = (1..=50)
        .map(|n| json!({ "message": format!("Step {n}.") }))
        .collect();
    let (_server, _, issue) = open(&json!({ "breadcrumbs": crumbs })).await;
    let (_, crumbs) = issue.html.split_once(">Breadcrumbs</h3>").unwrap();
    let (earlier, latest) = crumbs.split_once("</details>").unwrap();
    assert_in_order(earlier, &["30 earlier", "Step 1.", "Step 2.", "Step 30."]);
    assert_in_order(latest, &["Step 31.", "Step 32.", "Step 50."]);
}

/// What differs between SDKs, and is not in what was recorded.
#[tokio::test]
async fn exceptions_and_stack_traces_are_found_wherever_sdks_put_them() {
    let trace = |function: &str| json!({ "frames": [{ "function": function }] });
    let exception = json!({ "type": "E", "value": "broke", "stacktrace": trace("pay") });
    let group = json!([
        { "type": "Second", "mechanism": { "source": "exceptions[1]" } },
        { "type": "Context", "mechanism": { "source": "__context__" } },
        { "type": "First", "mechanism": { "source": "exceptions[0]" } },
        { "type": "Group" },
    ]);
    for (event, expected) in [
        (json!({ "exception": [exception] }), "E broke pay"),
        (json!({ "exception": exception }), "E broke pay"),
        (
            json!({ "message": "It broke", "stacktrace": trace("pay") }),
            "pay",
        ),
        (
            json!({ "message": "It broke", "threads": { "values": [
                { "id": 1, "stacktrace": trace("wait") },
                { "id": 2, "current": true, "stacktrace": trace("pay") },
            ] } }),
            "pay",
        ),
        (
            json!({ "exception": [{ "type": "E" }], "stacktrace": trace("pay") }),
            "E pay",
        ),
        (
            json!({ "exception": group }),
            "Group One of a group First Raised while handling Context One of a group Second",
        ),
    ] {
        let (_server, _, issue) = open(&event).await;
        assert_eq!(section(&issue, "Stack trace"), expected, "{event}");
    }
}

#[tokio::test]
async fn an_event_of_any_shape_opens() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    let odd_frame = json!({
        "function": 17, "filename": [], "lineno": -4, "colno": "x", "in_app": "yes", "vars": [1, [2, 3]],
        "pre_context": [null, 17], "context_line": {}, "post_context": "text",
    });
    let last_line = json!({
        "lineno": u64::MAX, "pre_context": ["a"], "context_line": "b", "post_context": ["c", "d"],
    });
    let first_line = json!({ "lineno": "1", "pre_context": ["a", "b"], "post_context": ["c"] });
    let frames = json!([null, 17, "text", [], odd_frame, last_line, first_line]);
    let odd = [
        json!(null),
        json!(true),
        json!(1e300),
        json!("text"),
        json!([]),
        json!({ "values": 17 }),
        json!({ "values": { "values": [[["a", 1], ["b"]]] } }),
        json!([null, 17, "text", [], {}, ["a", "b"], { "type": [], "value": {}, "stacktrace": 17 }]),
        json!({ "values": [{ "stacktrace": { "frames": 17 }, "mechanism": "text" }] }),
        json!([{ "type": {"a": 1}, "value": 17, "stacktrace": { "frames": frames }, "timestamp": 1e300 }]),
        json!({ "stacktrace": { "frames": frames }, "data": 17, "level": 17, "message": ["a"] }),
    ];
    let parts = [
        "exception",
        "stacktrace",
        "threads",
        "breadcrumbs",
        "request",
        "user",
        "contexts",
        "extra",
        "tags",
        "message",
        "logentry",
        "level",
        "sdk",
        "timestamp",
        "release",
        "environment",
        "platform",
    ];
    let mut number = 0;
    for value in &odd {
        // Each part alone, so that one cannot hide another, and then all of them.
        let mut events: Vec<_> = parts.iter().map(|part| json!({ *part: value })).collect();
        let all: Map<_, _> = parts
            .iter()
            .map(|part| ((*part).to_owned(), value.clone()))
            .collect();
        events.push(all.into());
        for mut event in events {
            number += 1;
            event["fingerprint"] = json!(["odd"]);
            sdk.capture(&event_id(number), &event).await;
        }
    }
    until_processed(&mut browser, &sdk, 9999).await;
    for number in 1..=number {
        for frames in ["", "?frames=own"] {
            let page = browser.open(&format!("{}{frames}", address(number))).await;
            page.shows(&format!("<dt>Event id</dt><dd>{}</dd>", event_id(number)));
            page.shows(">Payload as JSON</a>");
        }
    }
}

/// An Event with `text` wherever an SDK puts what it found in the application.
fn filled_with(text: &str) -> Value {
    let named = json!({ text: text, "nested": { text: [text] } });
    let frame = json!({
        "function": text, "filename": text, "abs_path": format!("/{text}"), "module": text,
        "lineno": 2, "in_app": true, "pre_context": [text], "context_line": text,
        "post_context": [text], "vars": named,
    });
    json!({
        "fingerprint": ["same"],
        "message": text, "level": text, "logger": text, "transaction": text, "platform": text,
        "release": text, "environment": text, "server_name": text,
        "sdk": { "name": text, "version": text },
        "tags": { text: text },
        "exception": [{
            "type": text, "value": text, "mechanism": { "source": text },
            "stacktrace": { "frames": [frame] },
        }, { "type": text, "value": text }],
        "breadcrumbs": [{ "category": text, "level": text, "message": text, "data": named, "timestamp": text }],
        "request": { "url": text, "method": text, "headers": named, "data": text, "cookies": [[text, text]] },
        "user": named, "contexts": { text: named }, "extra": named,
    })
}

/// The preview of an Issue, without the list beside it.
async fn open_preview(browser: &mut Browser, issue: usize) -> Page {
    let address = format!("/projects/1/issues?preview={issue}");
    let mut page = browser.open(&address).await;
    let (_, preview) = page.html.split_once("<aside").unwrap();
    let (preview, _) = preview.split_once("</aside>").unwrap();
    page.html = format!("<aside{preview}</aside>");
    page
}

#[tokio::test]
async fn nothing_that_an_sdk_sends_becomes_a_part_of_the_page() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    let hostile = [
        "</code></pre></dd></title><script>alert(1)</script>",
        "\" onclick=\"alert(1)\" x=\"' onclick='alert(1)",
        "javascript:alert(1)",
        "<a href=javascript:alert(1)>https://example.com</a>",
        "{{ alert(1) }} &lt;script&gt; <!-- <![CDATA[",
    ];
    sdk.capture(&event_id(100), &filled_with("harmless")).await;
    for (number, text) in hostile.iter().enumerate() {
        sdk.capture(&event_id(number), &filled_with(text)).await;
    }
    until_processed(&mut browser, &sdk, 9999).await;

    // Whatever the text is, the page has the same tags with the same attributes.
    let shape = |page: &Page| {
        let tags = page.tags().into_iter().map(|tag| {
            let has_text = |value: &String| value.contains("alert(");
            assert!(!tag.attributes.values().any(has_text), "{tag:?}");
            (tag.name, tag.attributes.into_keys().collect::<Vec<_>>())
        });
        // Those in front of the first section lead to other Events, which not each of them has.
        let tags = tags.skip_while(|(name, _)| name != "h3");
        tags.collect::<Vec<_>>()
    };
    let harmless = browser.open(&address(100)).await;
    for (number, text) in hostile.iter().enumerate() {
        let page = browser.open(&address(number)).await;
        assert_eq!(shape(&page), shape(&harmless), "{text}");
        for title in [
            "Message",
            "Stack trace",
            "Breadcrumbs",
            "Request",
            "User",
            "Contexts",
            "Extra data",
            "Tags",
            "Details",
        ] {
            let shown = section(&page, title);
            assert!(shown.contains(text), "no {text} in {title}: {shown}");
        }
        assert_eq!(page.html.matches("<script").count(), 0);
    }

    // Nor does it become a part of the preview beside the list, which has the latest Event of an Issue.
    for (number, text) in ["harmless"].iter().chain(&hostile).enumerate() {
        let mut event = filled_with(text);
        event["fingerprint"] = json!([number]);
        sdk.capture(&event_id(200 + number), &event).await;
    }
    until_processed(&mut browser, &sdk, 9998).await;
    // Issue 1 has the Events above, and Issue 2 is the marker after them.
    let harmless_preview = open_preview(&mut browser, 3).await;
    for (number, text) in hostile.iter().enumerate() {
        let page = open_preview(&mut browser, 4 + number).await;
        assert_eq!(shape(&page), shape(&harmless_preview), "{text}");
        for title in ["Latest Event", "Message", "Stack trace"] {
            let shown = section(&page, title);
            assert!(shown.contains(text), "no {text} in {title}: {shown}");
        }
    }

    // Opened by itself, the payload is nothing but JSON either.
    let payload = browser
        .open(&harmless.link("Payload as JSON").unwrap())
        .await;
    assert_eq!(payload.headers["content-type"], "application/json");
    assert_eq!(payload.headers["x-content-type-options"], "nosniff");
    let policy = payload.headers["content-security-policy"].to_str().unwrap();
    assert!(policy.starts_with("default-src 'none';") && !policy.contains("script-src"));
    let payload: Value = serde_json::from_str(&payload.html).unwrap();
    assert_eq!(payload, filled_with("harmless"));
}

#[tokio::test]
async fn an_event_of_a_megabyte_gives_a_page_that_can_be_used() {
    let many = |count: usize, value: Value| Value::Array(vec![value; count]);
    let named = |count: usize, value: Value| -> Value {
        let values = (0..count).map(|n| (format!("k{n}"), value.clone()));
        values.collect::<Map<_, _>>().into()
    };
    // Written with a line for each value, this would be a hundred times as long.
    let mut deep = many(400_000, json!(1));
    for _ in 0..100 {
        deep = json!([deep]);
    }
    let long = "<".repeat(900_000);
    let trace = |frames: Value| json!([{ "type": "E", "stacktrace": { "frames": frames } }]);
    let source = json!({
        "function": "f", "lineno": 9, "in_app": true, "context_line": "<".repeat(900),
        "pre_context": many(40, json!("<<<<")), "vars": named(20, json!("<".repeat(400))),
    });
    for (what, event) in [
        (
            "frames",
            json!({ "exception": trace(many(50_000, json!({ "lineno": 1 }))) }),
        ),
        (
            "full frames",
            json!({ "exception": trace(many(90, source)) }),
        ),
        (
            "exceptions",
            json!({ "exception": many(60_000, json!({ "type": "E" })) }),
        ),
        (
            "a variable",
            json!({ "exception": trace(json!([{ "vars": { "a": long } }])) }),
        ),
        (
            "a line",
            json!({ "exception": trace(json!([{ "context_line": long }])) }),
        ),
        (
            "lines",
            json!({ "exception": trace(json!([{ "post_context": many(200_000, json!("")) }])) }),
        ),
        ("an exception", json!({ "exception": [{ "type": long }] })),
        ("a message", json!({ "message": long })),
        (
            "breadcrumbs",
            json!({ "breadcrumbs": many(60_000, json!({ "type": "a" })) }),
        ),
        (
            "contexts",
            json!({ "contexts": named(40_000, json!({ "a": 1 })) }),
        ),
        ("extra", json!({ "extra": named(80_000, json!(1)) })),
        ("depth", json!({ "extra": { "deep": deep } })),
        ("a body", json!({ "request": { "data": long } })),
    ] {
        assert!(event.to_string().len() < 1024 * 1024, "{what}");
        let (_server, mut browser, issue) = open(&event).await;
        let size = issue.html.len();
        assert!(size < 2_500_000, "{what}: {size}");
        // It says that there is more, and where.
        issue.shows("only in the payload");
        let payload = browser.open(&issue.link("Payload as JSON").unwrap()).await;
        assert_eq!(payload.html, event.to_string(), "{what}");
    }
}

#[tokio::test]
async fn an_event_opens_without_its_file_or_with_a_damaged_one() {
    let event = json!({ "message": "It broke", "release": "1.0", "tags": { "region": "eu" } });
    let (server, mut browser, issue) = open(&event).await;
    let payload = issue.link("Payload as JSON").unwrap();
    let file = format!("events/p1/2030-01-01/{}.json.gz", event_id(1));
    let file = server.data_dir().join(file);
    let whole = fs::read(&file).unwrap();
    let mut changed = whole.clone();
    changed[whole.len() / 2] ^= 0xff;
    let damaged = [&whole[..whole.len() / 2], &changed, b"not gzip", b""];
    for damaged in damaged.map(Some).into_iter().chain([None]) {
        match damaged {
            Some(bytes) => fs::write(&file, bytes).unwrap(),
            None => fs::remove_file(&file).unwrap(),
        }
        let page = browser.open(&address(1)).await;
        page.shows("<h1>It broke</h1>");
        page.shows("cannot be read.");
        assert_in_order(&section(&page, "Details"), &["Release 1.0"]);
        assert_in_order(&section(&page, "Tags"), &["region eu"]);
        assert_eq!(page.link("Payload as JSON"), None);
        assert_eq!(browser.open(&payload).await.status, 404);
    }
}

#[tokio::test]
async fn the_events_of_real_sdks_show_what_they_carried() {
    for app in apps() {
        let server = TestServer::start().await;
        let (mut browser, _) = set_up(&server).await;
        let sdk = Sdk::new(&create_project(&mut browser, "Shop").await);
        for request in app.captures().iter().filter(|it| it.step == Step::Event) {
            assert_eq!(request.send(&sdk).await.status, 200, "{}", app.name);
        }
        let issue = open_until_it_shows(&mut browser, "/projects/1/issues/1", "Event id").await;
        let stack = section(&issue, "Stack trace");
        // Each application fails to find a price, which has a cause.
        let (reported, cause) = stack.split_once("Caused by").expect(&app.name);
        assert!(reported.contains("order 17 has no price"), "{stack}");
        assert!(!cause.contains("order 17 has no price"), "{stack}");
        assert_in_order(
            &section(&issue, "Breadcrumbs"),
            &["cart", "Opened the cart"],
        );
        assert_in_order(&section(&issue, "User"), &["email ada@example.com id 42"]);
        assert!(
            section(&issue, "Contexts").contains("trace_id"),
            "{}",
            app.name
        );
        assert_in_order(
            &section(&issue, "Details"),
            &["SDK", &app.sdk.name, &app.sdk.version],
        );
    }
}
