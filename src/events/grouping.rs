//! Grouping: which Events belong to the same Issue.
//!
//! An Event gets a key, and those of a Project with the same key are one Issue. The key is the
//! SHA-256 of a JSON array, whose first element names the rule that made it:
//!
//! 1. `["fingerprint", …]`, the values that the application set. In place of `{{ default }}` stands
//!    an array with the key, in hex, that the Event would have had without them.
//! 2. `["frames", type, [[module, function], …]]`, the type of the exception and up to five of the
//!    newest frames in the application's own code.
//! 3. `["exception", type, value]`, with the value normalised.
//! 4. `["message", message]`, with the message normalised.
//!
//! The keys are stored with [`VERSION`]. Any change to what comes out here, for any Event, splits
//! Issues that people already know, so it needs a new version.

use std::net::IpAddr;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use url::Url;

use super::payload::{exception, frames, message, text};
use crate::people::hex;

pub const VERSION: i64 = 1;

const MOST_FRAMES: usize = 5;

pub type Key = [u8; 32];

pub fn key(event: &Value) -> Key {
    let values = event["fingerprint"].as_array();
    let fingerprint = values.filter(|all| !all.is_empty() && all.iter().all(Value::is_string));
    let Some(fingerprint) = fingerprint else {
        return default_key(event);
    };
    let default = json!([hex(&default_key(event))]);
    let values = fingerprint.iter().map(|value| {
        let is_default = value.as_str().is_some_and(is_default);
        if is_default { &default } else { value }.clone()
    });
    let mut parts = vec![json!("fingerprint")];
    parts.extend(values);
    hash(&Value::Array(parts))
}

fn is_default(value: &str) -> bool {
    value
        .split_whitespace()
        .collect::<String>()
        .eq("{{default}}")
}

fn default_key(event: &Value) -> Key {
    let exception = exception(event);
    let kind = exception.and_then(|it| text(&it["type"])).unwrap_or("");
    let own_code = frames(event).iter().rev().filter_map(place);
    let own_code: Vec<Value> = own_code.take(MOST_FRAMES).collect();
    if !own_code.is_empty() {
        hash(&json!(["frames", kind, own_code]))
    } else if !kind.is_empty() {
        let value = exception.and_then(|it| text(&it["value"])).unwrap_or("");
        hash(&json!(["exception", kind, normalised(value)]))
    } else {
        hash(&json!(["message", normalised(message(event))]))
    }
}

fn hash(parts: &Value) -> Key {
    Sha256::digest(parts.to_string()).into()
}

/// The module and function of a frame in the application's own code. Lines move with every change,
/// so they do not count.
fn place(frame: &Value) -> Option<Value> {
    if frame["in_app"] != true {
        return None;
    }
    let module = text(&frame["module"]).map(str::to_owned);
    let module = module.unwrap_or_else(|| {
        let path = text(&frame["filename"]).or_else(|| text(&frame["abs_path"]));
        path.map(file).unwrap_or_default()
    });
    let function = text(&frame["function"]).unwrap_or("");
    (!module.is_empty() || !function.is_empty()).then(|| json!([module, function]))
}

/// A file's path, without the host and the query that can change with every deploy.
fn file(path: &str) -> String {
    match Url::parse(path) {
        Ok(url) => url.path().to_owned(),
        Err(_) => path.split(['?', '#']).next().unwrap_or("").to_owned(),
    }
}

/// `text` with a placeholder for what differs each time, such as numbers and ids.
fn normalised(text: &str) -> String {
    let words = text.split_whitespace().map(|word| {
        if is_url(word) {
            return "<url>".to_owned();
        }
        match word.split_once('=') {
            Some((name, value)) => format!("{name}={}", normalised_word(value)),
            None => normalised_word(word),
        }
    });
    words.collect::<Vec<_>>().join(" ")
}

fn is_url(word: &str) -> bool {
    word.starts_with("http://") || word.starts_with("https://")
}

