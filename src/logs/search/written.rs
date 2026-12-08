//! Writes a search as someone could have typed it.

use super::{Comparison, Condition, Search, quoted, written_key, written_value};
use crate::logs::Severity;

impl Search {
    /// What to type for this search. It need not be what was typed at first, and can be a little longer, so
    /// that [`Search::parse`] may refuse it.
    pub fn text(&self) -> String {
        self.condition.as_ref().map(either).unwrap_or_default()
    }
}

fn either(condition: &Condition) -> String {
    match condition {
        Condition::Any(any) => any.iter().map(both).collect::<Vec<_>>().join(" OR "),
        other => both(other),
    }
}

fn both(condition: &Condition) -> String {
    match condition {
        Condition::All(all) => all.iter().map(one).collect::<Vec<_>>().join(" "),
        other => one(other),
    }
}

fn one(condition: &Condition) -> String {
    let equal = |key: &str, value: &str| {
        let plain = format!("{key}:{value}");
        if_read_as(condition, plain).unwrap_or_else(|| format!("{key}:{}", quoted(value)))
    };
    match condition {
        Condition::All(_) | Condition::Any(_) => format!("({})", either(condition)),
        Condition::Not(excluded) => {
            let excluded = one(excluded);
            let short = if_read_as(condition, format!("-{excluded}"));
            short.unwrap_or_else(|| format!("NOT {excluded}"))
        }
        Condition::Text(text) => {
            if_read_as(condition, text.clone()).unwrap_or_else(|| quoted(text))
        }
        Condition::Severity { lowest, highest } => severities(*lowest, *highest),
        Condition::Environment(name) => equal("environment", name),
        Condition::Release(name) => equal("release", name),
        Condition::Pattern(template) => equal("pattern", template),
        Condition::Trace(id) => format!("trace_id:{id}"),
        Condition::Span(id) => format!("span_id:{id}"),
        Condition::Attribute {
            key,
            comparison,
            value,
        } => {
            let key = written_key(key);
            let operator = match comparison {
                Comparison::Equal => ":",
                Comparison::Less => "<",
                Comparison::AtMost => "<=",
                Comparison::Greater => ">",
                Comparison::AtLeast => ">=",
            };
            match value.as_str() {
                Some(text) => equal(&key, text),
                None => format!("{key}{operator}{}", written_value(value)),
            }
        }
    }
}

/// `text`, if it needs no quotes to mean `condition`.
fn if_read_as(condition: &Condition, text: String) -> Option<String> {
    let read = Search::parse(&text).ok()?.condition;
    (read.as_ref() == Some(condition)).then_some(text)
}

/// The numbers of severities from `lowest` to `highest`, by name where they have one.
fn severities(lowest: u8, highest: u8) -> String {
    let name = |number: u8| Severity(number).name();
    let is_first = lowest == 0 || lowest % 4 == 1;
    let is_last = highest.is_multiple_of(4);
    match (lowest, highest) {
        // None at all.
        (1, 0) => "severity<unknown".to_owned(),
        _ if lowest > highest => "severity>fatal".to_owned(),
        _ if is_first && is_last && name(lowest) == name(highest) => {
            format!("severity:{}", name(lowest))
        }
        _ if lowest == highest => format!("severity:{lowest}"),
        (_, 24) if is_first => format!("severity>={}", name(lowest)),
        (_, 24) => format!("severity>={lowest}"),
        _ if is_last => format!("severity<={}", name(highest)),
        _ => format!("severity<={highest}"),
    }
}
