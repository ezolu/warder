//! What SDKs send beside plain Events, and what they are answered.

use std::time::Duration;

use async_compression::{
    brotli::EncoderParams,
    tokio::write::{BrotliEncoder, GzipEncoder, ZlibEncoder},
};
use reqwest::Method;
use rusqlite::Connection;
use serde_json::{Value, json};
use tokio::io::{AsyncWrite, AsyncWriteExt};
use url::Url;

use crate::support::{
    people::set_up,
    sdk::{KeyIn, Sdk, answer, create_project, envelope, event_id, open_until_it_shows},
    server::TestServer,
};

const MB: usize = 1024 * 1024;

#[tokio::test]
async fn an_event_is_stored_although_some_text_in_it_was_cut_within_a_character() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    // JavaScript counts an emoji as two characters, and writes half of one as an escape.
    let header = r#"{"event_id":"ID","trace":{"transaction":"/\ud83d"}}"#;
    for (number, (sent, shown)) in [
        (&br#"cut \ud83d"#[..], "cut \u{fffd}"),
        (br#"\ude00 rest"#, "\u{fffd} rest"),
        (br#"\ud83d\ud83d\ude00"#, "\u{fffd}\u{1f600}"),
        (br#"\uD83D\n \\ud83d"#, "\u{fffd}\n \\ud83d"),
        (b"bytes \xf0\x9f", "bytes \u{fffd}"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut envelope = header.replace("ID", &event_id(number)).into_bytes();
        envelope.extend_from_slice(b"\n{\"type\":\"event\"}\n{\"message\":\"");
        envelope.extend_from_slice(sent);
        envelope.extend_from_slice(b"\"}\n");
        let answer = sdk.send(envelope).await;
        assert_eq!(answer.status, 200, "{shown:?}: {answer:?}");
        let address = format!("/projects/1/issues/{}", number + 1);
        let issue = open_until_it_shows(&mut browser, &address, "Event id").await;
        let shown: Vec<_> = shown.split_whitespace().collect();
        assert_eq!(issue.section("Message"), Some(shown.join(" ")));
    }
}

/// `text` in the encoding that `Content-Encoding` calls `name`.
async fn encoded(name: &str, text: &[u8]) -> Vec<u8> {
    let mut encoded = Vec::new();
    match name {
        "br" => write_all(BrotliEncoder::new(&mut encoded), text).await,
        "deflate" => write_all(ZlibEncoder::new(&mut encoded), text).await,
        _ => write_all(GzipEncoder::new(&mut encoded), text).await,
    }
    encoded
}

async fn write_all(mut encoder: impl AsyncWrite + Unpin, text: &[u8]) {
    encoder.write_all(text).await.unwrap();
    encoder.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_compressed_body_is_read_in_each_encoding_that_sdks_use() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    // More than is received or decompressed at once.
    let noise: String = (0..40_000).map(|number| format!("{number:x},")).collect();
    let event = json!({ "message": "It broke", "extra": { "noise": noise } });
    for (number, name) in ["gzip", "deflate", "br", "GZIP"].into_iter().enumerate() {
        let envelope = envelope(&event_id(number), &event);
        let body = encoded(name, envelope.as_bytes()).await;
        let send = async |body: &[u8]| {
            let request = sdk.post().header("content-encoding", name);
            answer(request.body(body.to_owned())).await.status
        };
        assert_eq!(send(&body[..body.len() / 2]).await, 400, "half of {name}");
        assert_eq!(send(b"not compressed").await, 400, "not {name}");
        assert_eq!(send(&body).await, 200, "{name}");
    }
    // Not compressed, whatever some SDKs write there.
    for (number, name) in ["", "identity", "utf-8"].into_iter().enumerate() {
        let request = sdk.post().header("content-encoding", name);
        let request = request.body(envelope(&event_id(10 + number), &event));
        assert_eq!(answer(request).await.status, 200, "{name:?}");
    }
    for name in ["zstd", "gzip, br"] {
        let request = sdk.post().header("content-encoding", name);
        assert_eq!(answer(request.body("x")).await.status, 415, "{name}");
    }
    open_until_it_shows(&mut browser, "/projects/1/issues", "7 Events").await;
}

#[tokio::test]
async fn a_small_body_that_expands_enormously_is_refused() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    let start =
        b"{}\n{\"type\":\"event\"}\n{\"message\":\"It broke\"}\n{\"type\":\"attachment\"}\n";
    for name in ["gzip", "deflate", "br"] {
        for (size, status) in [(20 * MB, 200), (20 * MB + 1, 413), (100 * MB, 413)] {
            let mut envelope = start.to_vec();
            envelope.resize(size, b'a');
            let body = encoded(name, &envelope).await;
            assert!(body.len() < size / 500, "{name}: {}", body.len());
            let request = sdk.post().header("content-encoding", name);
            let answer = answer(request.body(body)).await;
            assert_eq!(answer.status, status, "{name} {size}: {answer:?}");
        }
    }
    let issues = open_until_it_shows(&mut browser, "/projects/1/issues", "3 Events").await;
    issues.shows("It broke");
}

#[tokio::test]
async fn an_item_that_is_too_large_does_not_cost_the_others() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    let mut number = 0;
    for with_length in [true, false] {
        // An item of exactly `size` bytes, which holds `text`.
        let item = |kind: &str, size: usize, text: &str| {
            let mut payload = format!("{{\"message\":\"{text}\",\"items\":[],\"more\":\"");
            payload += &"a".repeat(size - payload.len() - 2);
            payload += "\"}";
            let header = match with_length {
                true => json!({ "type": kind, "length": size }),
                false => json!({ "type": kind }),
            };
            format!("{header}\n{payload}\n")
        };
        let small = item("event", 100, "Small");
        let large = item("event", MB, "Large");
        let too_large = item("event", MB + 1, "Too large");
        let logs = item("log", 2 * MB, "");
        let too_many_logs = item("log", 2 * MB + 1, "");
        for (items, status, event_is_taken) in [
            (vec![&large], 200, true),
            (vec![&too_large], 413, false),
            (vec![&logs], 200, false),
            (vec![&too_many_logs], 413, false),
            (vec![&too_large, &logs], 413, false),
            (vec![&logs, &large], 200, true),
            (vec![&too_many_logs, &small], 413, true),
            (vec![&small, &too_many_logs], 413, true),
        ] {
            number += 1;
            let id = event_id(number);
            let mut envelope = format!("{{\"event_id\":\"{id}\"}}\n");
            envelope.extend(items.iter().map(|item| item.as_str()));
            let answer = sdk.send(envelope).await;
            assert_eq!(answer.status, status, "{number}");
            assert_eq!(answer.headers.contains_key("x-sentry-error"), status != 200);
            // The id says that the Event was taken, whatever else was not.
            let body: Value = serde_json::from_str(&answer.body).unwrap();
            assert_eq!(body.get("id"), event_is_taken.then(|| json!(id)).as_ref());
        }
    }
    sdk.capture(&event_id(0), &json!({ "message": "The last one" }))
        .await;
    let issues = open_until_it_shows(&mut browser, "/projects/1/issues", "The last one").await;
    assert_eq!(
        issues
            .issues()
            .iter()
            .filter(|issue| issue.events == "4 Events")
            .count(),
        2,
        "Small and Large"
    );
    assert!(!issues.html.contains("Too large"));
}

#[tokio::test]
async fn a_body_that_needs_much_memory_to_decompress_is_refused() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    // Two to the power of this many bytes. SDKs use 22.
    for (window, status) in [
        (10, 200),
        (16, 200),
        (17, 200),
        (22, 200),
        (23, 415),
        (24, 415),
    ] {
        let mut body = Vec::new();
        let params = EncoderParams::default().window_size(window);
        let encoder = BrotliEncoder::with_params(&mut body, params);
        let event = json!({ "message": "It broke", "extra": "a".repeat(100_000) });
        write_all(encoder, envelope(&event_id(1), &event).as_bytes()).await;
        let request = sdk.post().header("content-encoding", "br").body(body);
        assert_eq!(answer(request).await.status, status, "{window}");
    }
}

/// What SDKs are told to stop sending, for a day.
const STOP_LIST: &str = "86400:transaction;span;replay;profile;profile_chunk;profile_chunk_ui;\
    metric_bucket;metric;trace_metric;session;attachment;feedback:organization:unsupported";

#[tokio::test]
async fn an_sdk_is_told_to_stop_only_when_it_sent_something_to_stop() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    let mut number = 0;
    for (stopped, kinds) in [
        (
            true,
            &[
                "transaction",
                "span",
                "replay_event",
                "replay_recording",
                "replay_video",
                "profile",
                "profile_chunk",
                "statsd",
                "metric_buckets",
                "metric",
                "trace_metric",
                "session",
                "sessions",
                "attachment",
                "feedback",
            ][..],
        ),
        (
            false,
            &["log", "check_in", "client_report", "user_report", "new"],
        ),
    ] {
        for kind in kinds {
            number += 1;
            let item = match *kind {
                "log" => "{\"type\":\"log\"}\n{\"items\":[]}\n".to_owned(),
                "check_in" => {
                    let check_in = json!({ "monitor_slug": "backup", "status": "ok" });
                    format!("{{\"type\":\"check_in\"}}\n{check_in}\n")
                }
                // Not JSON, and with a line break in it, as a recording has.
                kind => format!("{{\"type\":\"{kind}\",\"length\":4}}\n\n{{\0\n\n"),
            };
            let event = envelope(&event_id(number), &json!({ "message": "It broke" }));
            let (header, event) = event.split_once('\n').unwrap();
            for envelope in [
                format!("{header}\n{item}{event}"),
                format!("{header}\n{event}{item}"),
                format!("{{}}\n{item}"),
            ] {
                let answer = sdk.send(envelope).await;
                assert_eq!(answer.status, 200, "{kind}");
                let limits = answer.header("x-sentry-rate-limits");
                assert_eq!(limits, stopped.then_some(STOP_LIST), "{kind}");
            }
        }
    }
    open_until_it_shows(&mut browser, "/projects/1/issues", "20 Events").await;
}

