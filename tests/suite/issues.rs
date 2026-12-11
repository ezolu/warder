//! Events, from the SDK that sends them to the Issue on a page.

use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::Read,
    os::unix::fs::PermissionsExt,
    time::Duration,
};

use flate2::read::GzDecoder;
use serde_json::{Value, json};

use crate::support::{
    browser::{Browser, Page},
    people::set_up,
    sdk::{KeyIn, Sdk, answer, create_project, envelope, event_id, open_until_it_shows},
    server::TestServer,
    soon,
};

/// The title and the number of Events of each Issue in the list, as the page writes them.
fn listed(issues: &Page) -> Vec<(String, String)> {
    let (_, rows) = issues
        .html
        .split_once("<ul class=\"rows issues\">")
        .unwrap();
    let rows = rows.split("<li>").skip(1);
    rows.map(|row| {
        let mut bold = row.split("<b>").skip(1);
        let mut next = || {
            bold.next()
                .unwrap()
                .split("</b>")
                .next()
                .unwrap()
                .to_owned()
        };
        (next(), next())
    })
    .collect()
}

#[track_caller]
fn assert_listed(issues: &Page, expected: &[(&str, &str)]) {
    let listed = listed(issues);
    let listed: Vec<_> = listed
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    assert_eq!(listed, expected);
}

/// The JSON of the Event on the page `issue`, which leads there.
async fn payload(browser: &mut Browser, issue: &Page) -> Value {
    let payload = browser.open(&issue.link("Payload as JSON").unwrap()).await;
    serde_json::from_str(&payload.html).unwrap()
}

#[tokio::test]
async fn an_event_sent_by_an_sdk_becomes_an_issue() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    let nothing = browser.open("/projects/1/issues").await;
    nothing.shows("No Issues yet");

    let event = json!({
        "timestamp": "2029-12-31T23:58:00Z",
        "platform": "python",
        "release": "checkout@1.4.0",
        "environment": "staging",
        "tags": { "region": "eu <west>" },
        "contexts": { "trace": { "trace_id": "4bf92f3577b34da6a3ce929d0e0e4736" } },
        "exception": { "values": [{ "type": "ValueError", "value": "no price for <b>tea</b>" }] },
    });
    sdk.capture(&event_id(1), &event).await;

    let title = "ValueError: no price for &#60;b&#62;tea&#60;/b&#62;";
    let issues = open_until_it_shows(&mut browser, "/projects/1/issues", title).await;
    assert_listed(&issues, &[(title, "1 Event")]);
    issues.shows("First seen 31 Dec 2029, 23:58 UTC");
    issues.shows("Last seen 31 Dec 2029, 23:58 UTC");
    let preview = browser.open(&issues.issues()[0].link).await;

    let issue = browser.open(&preview.link("Open Issue").unwrap()).await;
    issue.shows(&format!("<h1>{title}</h1>"));
    for text in [
        "<b>1 Event</b>",
        "First seen 31 Dec 2029, 23:58 UTC",
        &format!("<dt>Event id</dt><dd>{}</dd>", event_id(1)),
        "<dt>Release</dt><dd>checkout@1.4.0</dd>",
        "<dt>Environment</dt><dd>staging</dd>",
        "<dt>Trace id</dt><dd>4bf92f3577b34da6a3ce929d0e0e4736</dd>",
        "<dt>region</dt><dd>eu &#60;west&#62;</dd>",
    ] {
        issue.shows(text);
    }
    assert_eq!(payload(&mut browser, &issue).await, event);
}

