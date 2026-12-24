//! What a Sentry SDK does: it has a DSN, and sends envelopes to the address it finds there.

use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use serde_json::{Map, Value, json};
use tokio::{io::AsyncWriteExt, net::TcpStream};
use url::Url;

use super::{
    PATIENCE,
    browser::{Browser, Page},
};

/// Creates a Project on the Projects page, and returns the settings it leads to.
pub async fn create_project(browser: &mut Browser, name: &str) -> Page {
    let projects = browser.open("/projects").await;
    let fields = [("name", name)];
    let settings = browser.submit(&projects, "Create Project", &fields).await;
    assert_eq!(settings.status, 200);
    settings
}

/// The DSN that the settings show, if there is one.
pub fn dsn(settings: &Page) -> Option<String> {
    let mut code = settings.code().into_iter();
    code.find(|code| code.starts_with("http"))
}

/// Opens `address` again and again until it shows `text`: an Event is grouped after its answer.
pub async fn open_until_it_shows(browser: &mut Browser, address: &str, text: &str) -> Page {
    open_until_it_shows_within(browser, address, text, PATIENCE).await
}

/// The same, for what may take longer than a test usually waits, such as setting up much data.
pub async fn open_until_it_shows_within(
    browser: &mut Browser,
    address: &str,
    text: &str,
    within: Duration,
) -> Page {
    #[expect(clippy::disallowed_methods, reason = "it measures real time")]
    let started = Instant::now();
    loop {
        let page = browser.open(address).await;
        if page.html.contains(text) {
            return page;
        }
        assert!(started.elapsed() < within, "no {text:?} in {}", page.html);
        #[expect(clippy::disallowed_methods, reason = "it looks again in real time")]
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Opens `address` again and again until `is_there` says that the page shows what the test waits for. `what` names that.
pub async fn open_until(
    browser: &mut Browser,
    address: &str,
    what: &str,
    is_there: impl Fn(&Page) -> bool,
) -> Page {
    #[expect(clippy::disallowed_methods, reason = "it measures real time")]
    let started = Instant::now();
    loop {
        let page = browser.open(address).await;
        if is_there(&page) {
            return page;
        }
        assert!(started.elapsed() < PATIENCE, "no {what} in {}", page.html);
        #[expect(clippy::disallowed_methods, reason = "it looks again in real time")]
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The same, until a list on the page has something [called](Page::lists) `name`.
pub async fn open_until_listed(browser: &mut Browser, address: &str, name: &str) -> Page {
    let what = format!("row {name:?}");
    open_until(browser, address, &what, |page| page.lists(name)).await
}

/// The same, until something on the page is [marked](Page::is_marked) with `word`.
pub async fn open_until_marked(browser: &mut Browser, address: &str, word: &str) -> Page {
    let what = format!("mark {word:?}");
    open_until(browser, address, &what, |page| page.is_marked(word)).await
}

/// The same, until the page of an Issue says that it is in `state`.
pub async fn open_until_state(browser: &mut Browser, address: &str, state: &str) -> Page {
    let is_it = |page: &Page| page.issue_state().as_deref() == Some(state);
    open_until(browser, address, &format!("state {state:?}"), is_it).await
}

/// The same, until the page of an Issue says that it happened this often: "2 Events".
pub async fn open_until_issue_events(browser: &mut Browser, address: &str, events: &str) -> Page {
    let is_it = |page: &Page| page.issue_events().as_deref() == Some(events);
    open_until(browser, address, &format!("Issue with {events}"), is_it).await
}

/// The same, until exactly this was [refused](Page::refused).
pub async fn open_until_refused(browser: &mut Browser, address: &str, refused: &str) -> Page {
    let is_it = |page: &Page| page.refused().as_deref() == Some(refused);
    open_until(browser, address, &format!("refusal {refused:?}"), is_it).await
}

/// The same, until a list of Logs has one with exactly this message.
pub async fn open_until_logged(browser: &mut Browser, address: &str, message: &str) -> Page {
    let is_it = |page: &Page| page.logs().iter().any(|log| log.message == message);
    open_until(browser, address, &format!("Log {message:?}"), is_it).await
}

/// An SDK in an application.
#[derive(Clone)]
pub struct Sdk {
    client: reqwest::Client,
    pub dsn: Url,
}

/// How an SDK says which key it has.
#[derive(Clone, Copy, Debug)]
pub enum KeyIn {
    Header,
    Query,
    Envelope,
    Nothing,
}

#[derive(Debug)]
pub struct Answer {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: String,
}

impl Sdk {
    /// With the DSN that the settings of a Project show.
    #[track_caller]
    pub fn new(settings: &Page) -> Self {
        Self::with_dsn(&dsn(settings).expect("there is a DSN"))
    }

    pub fn with_dsn(dsn: &str) -> Self {
        let client = reqwest::Client::builder().timeout(PATIENCE);
        Self {
            client: client.build().unwrap(),
            dsn: dsn.parse().unwrap(),
        }
    }

    /// The same SDK, sending to `server`, which was started again on the same data directory.
    pub fn on(&self, server: &super::server::TestServer) -> Self {
        let mut dsn = self.dsn.clone();
        dsn.set_port(Some(server.address().port())).unwrap();
        Self::with_dsn(dsn.as_str())
    }

    /// Where it sends envelopes.
    pub fn address(&self) -> Url {
        let (path, project) = self.dsn.path().rsplit_once('/').unwrap();
        let mut address = self.dsn.clone();
        address.set_username("").unwrap();
        address.set_path(&format!("{path}/api/{project}/envelope/"));
        address
    }

    /// Where older SDKs send an Event without an envelope.
    pub fn store_address(&self) -> Url {
        let mut address = self.address();
        let path = address.path().replace("/envelope/", "/store/");
        address.set_path(&path);
        address
    }

    /// Where a job without an SDK checks in. `slug` and `query` are put there as they are.
    pub fn check_in_address(&self, slug: &str, query: &str) -> Url {
        let key = self.dsn.username();
        let envelopes = self.address();
        let address = envelopes.as_str().strip_suffix("envelope/").unwrap();
        format!("{address}cron/{slug}/{key}/{query}")
            .parse()
            .unwrap()
    }

    /// The address for envelopes with the key in the query, as browsers send it.
    pub fn address_with_key(&self) -> Url {
        let mut address = self.address();
        let key = self.dsn.username();
        let query = format!("sentry_version=7&sentry_key={key}&sentry_client=test%2F1");
        address.set_query(Some(&query));
        address
    }

    /// Sends an Event, which must be accepted.
    pub async fn capture(&self, id: &str, event: &Value) {
        let answer = self.send(&envelope(id, event)).await;
        assert_eq!(answer.status, 200, "{answer:?}");
        let body: Value = serde_json::from_str(&answer.body).unwrap();
        assert_eq!(body, json!({ "id": id }));
    }

    /// Sends a batch of Logs, which must be accepted.
    pub async fn log(&self, logs: &[Value]) {
        let answer = self.send(logs_envelope(logs)).await;
        assert_eq!((answer.status, &answer.body[..]), (200, "{}"), "{answer:?}");
    }

    /// Sends a Check-in, which must be accepted.
    pub async fn check_in(&self, check_in: &Value) {
        let answer = self.send(check_in_envelope(check_in)).await;
        assert_eq!((answer.status, &answer.body[..]), (200, "{}"), "{answer:?}");
    }

    pub async fn send(&self, envelope: impl AsRef<[u8]>) -> Answer {
        answer(self.post().body(envelope.as_ref().to_owned())).await
    }

    /// The start of a request with an envelope, as server SDKs make it.
    pub fn post(&self) -> reqwest::RequestBuilder {
        let key = self.dsn.username();
        let auth = format!("Sentry sentry_key={key}, sentry_version=7, sentry_client=test/1");
        self.client
            .post(self.address())
            .header("content-type", "application/x-sentry-envelope")
            .header("x-sentry-auth", auth)
    }

    /// Sends the start of a request that promises more than `body`, and then nothing.
    pub async fn stall(&self, encoding: &str, body: &[u8]) -> TcpStream {
        let address = self.address_with_key();
        let head = format!(
            "POST {}?{} HTTP/1.1\r\nhost: localhost\r\ncontent-encoding: {encoding}\r\n\
            content-length: {}\r\n\r\n",
            address.path(),
            address.query().unwrap(),
            body.len() + 10
        );
        let server = address.socket_addrs(|| None).unwrap()[0];
        let mut connection = TcpStream::connect(server).await.unwrap();
        connection.write_all(head.as_bytes()).await.unwrap();
        connection.write_all(body).await.unwrap();
        connection
    }

    pub async fn send_with(&self, key_in: KeyIn, envelope: &str) -> Answer {
        let without_key = |address| self.client.post(address);
        match key_in {
            KeyIn::Header => self.send(envelope).await,
            KeyIn::Query => {
                let request = without_key(self.address_with_key());
                answer(request.body(envelope.to_owned())).await
            }
            KeyIn::Envelope => {
                let (header, items) = envelope.split_once('\n').unwrap();
                let mut header: Value = serde_json::from_str(header).unwrap();
                header["dsn"] = self.dsn.as_str().into();
                let request = without_key(self.address());
                answer(request.body(format!("{header}\n{items}"))).await
            }
            KeyIn::Nothing => {
                let request = without_key(self.address());
                answer(request.body(envelope.to_owned())).await
            }
        }
    }
}

/// Sends a request, and checks that its answer follows the rules for every answer (ADR 0005).
pub async fn answer(request: reqwest::RequestBuilder) -> Answer {
    let response = request.send().await.unwrap();
    let headers = response.headers().iter();
    let answer = Answer {
        status: response.status().as_u16(),
        headers: headers
            .map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_owned()))
            .collect(),
        body: response.text().await.unwrap(),
    };
    answer.follows_the_rules();
    answer
}

impl Answer {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }

    #[track_caller]
    fn follows_the_rules(&self) {
        let is_refusal = self.status != 200;
        assert!(!is_refusal || self.status >= 400, "{self:?}");
        let limits = self.header("x-sentry-rate-limits");
        let retry_after = self.header("retry-after");
        if is_refusal || retry_after.is_some() {
            assert!(limits.is_some(), "{self:?}");
        }
        let is_whole = |text: &str| text.parse::<u32>().is_ok();
        assert!(retry_after.is_none_or(is_whole), "{self:?}");
        for limit in limits.iter().flat_map(|limits| limits.split(',')) {
            let parts: Vec<_> = limit.trim().split(':').collect();
            let [seconds, categories, scope, reason] = parts[..] else {
                panic!("{self:?}");
            };
            assert!(is_whole(seconds), "{self:?}");
            assert!(categories.split(';').all(|it| !it.is_empty()), "{self:?}");
            let scopes = ["organization", "project", "key"];
            assert!(scopes.contains(&scope), "{self:?}");
            assert!(!reason.is_empty(), "{self:?}");
        }
        assert_eq!(self.headers.contains_key("x-sentry-error"), is_refusal);
        // Scripts on any site may read the answer, and these headers in it.
        assert_eq!(self.header("access-control-allow-origin"), Some("*"));
        assert_eq!(
            self.header("access-control-expose-headers"),
            Some("x-sentry-rate-limits, retry-after, x-sentry-error")
        );
    }
}

/// An id for an Event, as an SDK would make one.
pub fn event_id(number: usize) -> String {
    format!("{number:032x}")
}

/// The envelope that holds one Event.
pub fn envelope(id: &str, event: &Value) -> String {
    let event = event.to_string();
    let length = event.len();
    format!(
        "{{\"event_id\":\"{id}\",\"sent_at\":\"2030-01-01T00:00:00Z\"}}\n\
        {{\"type\":\"event\",\"length\":{length},\"content_type\":\"application/json\"}}\n{event}\n"
    )
}

/// 2030-01-01 00:00 UTC, when a test's server starts, in seconds since 1970.
pub const START: f64 = 1_893_456_000.0;

/// A Log that was written so many seconds after [`START`], as SDKs send it.
pub fn log(seconds: f64, message: &str) -> Value {
    json!({
        "timestamp": START + seconds,
        "level": "info",
        "body": message,
        "attributes": { "sentry.sdk.name": { "value": "test", "type": "string" } },
    })
}

/// The envelope that holds a batch of Logs.
pub fn logs_envelope(logs: &[Value]) -> String {
    let batch = json!({ "items": logs }).to_string();
    let (count, length) = (logs.len(), batch.len());
    format!(
        "{{\"sent_at\":\"2030-01-01T00:00:00Z\"}}\n\
        {{\"type\":\"log\",\"item_count\":{count},\"length\":{length},\
        \"content_type\":\"application/vnd.sentry.items.log+json\"}}\n{batch}\n"
    )
}

/// The envelope that holds a Check-in.
pub fn check_in_envelope(check_in: &Value) -> String {
    format!("{{\"sent_at\":\"2030-01-01T00:00:00Z\"}}\n{{\"type\":\"check_in\"}}\n{check_in}\n")
}

/// A Log that says "Paid", with a severity and Attributes, each with its type in JSON.
pub fn log_with(seconds: f64, level: &str, attributes: &Value) -> Value {
    let mut log = log(seconds, "Paid");
    log["level"] = level.into();
    let attributes = attributes.as_object().unwrap().iter();
    let attributes: Map<_, _> = attributes
        .map(|(key, value)| (key.clone(), json!({ "value": value })))
        .collect();
    log["attributes"] = attributes.into();
    log
}

/// One of the Log pattern `template`.
pub fn made_from(seconds: f64, template: &str) -> Value {
    log_with(
        seconds,
        "info",
        &json!({ "sentry.message.template": template }),
    )
}

/// Returns once all that was sent before is processed, as that of one Project keeps its order.
pub async fn until_processed(browser: &mut Browser, sdk: &Sdk, number: usize) {
    let message = format!("Marker {number}.");
    let event = json!({ "message": message, "fingerprint": [message] });
    sdk.capture(&event_id(number), &event).await;
    let project = sdk.dsn.path().rsplit('/').next().unwrap();
    open_until_it_shows(browser, &format!("/projects/{project}/issues"), &message).await;
}
