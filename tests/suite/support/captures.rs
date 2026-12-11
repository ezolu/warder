//! What real SDKs sent, as it was recorded from their own transports, and how to send it again.
//!
//! Each folder of `tests/sdks` is an application with one SDK. Its `captures` hold the requests.

use std::{collections::BTreeMap, fs, net::Ipv4Addr, path::PathBuf};

use async_compression::tokio::write::{BrotliDecoder, GzipDecoder};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::AsyncWriteExt;

use super::sdk::{Answer, Sdk, answer};

/// The key in the DSN that the applications get. It is nobody's: where a request is passed on to a
/// Warder, the key of the Project there takes its place.
pub const KEY: &str = "11111111111111111111111111111111";

/// The Release and the Environment that every application sets.
pub const RELEASE: &str = "shop@1.4.2";
pub const ENVIRONMENT: &str = "staging";

/// An application with one SDK.
pub struct App {
    /// The name of its folder.
    pub name: String,
    pub folder: PathBuf,
    pub sdk: Manifest,
}

/// What `sdk.json` says about the SDK. It is written by hand, and checked against what is sent.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// What the SDK calls itself.
    pub name: String,
    pub version: String,
    /// The title of the Issue that the application's Event becomes.
    pub title: String,
    /// Whether the SDK can send Logs.
    pub logs: bool,
    /// How many Logs the SDK puts into one batch, if it is more than the 100 that the others do.
    pub largest_batch: Option<usize>,
    /// Whether the SDK can send Check-ins.
    pub check_ins: bool,
    /// What the SDK keeps sending after it was told to stop, as it stops only what an Event says in
    /// the same envelope.
    #[serde(default)]
    pub cannot_stop: Vec<String>,
    /// The language of its snippet on a Project's settings, if the application can run that.
    pub snippet: Option<String>,
}

/// What an application is asked to send.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    /// What the SDK sends by itself when it starts.
    Start,
    /// An Event.
    Event,
    /// Logs of each severity.
    Logs,
    /// As many Logs as `largest_batch` says, in one batch. The others are never asked.
    ManyLogs,
    /// Two Check-ins, for the start and the end of a run.
    CheckIns,
    /// Whatever the SDK has that Warder does not store, and an Event with an attachment.
    Stopped,
}

/// One request of an SDK.
#[derive(Clone, Deserialize, Serialize)]
pub struct Captured {
    pub step: Step,
    pub method: String,
    /// With the query.
    pub address: String,
    pub headers: BTreeMap<String, String>,
    /// As it was sent, so it can be compressed. It is in a file of its own.
    #[serde(skip)]
    pub body: Vec<u8>,
}

/// One item of an envelope.
#[derive(Debug)]
pub struct Item {
    pub header: Value,
    pub payload: Vec<u8>,
}

impl Item {
    pub fn kind(&self) -> &str {
        self.header["type"].as_str().unwrap()
    }

    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.payload).unwrap()
    }

    /// Whether it is one that Warder stores, or counts.
    pub fn is_wanted(&self) -> bool {
        ["event", "log", "check_in", "client_report"].contains(&self.kind())
    }
}

/// When a Log says that it was written, in seconds since 1970. Most SDKs write a number, Go a date.
pub fn written_at(log: &Value) -> f64 {
    match &log["timestamp"] {
        Value::String(date) => {
            let date: jiff::Timestamp = date.parse().unwrap();
            date.as_duration().as_secs_f64()
        }
        seconds => seconds.as_f64().unwrap(),
    }
}

/// Every application, in the order of their names.
pub fn apps() -> Vec<App> {
    let folder = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/sdks");
    let mut apps = Vec::new();
    for entry in fs::read_dir(folder).unwrap() {
        let folder = entry.unwrap().path();
        if !folder.is_dir() {
            continue;
        }
        let name = folder.file_name().unwrap().to_str().unwrap().to_owned();
        let manifest = fs::read(folder.join("sdk.json")).unwrap();
        let sdk = serde_json::from_slice(&manifest);
        let sdk = sdk.unwrap_or_else(|error| panic!("{name}: {error}"));
        apps.push(App { name, folder, sdk });
    }
    apps.sort_by(|one, other| one.name.cmp(&other.name));
    assert!(!apps.is_empty());
    apps
}