#[tokio::test]
async fn the_key_comes_from_a_header_the_query_or_the_envelope_and_must_be_the_projects() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    let other = Sdk::new(&create_project(&mut browser, "Storefront").await);
    let mut wrong_project = sdk.clone();
    wrong_project.dsn.set_path("/2");
    let mut no_project = sdk.clone();
    no_project.dsn.set_path("/99");
    let mut not_a_number = sdk.clone();
    not_a_number.dsn.set_path("/checkout");
    let mut no_such_key = sdk.clone();
    no_such_key.dsn.set_username(&"0".repeat(32)).unwrap();

    for (number, key_in) in [KeyIn::Header, KeyIn::Query, KeyIn::Envelope]
        .into_iter()
        .enumerate()
    {
        for wrong in [&wrong_project, &no_project, &not_a_number, &no_such_key] {
            let refused = envelope(&event_id(99), &json!({ "message": "Refused" }));
            let answer = wrong.send_with(key_in, &refused).await;
            assert_eq!(answer.status, 403, "{key_in:?} {}", wrong.dsn);
            assert!(answer.headers.contains_key("x-sentry-error"));
        }
        let accepted = envelope(&event_id(number), &json!({ "message": "Accepted" }));
        let answer = sdk.send_with(key_in, &accepted).await;
        assert_eq!(answer.status, 200, "{key_in:?}");
    }
    let without = envelope(&event_id(99), &json!({ "message": "Refused" }));
    assert_eq!(sdk.send_with(KeyIn::Nothing, &without).await.status, 403);
    assert_eq!(sdk.send_with(KeyIn::Nothing, "nonsense").await.status, 403);

    // Some SDKs use the standard header, and some proxies put something else there.
    let key = sdk.dsn.username();
    let fourth = envelope(&event_id(3), &json!({ "message": "Accepted" }));
    let standard = reqwest::Client::new().post(sdk.address()).header(
        "authorization",
        format!("Sentry sentry_version=7,sentry_key={key}"),
    );
    assert_eq!(answer(standard.body(fourth)).await.status, 200);
    let fifth = envelope(&event_id(4), &json!({ "message": "Accepted" }));
    let proxied = reqwest::Client::new()
        .post(sdk.address_with_key())
        .header("authorization", "Basic YTpi");
    assert_eq!(answer(proxied.body(fifth)).await.status, 200);

    let issues = open_until_it_shows(&mut browser, "/projects/1/issues", "5 Events").await;
    assert_listed(&issues, &[("Accepted", "5 Events")]);
    other
        .capture(&event_id(1), &json!({ "message": "Its own" }))
        .await;
    let issues = open_until_it_shows(&mut browser, "/projects/2/issues", "Its own").await;
    assert_listed(&issues, &[("Its own", "1 Event")]);
    // An Issue opens only in its own Project.
    for address in [
        "/projects/2/issues/1",
        "/projects/1/issues/2",
        "/projects/1/issues/x",
    ] {
        assert_eq!(browser.open(address).await.status, 404, "{address}");
    }
}

#[tokio::test]
async fn a_key_that_is_rotated_or_revoked_stops_at_once() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let settings = create_project(&mut browser, "Checkout").await;
    let first = Sdk::new(&settings);
    let sent = envelope(&event_id(1), &json!({ "message": "It broke" }));
    assert_eq!(first.send(&sent).await.status, 200);

    let settings = browser.submit(&settings, "Rotate key", &[]).await;
    let second = Sdk::new(&settings);
    assert_eq!(first.send(&sent).await.status, 403);
    assert_eq!(second.send(&sent).await.status, 200);

    let settings = browser.submit(&settings, "Revoke key", &[]).await;
    assert_eq!(second.send(&sent).await.status, 403);

    let settings = browser.submit(&settings, "Create key", &[]).await;
    assert_eq!(Sdk::new(&settings).send(&sent).await.status, 200);
    for revoked in [first, second] {
        assert_eq!(revoked.send(&sent).await.status, 403);
    }
}

#[tokio::test]
async fn an_envelope_that_cannot_be_read_is_refused_and_the_next_one_is_taken() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    let id = event_id(1);
    let large = envelope(&id, &json!({ "message": "a".repeat(1024 * 1024) }));
    let twice = envelope(&id, &json!({})) + "{\"type\":\"event\"}\n{}\n";
    for (wrong, status) in [
        ("", 400),
        ("nonsense", 400),
        ("{}\nnonsense\n", 400),
        ("{}\n{\"length\":2}\n{}\n", 400),
        ("{}\n{\"type\":\"event\",\"length\":3}\n{}", 400),
        ("{}\n{\"type\":\"event\",\"length\":1}\n{}\n", 400),
        ("{}\n{\"type\":\"event\"}\n{\"message\":\n", 400),
        ("{}\n{\"type\":\"event\"}\n[]\n", 400),
        (
            "{\"event_id\":\"../../x\"}\n{\"type\":\"event\"}\n{}\n",
            400,
        ),
        (&twice, 400),
        (&large, 413),
    ] {
        let answer = sdk.send(wrong).await;
        assert_eq!(answer.status, status, "{:.80}", wrong);
        assert!(answer.headers.contains_key("x-sentry-error"));
    }
    let too_large = " ".repeat(20 * 1024 * 1024 + 1);
    assert_eq!(sdk.send(&too_large).await.status, 413);
    let encoded = reqwest::Client::new()
        .post(sdk.address_with_key())
        .header("content-encoding", "zstd");
    assert_eq!(answer(encoded.body("x")).await.status, 415);

    // As other SDKs frame it: no length, an id with dashes or only in the Event, no end of line.
    for right in [
        "{\"event_id\":\"F7381C23-f569-4f8c-88a4-94c8b0b66fd7\"}\n{\"type\":\"event\"}\n{\"message\":\"Read\"}\n\n",
        "{}\n{\"type\":\"event\",\"length\":64}\n{\"event_id\":\"00000000000000000000000000000002\",\"message\":\"Read\"}",
        "{}\n{\"type\":\"event\"}\n{\"message\":\"Read\"}",
    ] {
        let answer = sdk.send(right).await;
        assert_eq!(answer.status, 200, "{right}: {answer:?}");
    }
    let issues = open_until_it_shows(&mut browser, "/projects/1/issues", "3 Events").await;
    assert_listed(&issues, &[("Read", "3 Events")]);
}

