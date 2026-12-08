//! Sentry's envelopes: a line of JSON with the header, then items. Each item is a line of JSON with
//! its own header, and a payload that ends after the length given there, or else with its line.

use serde::Deserialize;
use serde_json::json;

/// The type of the item that holds an Event.
pub const EVENT: &str = "event";
/// The type of the item that holds a batch of Logs.
pub const LOGS: &str = "log";

/// Whether the Stop list tells SDKs to send no more items of the type `kind`. Others that Warder does
/// not know are dropped without a word.
pub fn is_stopped(kind: &str) -> bool {
    matches!(
        kind,
        "transaction"
            | "span"
            | "replay_event"
            | "replay_recording"
            | "replay_video"
            | "profile"
            | "profile_chunk"
            | "statsd"
            | "metric_buckets"
            | "metric"
            | "trace_metric"
            | "session"
            | "sessions"
            | "attachment"
            | "feedback"
    )
}

/// It does not follow the format, so what comes after cannot be read either.
#[derive(Debug, PartialEq)]
pub struct Malformed;

#[derive(Deserialize)]
pub struct Header {
    pub event_id: Option<String>,
    pub dsn: Option<String>,
}

#[derive(Deserialize)]
pub struct ItemHeader {
    pub r#type: String,
    pub length: Option<usize>,
}

#[derive(Debug)]
pub struct Item<'a> {
    pub kind: String,
    pub payload: &'a [u8],
}

/// The items in the Backlog, one after the other. After an error there are no more.
pub struct Items<'a>(&'a [u8]);

impl<'a> Items<'a> {
    pub fn new(items: &'a [u8]) -> Self {
        Self(items)
    }

    fn read(&mut self) -> Result<Item<'a>, Malformed> {
        let (header, rest) = line(self.0);
        let header: ItemHeader = serde_json::from_slice(header).map_err(|_| Malformed)?;
        let (payload, rest) = match header.length {
            Some(length) => {
                let (payload, rest) = rest.split_at_checked(length).ok_or(Malformed)?;
                match rest {
                    [] => (payload, rest),
                    [b'\n', rest @ ..] => (payload, rest),
                    _ => return Err(Malformed),
                }
            }
            None => line(rest),
        };
        self.0 = rest;
        Ok(Item {
            kind: header.r#type,
            payload,
        })
    }
}

impl<'a> Iterator for Items<'a> {
    type Item = Result<Item<'a>, Malformed>;

    fn next(&mut self) -> Option<Self::Item> {
        // Some SDKs end with more than one line break.
        while let [b'\n', rest @ ..] = self.0 {
            self.0 = rest;
        }
        if self.0.is_empty() {
            return None;
        }
        let item = self.read();
        if item.is_err() {
            self.0 = &[];
        }
        Some(item)
    }
}

/// Adds an Event to `items`, for [`Items`] to read.
pub fn add_event(items: &mut Vec<u8>, payload: &[u8]) {
    let header = json!({ "type": EVENT, "length": payload.len() });
    items.extend_from_slice(header.to_string().as_bytes());
    items.push(b'\n');
    items.extend_from_slice(payload);
    items.push(b'\n');
}

/// The first line, without its end, and what follows.
fn line(text: &[u8]) -> (&[u8], &[u8]) {
    match text.iter().position(|byte| *byte == b'\n') {
        Some(end) => (&text[..end], &text[end + 1..]),
        None => (text, &[]),
    }
}
