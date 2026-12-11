use std::collections::BTreeMap;

use serde_json::Value;

use super::payload::{LONGEST_VALUE, text};

const MOST_TAGS: usize = 100;
/// In bytes.
const LONGEST_KEY: usize = 200;

/// The Event's Tags: those the application set, and those Warder makes from the rest of the payload,
/// which win if both have the same key. What does not fit the limits is left out, and is still in
/// the payload.
pub fn tags(event: &Value) -> BTreeMap<String, String> {
    let mut tags = made_by_warder(event);
    tags.retain(|_, value| value.len() <= LONGEST_VALUE);
    let mut set: Vec<(&str, &Value)> = match &event["tags"] {
        Value::Object(tags) => tags.iter().map(|(key, tag)| (key.as_str(), tag)).collect(),
        Value::Array(pairs) => pairs
            .iter()
            .filter_map(|pair| Some((pair[0].as_str()?, &pair[1])))
            .collect(),
        _ => Vec::new(),
    };
    // The same ones fit each time, in whatever order the SDK sends them.
    set.sort_by_key(|(key, _)| *key);
    for (key, value) in set {
        if tags.len() == MOST_TAGS {
            break;
        }
        if let Some(value) = scalar(value)
            && value.len() <= LONGEST_VALUE
            && (1..=LONGEST_KEY).contains(&key.len())
        {
            tags.entry(key.to_owned()).or_insert(value);
        }
    }
    tags
}

fn made_by_warder(event: &Value) -> BTreeMap<String, String> {
    let mut tags = BTreeMap::new();
    let mut add = |key: &str, value: Option<String>| {
        if let Some(value) = value {
            tags.insert(key.to_owned(), value);
        }
    };
    for key in ["release", "environment", "server_name"] {
        add(key, text(&event[key]).map(str::to_owned));
    }
    add("url", text(&event["request"]["url"]).map(str::to_owned));
    for key in ["browser", "os"] {
        let context = &event["contexts"][key];
        let version = text(&context["version"]);
        let named = text(&context["name"]).map(|name| match version {
            Some(version) => format!("{name} {version}"),
            None => name.to_owned(),
        });
        add(key, named);
    }
    let user = &event["user"];
    let names = ["id", "email", "username", "ip_address"];
    let mut names = names.iter().filter_map(|name| scalar(&user[name]));
    add("user", names.find(|name| !name.is_empty()));
    tags
}

fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(answer) => Some(answer.to_string()),
        _ => None,
    }
}