#[tokio::test]
async fn an_event_is_stored_whatever_else_is_in_its_envelope() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    let alone = envelope(&event_id(1), &json!({ "message": "It broke" }));
    let (header, event) = alone.split_once('\n').unwrap();
    let mixed = format!(
        "{header}\n{{\"type\":\"attachment\",\"length\":5}}\n\n{{}}\n\n\n{event}{{\"type\":\"session\"}}\n{{}}\n"
    );
    assert_eq!(sdk.send(&mixed).await.status, 200);
    let nothing_stored = "{}\n{\"type\":\"session\"}\n{}\n";
    assert_eq!(sdk.send(nothing_stored).await.status, 200);
    let issues = open_until_it_shows(&mut browser, "/projects/1/issues", "It broke").await;
    assert_listed(&issues, &[("It broke", "1 Event")]);
}

/// Each example in the file is one Issue, with the title of its first Event. A change that fails
/// this would split or join Issues that people already know: it needs a new version of Grouping.
#[tokio::test]
async fn grouping_gives_the_same_issues_as_ever() {
    #[derive(serde::Deserialize)]
    struct Example {
        why: String,
        title: String,
        events: Vec<Value>,
    }
    let examples = include_str!("../fixtures/grouping/version-1.json");
    let examples: Vec<Example> = serde_json::from_str(examples).unwrap();
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);

    let mut number = 0;
    let mut expected = Vec::new();
    for example in examples.iter().rev() {
        for event in &example.events {
            number += 1;
            sdk.capture(&event_id(number), event).await;
        }
        let count = example.events.len();
        let events = format!("{count} Event{}", if count == 1 { "" } else { "s" });
        expected.push((example.title.clone(), events, &example.why));
    }
    let last = json!({ "message": "The last one" });
    sdk.capture(&event_id(0), &last).await;

    let issues = open_until_it_shows(&mut browser, "/projects/1/issues", "The last one").await;
    let mut listed: BTreeSet<_> = listed(&issues).into_iter().collect();
    for (title, events, why) in expected {
        let found = listed.remove(&(title.clone(), events.clone()));
        assert!(found, "{why}: no {title:?} with {events} in {listed:#?}");
    }
    assert_eq!(listed.len(), 1, "{listed:#?}");
}

#[tokio::test]
async fn an_event_that_is_sent_again_is_counted_once_in_its_project() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    let other = Sdk::new(&create_project(&mut browser, "Storefront").await);
    let first = json!({ "message": "It broke", "extra": { "sent": "first" } });
    let again = json!({ "message": "It broke", "extra": { "sent": "again" } });
    let other_text = json!({ "message": "Not the same at all" });

    // At the same time, while the first is stored, and a day later after a restart.
    let envelopes = [&first, &again].map(|event| envelope(&event_id(1), event));
    sdk.capture(&event_id(1), &first).await;
    let (one, two) = tokio::join!(sdk.send(&envelopes[1]), sdk.send(&envelopes[1]));
    assert_eq!((one.status, two.status), (200, 200));
    open_until_it_shows(&mut browser, "/projects/1/issues", "It broke").await;
    sdk.capture(&event_id(1), &other_text).await;
    other.capture(&event_id(1), &first).await;
    let key = sdk.dsn.username().to_owned();

    let stopped = server.stop().await;
    stopped.clock.advance(Duration::from_secs(24 * 60 * 60));
    let server = stopped.start().await;
    let mut browser = browser.on(&server);
    let sdk = Sdk::with_dsn(&format!("http://{key}@{}/1", server.address()));
    sdk.capture(&event_id(1), &again).await;
    // They are processed in order, so once this shows, the others were.
    sdk.capture(&event_id(2), &json!({ "message": "The last one" }))
        .await;

    let issues = open_until_it_shows(&mut browser, "/projects/1/issues", "The last one").await;
    assert_listed(
        &issues,
        &[("The last one", "1 Event"), ("It broke", "1 Event")],
    );
    let issue = browser.open("/projects/1/issues/1").await;
    assert_eq!(payload(&mut browser, &issue).await, first);
    let issues = open_until_it_shows(&mut browser, "/projects/2/issues", "It broke").await;
    assert_listed(&issues, &[("It broke", "1 Event")]);
}