/// `answer` checks the rules that hold for each. This goes through every kind there is.
#[tokio::test]
async fn every_kind_of_answer_follows_the_rules_for_headers() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    let client = reqwest::Client::new();
    let event = r#"{"message":"It broke"}"#;
    let event_item = format!("{{\"type\":\"event\"}}\n{event}\n");
    let good = format!("{{}}\n{event_item}");
    let large_event = format!("{{\"message\":\"{}\"}}", "a".repeat(MB));
    let large = format!("{{}}\n{{\"type\":\"event\"}}\n{large_event}\n");
    let stopped = format!("{good}{{\"type\":\"session\"}}\n{{}}\n");
    let huge = " ".repeat(20 * MB + 1);

    let envelopes = sdk.address_with_key();
    let mut store = sdk.store_address();
    store.set_query(envelopes.query());
    let api = |path: &str| server.url(&format!("/api/{path}")).parse().unwrap();
    let mut revoked = envelopes.clone();
    revoked.set_query(Some("sentry_key=00000000000000000000000000000000"));
    let mut revoked_store = store.clone();
    revoked_store.set_query(revoked.query());

    let post = |address: &Url, body: &str| client.post(address.clone()).body(body.to_owned());
    let with = |address: &Url, method| client.request(method, address.clone());
    let mut answers = vec![
        ("an Event", 200, false, post(&envelopes, &good)),
        ("nothing", 200, false, post(&envelopes, "{}")),
        ("a stopped item", 200, true, post(&envelopes, &stopped)),
        ("not an envelope", 400, true, post(&envelopes, "nonsense")),
        ("a large Event", 413, true, post(&envelopes, &large)),
        ("an Event alone", 200, false, post(&store, event)),
        ("not an Event", 400, true, post(&store, "nonsense")),
        ("a large one alone", 413, true, post(&store, &large_event)),
        ("no key", 403, true, post(&sdk.store_address(), event)),
        (
            "no such project",
            403,
            true,
            post(&api("9/envelope/"), &good),
        ),
        ("not a project", 403, true, post(&api("x/envelope/"), &good)),
        ("not text", 403, true, post(&api("%ff/envelope/"), &good)),
        ("no project", 404, true, post(&api("envelope/"), &good)),
        ("empty project", 404, true, post(&api("/envelope/"), &good)),
        (
            "no such address",
            404,
            true,
            post(&api("1/minidump/"), &good),
        ),
    ];
    for (envelopes, revoked) in [(&envelopes, &revoked), (&store, &revoked_store)] {
        let gzip = || post(envelopes, "nonsense").header("content-encoding", "gzip");
        let zstd = || post(envelopes, &good).header("content-encoding", "zstd");
        answers.extend([
            ("a revoked key", 403, true, post(revoked, &good)),
            ("a revoked key and a lot", 403, true, post(revoked, &large)),
            ("a huge request", 413, true, post(envelopes, &huge)),
            ("badly compressed", 400, true, gzip()),
            ("another encoding", 415, true, zstd()),
            ("a preflight", 200, false, with(envelopes, Method::OPTIONS)),
            ("a page", 405, true, with(envelopes, Method::GET)),
            ("its headers", 405, true, with(envelopes, Method::HEAD)),
            ("another method", 405, true, with(envelopes, Method::PUT)),
        ]);
    }
    let check_in = sdk.check_in_address("backup", "?status=ok");
    let wrong = sdk.check_in_address("backup", "?status=done");
    let nobody = api("9/cron/backup/00000000000000000000000000000000/?status=ok");
    let without_project = api("/cron/backup/00000000000000000000000000000000/?status=ok");
    answers.extend([
        ("a Check-in", 200, false, with(&check_in, Method::GET)),
        ("the same by POST", 200, false, post(&check_in, "")),
        ("one with a body", 200, false, post(&check_in, "nonsense")),
        ("a wrong status", 400, true, with(&wrong, Method::GET)),
        ("nobody's Check-in", 403, true, with(&nobody, Method::GET)),
        ("no key", 403, true, post(&api("1/cron/backup/"), "")),
        ("no slug", 404, true, post(&api("1/cron/"), "")),
        ("no project", 404, true, post(&without_project, "")),
        ("a preflight", 200, false, with(&check_in, Method::OPTIONS)),
        ("its headers", 405, true, with(&check_in, Method::HEAD)),
        ("another method", 405, true, with(&check_in, Method::PUT)),
    ]);
    for (what, status, is_told_to_stop, request) in answers {
        let answer = answer(request).await;
        assert_eq!(answer.status, status, "{what}: {answer:?}");
        let limits = answer.header("x-sentry-rate-limits");
        assert_eq!(limits, is_told_to_stop.then_some(STOP_LIST), "{what}");
        assert_eq!(answer.header("retry-after"), None, "{what}");
    }

    // The disk fails.
    let backlog = Connection::open(server.data_dir().join("backlog.sqlite3")).unwrap();
    backlog.execute("DROP TABLE envelopes", []).unwrap();
    for (address, body) in [(&envelopes, &good[..]), (&store, event), (&check_in, "")] {
        let answer = answer(post(address, body)).await;
        assert_eq!(answer.status, 500);
        assert_eq!(answer.header("x-sentry-rate-limits"), Some(STOP_LIST));
        assert_eq!(answer.header("retry-after"), None);
    }
}