impl App {
    /// What was recorded, in the order in which it was sent.
    pub fn captures(&self) -> Vec<Captured> {
        let folder = self.folder.join("captures");
        let requests = fs::read(folder.join("requests.json"));
        let requests = requests.unwrap_or_else(|error| panic!("{}: {error}", self.name));
        let mut requests: Vec<Captured> = serde_json::from_slice(&requests).unwrap();
        for (number, request) in (1..).zip(&mut requests) {
            request.body = fs::read(folder.join(format!("{number}.body"))).unwrap();
        }
        requests
    }

    /// Puts `requests` in the place of what was recorded before.
    pub fn save(&self, requests: &[Captured]) {
        let folder = self.folder.join("captures");
        if folder.exists() {
            fs::remove_dir_all(&folder).unwrap();
        }
        fs::create_dir(&folder).unwrap();
        let json = serde_json::to_string_pretty(requests).unwrap();
        fs::write(folder.join("requests.json"), json + "\n").unwrap();
        for (number, request) in (1..).zip(requests) {
            fs::write(folder.join(format!("{number}.body")), &request.body).unwrap();
        }
    }
}

/// The items of `step` in `requests`, without reports of what the SDK dropped.
pub async fn items_of(requests: &[Captured], step: Step) -> Vec<Item> {
    let mut items = Vec::new();
    for request in requests.iter().filter(|request| request.step == step) {
        items.extend(request.items().await);
    }
    items.retain(|item| item.kind() != "client_report");
    items
}

impl App {
    /// Fails the test unless `requests` are all that the application is to send, from the SDK that
    /// `sdk.json` names, with nothing in them that is not made up.
    pub async fn check(&self, requests: &[Captured]) {
        for request in requests {
            let text = request.readable().await;
            let found = personal(&text);
            assert!(found.is_empty(), "{}: {found:?} in {text}", self.name);
        }

        let events = items_of(requests, Step::Event).await;
        let events: Vec<_> = events.iter().filter(|it| it.kind() == "event").collect();
        let [event] = events[..] else {
            panic!("{}: {events:?}", self.name);
        };
        let event = event.json();
        assert_eq!(event["sdk"]["name"], self.sdk.name, "{}", self.name);
        assert_eq!(event["sdk"]["version"], self.sdk.version, "{}", self.name);

        let logs = items_of(requests, Step::Logs).await;
        assert!(logs.iter().all(|it| it.kind() == "log"), "{}", self.name);
        let logs: Vec<_> = logs.iter().map(Item::json).collect();
        let logs = logs.iter().flat_map(|it| it["items"].as_array().unwrap());
        let levels: Vec<_> = logs.map(|log| log["level"].as_str().unwrap()).collect();
        let expected: &[_] = match self.sdk.logs {
            true => &["trace", "debug", "info", "warn", "error", "fatal"],
            false => &[],
        };
        assert_eq!(levels, expected, "{}", self.name);

        let batches = items_of(requests, Step::ManyLogs).await;
        let sizes = batches
            .iter()
            .map(|it| it.json()["items"].as_array().unwrap().len());
        let expected = Vec::from_iter(self.sdk.largest_batch);
        assert_eq!(sizes.collect::<Vec<_>>(), expected, "{}", self.name);

        let check_ins = items_of(requests, Step::CheckIns).await;
        assert!(check_ins.iter().all(|it| it.kind() == "check_in"));
        let check_ins: Vec<_> = check_ins.iter().map(Item::json).collect();
        let statuses: Vec<_> = check_ins.iter().map(|it| &it["status"]).collect();
        let expected: &[_] = match self.sdk.check_ins {
            true => &["in_progress", "ok"],
            false => &[],
        };
        assert_eq!(statuses, expected, "{}", self.name);
        if let [start, end] = &check_ins[..] {
            assert!(start["check_in_id"].is_string(), "{start}");
            assert_eq!(start["check_in_id"], end["check_in_id"]);
        }

        let stopped = items_of(requests, Step::Stopped).await;
        let events = stopped.iter().filter(|it| it.kind() == "event").count();
        assert_eq!(events, 1, "{}", self.name);
        assert!(stopped.iter().any(|it| !it.is_wanted()), "{}", self.name);
    }
}