fn normalised_word(word: &str) -> String {
    let around = ['(', ')', '[', ']', '{', '}', ',', ';', '!', '\'', '"'];
    let bare = word.trim_matches(around);
    if is_url(bare) {
        return "<url>".to_owned();
    }
    if let Some((name, domain)) = bare.split_once('@')
        && !name.is_empty()
        && domain.contains('.')
    {
        return "<email>".to_owned();
    }
    let bare = bare.trim_end_matches(['.', ':']);
    if bare.parse::<IpAddr>().is_ok() {
        return "<ip>".to_owned();
    }
    let digits = bare.strip_prefix("0x").unwrap_or(bare);
    let is_id = |byte: u8| byte.is_ascii_hexdigit() || byte == b'-';
    if digits.len() >= 12 && digits.bytes().all(is_id) {
        return "<id>".to_owned();
    }
    without_numbers(word)
}

/// Puts `<n>` in place of every number, with its sign, its fraction and its exponent.
fn without_numbers(word: &str) -> String {
    let mut result = String::new();
    let mut rest = word;
    while let Some(first) = rest.chars().next() {
        let unsigned = rest.strip_prefix(['+', '-']).unwrap_or(rest);
        if let Some(after) = after_digits(unsigned) {
            let after = after
                .strip_prefix('.')
                .and_then(after_digits)
                .unwrap_or(after);
            let exponent = after.strip_prefix(['e', 'E']);
            let exponent = exponent.map(|it| it.strip_prefix(['+', '-']).unwrap_or(it));
            rest = exponent.and_then(after_digits).unwrap_or(after);
            result += "<n>";
        } else {
            result.push(first);
            rest = &rest[first.len_utf8()..];
        }
    }
    result
}

/// What follows the digits at the start of `text`, or `None` if there are none.
fn after_digits(text: &str) -> Option<&str> {
    let after = text.trim_start_matches(|character: char| character.is_ascii_digit());
    (after.len() < text.len()).then_some(after)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The keys are in people's databases, where no page shows them. These were worked out by hand,
    /// with `printf '%s' '<the array>' | shasum -a 256`. If one changes, so would every Issue.
    #[test]
    fn the_keys_of_version_1_never_change() {
        let exception = json!({ "exception": { "values": [
            { "type": "KeyError", "value": "ignored" },
            {
                "type": "ValueError",
                "value": "order 17 has no price",
                "stacktrace": { "frames": [
                    { "in_app": true, "module": "too.old", "function": "main" },
                    { "in_app": true, "module": "shop.web", "function": "handle" },
                    { "in_app": true, "filename": "shop/cart.py?v=3", "function": "total" },
                    { "in_app": true, "abs_path": "https://cdn.example.com/js/a.js?v=3" },
                    { "in_app": false, "module": "json", "function": "loads" },
                    { "in_app": true, "module": "shop.prices", "function": "« é »" },
                    { "in_app": true, "module": "shop.prices", "function": "find", "lineno": 3 },
                ] },
            },
        ] } });
        let mut bare = exception.clone();
        bare["exception"]["values"][1]["stacktrace"] = Value::Null;
        let message = json!({ "message": "job 12 took -1.5e+3 ms for \"a@example.com\", <b>" });
        let mut fingerprint = message.clone();
        fingerprint["fingerprint"] = json!(["payments", "{{ default }}"]);
        for (event, expected) in [
            (
                exception,
                "9b5deafde0d62982379d82ca85f427939b530c570af783e027fb681b1d475be1",
            ),
            (
                bare,
                "dfe2123b27038e4368b73970077f93899ae19dcde09edf57122e225cdb4b184e",
            ),
            (
                message,
                "17dc36837f9c371b03daf0af30a7c95ddcf7ac1b9d4a58d41828ca862fafe1cc",
            ),
            (
                fingerprint,
                "de8b139876f0b5e37e6ef0be2b13595f5fc0de51d61f1fb6542247aff7baa96f",
            ),
        ] {
            assert_eq!(hex(&key(&event)), expected, "{event}");
        }
        assert_eq!(VERSION, 1);
    }
}