#[tokio::test]
async fn a_browser_may_send_from_any_site() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    let mut unknown = sdk.clone();
    unknown.dsn.set_path("/99");
    let client = reqwest::Client::new();
    // Browsers send no key with a preflight unless it is in the query.
    for address in [
        sdk.address_with_key(),
        sdk.address(),
        sdk.store_address(),
        unknown.address(),
    ] {
        let preflight = client
            .request(Method::OPTIONS, address)
            .header("origin", "https://shop.example.com")
            .header("access-control-request-method", "POST")
            .header("access-control-request-headers", "x-sentry-auth,x-own");
        let answer = answer(preflight).await;
        assert_eq!(answer.status, 200);
        assert_eq!(answer.header("access-control-allow-methods"), Some("POST"));
        let allowed = answer.header("access-control-allow-headers").unwrap();
        let allowed: Vec<_> = allowed.split(", ").collect();
        // The first stands for every other, but not in older browsers, and never for the second.
        for name in [
            "*",
            "authorization",
            "content-type",
            "content-encoding",
            "x-sentry-auth",
            "sentry-trace",
            "baggage",
        ] {
            assert!(allowed.contains(&name), "{name}");
        }
        assert_eq!(answer.header("access-control-max-age"), Some("86400"));
    }
    let sent = client
        .post(sdk.address_with_key())
        .header("origin", "https://shop.example.com")
        .header("content-type", "text/plain;charset=UTF-8")
        .body(envelope(&event_id(1), &json!({ "message": "It broke" })));
    assert_eq!(answer(sent).await.status, 200);
    open_until_it_shows(&mut browser, "/projects/1/issues", "It broke").await;
    // Only what is for SDKs is open to other sites.
    let page = browser.open("/projects/1/issues").await;
    assert!(!page.headers.contains_key("access-control-allow-origin"));
}