/// Whatever in `text` could belong to a person or a computer, and is not from the names and addresses
/// that are kept for examples.
fn personal(text: &str) -> Vec<&str> {
    let is_part = |it: char| it.is_alphanumeric() || "@._+-".contains(it);
    let mut found: Vec<_> = text
        .split(|it| !is_part(it))
        .filter(|word| {
            let word = word.trim_matches('.');
            let is_email = word != RELEASE
                && word
                    .split_once('@')
                    .is_some_and(|(name, domain)| !name.is_empty() && domain.contains('.'));
            // Versions look like addresses: Chromium gives its own as 156.0.0.0, .NET those of its
            // assemblies as 7.1.0.0, and Java its own as 25.0.5.1. One that ends in 0 is that of a
            // network, not of a computer.
            let is_address = word.parse().is_ok_and(|it: Ipv4Addr| {
                !it.is_loopback() && !it.is_documentation() && it.octets()[3] != 0
            }) && !text.contains(&format!(r#""version":"{word}""#));
            is_email && !word.ends_with("example.com") || is_address
        })
        .collect();
    let homes = ["/Users/", "/home/", "/root/", "\\Users\\"];
    found.extend(homes.into_iter().filter(|home| text.contains(home)));
    found
}

#[test]
fn personal_data_is_found() {
    for text in [
        r#"{"email":"ada@corp.test"}"#,
        "from 192.168.1.20.",
        r#"{"ip_address":"25.0.5.1"}"#,
        r#"{"abs_path":"/Users/ada/shop/app.py"}"#,
        r#"{"abs_path":"C:\\Users\\ada\\app.py"}"#,
    ] {
        assert_eq!(personal(text).len(), 1, "{text}");
    }
    let made_up = r#"ada@example.com shop@1.4.2 Chrome/156.0.0.0 Sentry 7.1.0.0 3.14.10 127.0.0.1
        {"version":"25.0.5.1"} /app/app.py"#;
    assert!(personal(made_up).is_empty());
}

impl Captured {
    /// All of it as text: the address, the headers and the body.
    pub async fn readable(&self) -> String {
        let body = self.text().await;
        let body = String::from_utf8_lossy(&body);
        format!("{} {:?} {body}", self.address, self.headers)
    }

    /// Sends it as the SDK did, but to the Project of `sdk`, which must be the first of its server.
    pub async fn send(&self, sdk: &Sdk) -> Answer {
        assert_eq!(sdk.dsn.path(), "/1");
        let key = sdk.dsn.username();
        let address = sdk.address().join(&self.address.replace(KEY, key)).unwrap();
        let method = Method::from_bytes(self.method.as_bytes()).unwrap();
        let mut request = reqwest::Client::new().request(method, address);
        for (name, value) in &self.headers {
            // These belong to the connection.
            if !["connection", "content-length", "host", "transfer-encoding"]
                .contains(&name.as_str())
            {
                request = request.header(name, value.replace(KEY, key));
            }
        }
        answer(request.body(self.body.clone())).await
    }

    /// The body without its compression.
    pub async fn text(&self) -> Vec<u8> {
        let mut text = Vec::new();
        let encoding = self.headers.get("content-encoding").map(String::as_str);
        match encoding {
            Some("br") => {
                let mut decoder = BrotliDecoder::new(&mut text);
                decoder.write_all(&self.body).await.unwrap();
                decoder.shutdown().await.unwrap();
            }
            Some("gzip") => {
                let mut decoder = GzipDecoder::new(&mut text);
                decoder.write_all(&self.body).await.unwrap();
                decoder.shutdown().await.unwrap();
            }
            None | Some("") => text.clone_from(&self.body),
            Some(other) => panic!("{other}"),
        }
        text
    }

    /// The header of the envelope. A preflight has none.
    pub async fn header(&self) -> Value {
        let text = self.text().await;
        serde_json::from_slice(line(&mut &text[..])).unwrap_or_default()
    }

    /// The items of the envelope. A preflight has none.
    pub async fn items(&self) -> Vec<Item> {
        let text = self.text().await;
        let mut lines = &text[..];
        let mut items = Vec::new();
        // The header of the envelope.
        line(&mut lines);
        while !lines.is_empty() {
            let header = line(&mut lines);
            if header.is_empty() {
                continue;
            }
            let header: Value = serde_json::from_slice(header).unwrap();
            let payload = match header["length"].as_u64() {
                Some(length) => {
                    let (payload, rest) = lines.split_at(length.try_into().unwrap());
                    lines = rest;
                    payload
                }
                None => line(&mut lines),
            };
            items.push(Item {
                header,
                payload: payload.to_owned(),
            });
        }
        items
    }
}

/// Takes the first line from `text`.
fn line<'a>(text: &mut &'a [u8]) -> &'a [u8] {
    let end = text.iter().position(|byte| *byte == b'\n');
    let (line, rest) = text.split_at(end.unwrap_or(text.len()));
    *text = rest.strip_prefix(b"\n").unwrap_or(rest);
    line
}