#[tokio::test]
async fn an_issue_shows_when_its_events_happened_and_the_latest_of_them() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    // 2029-12-31 at 20:00, 23:30 and 18:15, in the ways that SDKs write it.
    for (number, timestamp) in [
        json!("2029-12-31T20:00:00"),
        json!(1_893_454_200.25),
        json!("2029-12-31T19:15:00.5+01:00"),
    ]
    .iter()
    .enumerate()
    {
        let event = json!({ "message": "It broke", "timestamp": timestamp });
        sdk.capture(&event_id(number), &event).await;
    }
    let issues = open_until_it_shows(&mut browser, "/projects/1/issues", "3 Events").await;
    issues.shows("First seen 31 Dec 2029, 18:15 UTC");
    issues.shows("Last seen 31 Dec 2029, 23:30 UTC");
    let issue = browser.open("/projects/1/issues/1").await;
    issue.shows(&format!("<dt>Event id</dt><dd>{}</dd>", event_id(1)));

    // Without a time that can be right, it is when the Event arrived.
    server.clock.advance(Duration::from_secs(60));
    for (number, timestamp) in [json!("2031-01-01T00:00:00Z"), json!("soon"), json!(1e300)]
        .iter()
        .enumerate()
    {
        let event = json!({ "message": "Other", "timestamp": timestamp });
        sdk.capture(&event_id(10 + number), &event).await;
    }
    let issues = open_until_it_shows(&mut browser, "/projects/1/issues", "Other").await;
    assert_eq!(listed(&issues)[0].0, "Other");
    let issue = open_until_it_shows(&mut browser, "/projects/1/issues/2", "3 Events").await;
    issue.shows("First seen 1 Jan 2030, 00:01 UTC · Last seen 1 Jan 2030, 00:01 UTC");
}

#[tokio::test]
async fn an_event_has_the_tags_the_application_set_and_those_made_from_the_rest() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    let pairs = json!({
        "message": "Pairs",
        "tags": [["region", "eu"], ["attempt", 3], ["odd"], "odd", ["nested", {}]],
    });
    sdk.capture(&event_id(1), &pairs).await;
    let mut many: serde_json::Map<_, _> = (0..120)
        .map(|n| (format!("tag-{n:03}"), json!(true)))
        .collect();
    many.insert("os".to_owned(), json!("overruled"));
    many.insert("a-long-one".to_owned(), json!("a".repeat(2049)));
    let map = json!({
        "message": "Map",
        "tags": many,
        "release": "1.0",
        "server_name": "web-1",
        "request": { "url": "https://example.com/cart" },
        "contexts": { "os": { "name": "Linux", "version": "6.1" }, "browser": { "name": "Firefox" } },
        "user": { "id": 42, "email": "amira@example.com" },
    });
    sdk.capture(&event_id(2), &map).await;
    open_until_it_shows(&mut browser, "/projects/1/issues", "Map").await;

    let tags = |issue: &Page| {
        let (_, tags) = issue.html.split_once(">Tags</h3>").unwrap();
        let tags = tags.split("</dl>").next().unwrap();
        let tags = tags.split("<dt>").skip(1);
        tags.map(|tag| {
            tag.trim_end()
                .replace("</dt><dd>", "=")
                .replace("</dd>", "")
        })
        .collect::<Vec<_>>()
    };
    let issue = browser.open("/projects/1/issues/1").await;
    assert_eq!(tags(&issue), ["attempt=3", "region=eu"]);
    let tags = tags(&browser.open("/projects/1/issues/2").await);
    assert_eq!(tags.len(), 100);
    for tag in [
        "browser=Firefox",
        "os=Linux 6.1",
        "release=1.0",
        "server_name=web-1",
        "url=https://example.com/cart",
        "user=42",
        "tag-093=true",
    ] {
        assert!(tags.iter().any(|it| it == tag), "no {tag} in {tags:?}");
    }
}