#[tokio::test]
async fn an_older_sdk_sends_its_event_without_an_envelope() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let sdk = Sdk::new(&create_project(&mut browser, "Checkout").await);
    let key = sdk.dsn.username();
    let auth = format!("Sentry sentry_version=7, sentry_key={key}, sentry_secret=old");
    let post = || {
        let request = reqwest::Client::new().post(sdk.store_address());
        request.header("x-sentry-auth", &auth)
    };
    let id = "f7381c23f5694f8c88a494c8b0b66fd7";
    // Over several lines, which an envelope would need a length for.
    let event = format!("{{\n  \"event_id\": \"{id}\",\n  \"message\": \"It broke\"\n}}\n");
    let gzip = encoded("gzip", event.as_bytes()).await;
    for request in [
        post().body(event.clone()),
        // Sent again, and so counted once.
        post().header("content-encoding", "gzip").body(gzip),
    ] {
        let answer = answer(request).await;
        assert_eq!(answer.status, 200);
        assert_eq!(answer.body, format!("{{\"id\":\"{id}\"}}"));
    }
    // Without an id, it gets one.
    let without_id = answer(post().body(r#"{"message":"It broke"}"#)).await;
    let body: Value = serde_json::from_str(&without_id.body).unwrap();
    assert_eq!(body["id"].as_str().unwrap().len(), 32);
    for wrong in ["", "[]", "{", r#"{"event_id":"../x"}"#] {
        assert_eq!(answer(post().body(wrong)).await.status, 400, "{wrong}");
    }
    let last = json!({ "message": "The last one" });
    sdk.capture(&event_id(1), &last).await;
    let issues = open_until_it_shows(&mut browser, "/projects/1/issues", "The last one").await;
    issues.shows("2 Events");
}

#[tokio::test]
async fn unknown_and_revoked_keys_are_refused_while_the_writer_is_busy() {
    let server = TestServer::start().await;
    let (mut browser, _) = set_up(&server).await;
    let settings = create_project(&mut browser, "Checkout").await;
    let revoked = Sdk::new(&settings);
    let sdk = Sdk::new(&browser.submit(&settings, "Rotate key", &[]).await);
    let mut unknown = sdk.clone();
    unknown.dsn.set_path("/99");

    // The writer waits for this for up to 5 seconds.
    let backlog = Connection::open(server.data_dir().join("backlog.sqlite3")).unwrap();
    backlog.execute_batch("BEGIN IMMEDIATE").unwrap();
    let event = envelope(&event_id(1), &json!({ "message": "It broke" }));
    let waits = tokio::spawn({
        let event = event.clone();
        async move { sdk.send(event).await.status }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    for refused in [&unknown, &revoked] {
        for key_in in [KeyIn::Header, KeyIn::Query, KeyIn::Envelope] {
            assert_eq!(refused.send_with(key_in, &event).await.status, 403);
        }
    }
    assert!(!waits.is_finished());
    backlog.execute_batch("COMMIT").unwrap();
    assert_eq!(waits.await.unwrap(), 200);
}
