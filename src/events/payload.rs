//! What Warder reads in the payload of an Event, which can hold anything.

use jiff::{SignedDuration, Timestamp, civil::DateTime, tz::Offset};
use serde_json::Value;

use super::hex_id;

/// In characters. What is cut off is still in the payload.
const LONGEST_TITLE: usize = 512;

/// The longest name of a Release or an Environment, and the longest value of a Tag, in bytes.
pub const LONGEST_VALUE: usize = 2048;

/// Reads the JSON of a payload, or returns `None` if it is none. Everything that reads a payload
/// comes through here.
///
/// SDKs cut long text, some of them in the middle of a character. Half a character is not valid, but
/// costs nobody the Event: it is read as U+FFFD. The payload is stored as it was sent.
pub fn parse(payload: &[u8]) -> Option<Value> {
    serde_json::from_slice(payload)
        .or_else(|_| serde_json::from_slice(&without_half_characters(payload)))
        .ok()
}

/// `json` with U+FFFD for every half of a character.
pub fn without_half_characters(json: &[u8]) -> Vec<u8> {
    let mut json = String::from_utf8_lossy(json).into_owned().into_bytes();
    let mut at = 0;
    while at < json.len() {
        at += match (json[at], escaped_unit(&json[at..])) {
            (b'\\', Some(0xd800..=0xdbff))
                if matches!(escaped_unit(&json[at + 6..]), Some(0xdc00..=0xdfff)) =>
            {
                12
            }
            (b'\\', Some(0xd800..=0xdfff)) => {
                json[at + 2..at + 6].copy_from_slice(b"fffd");
                6
            }
            // With what it escapes, which can be another backslash.
            (b'\\', _) => 2,
            _ => 1,
        };
    }
    json
}

/// The UTF-16 code unit that `json` starts with, if that is an escape such as `\ud83d`.
fn escaped_unit(json: &[u8]) -> Option<u16> {
    let digits = json.strip_prefix(b"\\u")?.get(..4)?;
    let mut digits = digits.iter().map(|digit| char::from(*digit).to_digit(16));
    digits.try_fold(0, |unit, digit| {
        Some(unit << 4 | u16::try_from(digit?).ok()?)
    })
}

/// The text in `value`, unless it is blank.
pub fn text(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.trim().is_empty())
}

/// The exceptions, each after those that caused it.
pub fn exceptions(event: &Value) -> &[Value] {
    let exceptions = &event["exception"];
    let all = exceptions["values"].as_array().or(exceptions.as_array());
    all.map(Vec::as_slice).unwrap_or_default()
}

/// The outermost exception.
pub fn exception(event: &Value) -> Option<&Value> {
    exceptions(event).last()
}

/// The frames of the stack trace, the newest last.
pub fn frames(event: &Value) -> &[Value] {
    let of_exception = exception(event).and_then(|it| it["stacktrace"]["frames"].as_array());
    let frames = of_exception.or_else(|| event["stacktrace"]["frames"].as_array());
    frames.map(Vec::as_slice).unwrap_or_default()
}

/// What the Event says, or a word for one that says nothing.
pub fn message(event: &Value) -> &str {
    sent_message(event).unwrap_or("Event")
}

/// What the Event says besides its exceptions.
pub fn sent_message(event: &Value) -> Option<&str> {
    let (entry, message) = (&event["logentry"], &event["message"]);
    let places = [
        &entry["formatted"],
        message,
        &message["formatted"],
        &entry["message"],
        &message["message"],
    ];
    places.into_iter().find_map(text)
}

/// What an Issue that starts with this Event is called.
pub fn title(event: &Value) -> String {
    let part = |name| exception(event).and_then(|it| text(&it[name]));
    let title = match (part("type"), part("value")) {
        (Some(kind), Some(value)) => format!("{kind}: {value}"),
        (Some(kind), None) => kind.to_owned(),
        (None, _) => message(event).to_owned(),
    };
    title.chars().take(LONGEST_TITLE).collect()
}

/// The name of the Release or Environment, if it has one that can be used.
pub fn name(value: &Value) -> Option<String> {
    let name = text(value).filter(|name| name.len() <= LONGEST_VALUE);
    name.map(str::to_owned)
}

pub fn trace_id(event: &Value) -> Option<[u8; 16]> {
    super::trace_id(event["contexts"]["trace"]["trace_id"].as_str()?)
}

pub fn span_id(event: &Value) -> Option<[u8; 8]> {
    hex_id(event["contexts"]["trace"]["span_id"].as_str()?)
}

/// When the SDK says that it happened. That cannot be later than when it was received, whatever the
/// clock over there says.
pub fn happened_at(event: &Value, received_at: Timestamp) -> Timestamp {
    let said = time(&event["timestamp"]);
    said.map_or(received_at, |said| said.min(received_at))
}

/// A time as SDKs write it: in seconds since 1970, or as a date.
pub fn time(value: &Value) -> Option<Timestamp> {
    match value {
        Value::Number(seconds) => seconds.as_f64().and_then(from_seconds),
        Value::String(text) => from_text(text),
        _ => None,
    }
}

fn from_seconds(seconds: f64) -> Option<Timestamp> {
    let since_1970 = SignedDuration::try_from_secs_f64(seconds).ok()?;
    Timestamp::from_duration(since_1970).ok()
}

fn from_text(text: &str) -> Option<Timestamp> {
    if let Ok(seconds) = text.parse() {
        return from_seconds(seconds);
    }
    let without_offset = || {
        let time: DateTime = text.parse().ok()?;
        Offset::UTC.to_timestamp(time).ok()
    };
    text.parse().ok().or_else(without_offset)
}