#[tokio::test]
async fn a_payload_is_a_gzip_file_in_the_directory_of_its_project() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    create_project(&mut browser, "Checkout").await;
    let sdk = Sdk::new(&create_project(&mut browser, "Storefront").await);
    // Exactly what was sent, spaces and all.
    let sent = "{ \"message\" : \"It broke\",  \"b\": 1, \"a\": 2 }";
    let id = event_id(1);
    let envelope = format!("{{\"event_id\":\"{id}\"}}\n{{\"type\":\"event\"}}\n{sent}\n");
    assert_eq!(sdk.send(&envelope).await.status, 200);
    open_until_it_shows(&mut browser, "/projects/2/issues", "It broke").await;

    let mut path = server.data_dir().join("events");
    assert_eq!(fs::read_dir(&path).unwrap().count(), 1);
    for part in ["p2", "2030-01-01", &format!("{id}.json.gz")] {
        let mode = path.metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "{path:?} is {mode:o}");
        path.push(part);
    }
    let mode = path.metadata().unwrap().permissions().mode();
    assert_eq!(mode & 0o077, 0, "{path:?} is {mode:o}");
    let mut payload = String::new();
    let mut file = GzDecoder::new(File::open(&path).unwrap());
    file.read_to_string(&mut payload).unwrap();
    assert_eq!(payload, sent);

    // Without the file, the Issue can still be read.
    fs::remove_file(path).unwrap();
    let issue = browser.open("/projects/2/issues/1").await;
    issue.shows("<h1>It broke</h1>");
    issue.shows("cannot be read.");
}

#[tokio::test]
async fn an_sdk_sends_to_warder_behind_a_proxy_and_below_a_path() {
    let server = TestServer::start_at("https://example.com/tools/warder").await;
    let (mut browser, dashboard) = set_up(&server).await;
    let fields = [("name", "Checkout")];
    let settings = browser.submit(&dashboard, "Create Project", &fields).await;
    let key = Sdk::new(&settings).dsn.username().to_owned();
    // Some proxies pass the path on, and some remove it.
    for (number, path) in ["/tools/warder", ""].into_iter().enumerate() {
        let dsn = format!("http://{key}@{}{path}/1", server.address());
        let event = json!({ "message": "It broke" });
        Sdk::with_dsn(&dsn).capture(&event_id(number), &event).await;
    }
    let address = "/tools/warder/projects/1/issues";
    open_until_it_shows(&mut browser, address, "2 Events").await;
}

#[tokio::test]
async fn events_are_processed_with_nothing_to_wait_for_before_or_after() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    let sending = (0..100).map(|number| {
        let sdk = sdk.clone();
        tokio::spawn(async move {
            let event = json!({ "message": format!("It broke {number} times") });
            sdk.capture(&event_id(number), &event).await;
        })
    });
    for sent in sending.collect::<Vec<_>>() {
        sent.await.unwrap();
    }
    // The clock stands still, so nothing here waited for a time to come.
    open_until_it_shows(&mut browser, "/projects/1/issues", "100 Events").await;
    assert_eq!(server.clock.deadlines(), []);
}

#[tokio::test]
async fn an_event_that_cannot_be_stored_waits_and_is_tried_again() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    // In the way of the directory for payloads.
    let in_the_way = server.data_dir().join("events");
    fs::write(&in_the_way, "").unwrap();
    sdk.capture(&event_id(1), &json!({ "message": "It broke" }))
        .await;
    let next_try = soon(server.clock.next_deadline()).await;
    assert_eq!(next_try.to_string(), "2030-01-01T00:00:10Z");
    let issues = browser.open("/projects/1/issues").await;
    issues.shows("No Issues yet");

    fs::remove_file(in_the_way).unwrap();
    server.clock.advance(Duration::from_secs(10));
    let issues = open_until_it_shows(&mut browser, "/projects/1/issues", "It broke").await;
    assert_listed(&issues, &[("It broke", "1 Event")]);
    assert_eq!(server.clock.deadlines(), []);
}
