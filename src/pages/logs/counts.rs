//! The counts beside a list of Logs. Each value adds itself to the search.

use askama::{Template, filters::HtmlSafe};
use serde_json::Value;

use super::to_the_second;
use crate::{
    links::Link,
    logs::{
        AttributeCounts, Counts, Most, Reach, attribute_term, environment_term, pattern_term,
        release_term, severity_term,
    },
};

#[derive(Template)]
#[template(path = "logs/counts.html")]
pub struct Beside {
    /// Which Logs were counted, if not all.
    reach: Option<String>,
    groups: Vec<Group>,
    /// The same for the Attributes, if it differs.
    reach_of_attributes: Option<String>,
    attributes: Vec<Group>,
    /// The Attributes that have too many values, if there are any.
    too_many: String,
}

impl HtmlSafe for Beside {}

struct Group {
    title: String,
    rows: Vec<Counted>,
    /// How many more values there are.
    others: usize,
}

struct Counted {
    value: String,
    logs: String,
    /// The search with it added, and whether it is there already. `None` if it cannot be searched for.
    add: Option<(Link, bool)>,
}

impl Beside {
    /// `add` adds a term to the search. Returns `None` if there is nothing to show.
    pub fn new(
        counts: &Counts,
        attributes: &AttributeCounts,
        add: impl Fn(Option<String>) -> Option<(Link, bool)>,
    ) -> Option<Self> {
        if counts.severities.is_empty()
            && attributes.attributes.is_empty()
            && counts.reach == Reach::Everything
        {
            return None;
        }
        let counted = |value: String, logs: i64, term| Counted {
            value,
            logs: grouped(logs),
            add: add(term),
        };
        let named = |title: &str, names: &Most<String>, term: fn(&str) -> Option<String>| Group {
            title: title.to_owned(),
            rows: names
                .values
                .iter()
                .map(|(name, logs)| counted(name.clone(), *logs, term(name)))
                .collect(),
            others: names.others,
        };
        let severities = counts.severities.iter().map(|(severity, logs)| {
            let term = severity_term(*severity);
            counted(severity.name().to_owned(), *logs, Some(term))
        });
        let mut patterns = named("Log pattern", &counts.patterns, pattern_term);
        if counts.other_patterns > 0 {
            let others = "Other patterns".to_owned();
            patterns
                .rows
                .push(counted(others, counts.other_patterns, None));
        }
        let mut groups = vec![
            Group {
                title: "Severity".to_owned(),
                rows: severities.collect(),
                others: 0,
            },
            named("Environment", &counts.environments, environment_term),
            named("Release", &counts.releases, release_term),
            patterns,
        ];
        groups.retain(|group| !group.rows.is_empty());
        let of_attributes = attributes.attributes.iter().map(|(key, most)| Group {
            title: key.clone(),
            rows: most
                .values
                .iter()
                .map(|(value, logs)| counted(shown(value), *logs, attribute_term(key, value)))
                .collect(),
            others: most.others,
        });
        let reach = match counts.reach {
            Reach::Everything => None,
            Reach::Newest => {
                Some("These are the newest 10,000 Logs that match. There are more.".to_owned())
            }
            Reach::BackTo(_) if counts.severities.is_empty() => {
                Some("There was no time left to count Logs.".to_owned())
            }
            Reach::BackTo(time) => Some(format!(
                "Counted back to {}. Older Logs are not counted.",
                to_the_second(&time)
            )),
        };
        let reach_of_attributes = match attributes.reach {
            reach if reach == counts.reach => None,
            Reach::Everything => Some("Attributes are counted in all Logs.".to_owned()),
            Reach::Newest => {
                Some("Attributes are counted in the newest 10,000 Logs. There are more.".to_owned())
            }
            Reach::BackTo(time) => Some(format!(
                "Attributes are counted back to {}.",
                to_the_second(&time)
            )),
        };
        Some(Self {
            reach,
            groups,
            reach_of_attributes,
            attributes: of_attributes.collect(),
            too_many: attributes.too_many.join(", "),
        })
    }

    fn has_attributes(&self) -> bool {
        !self.attributes.is_empty() || !self.too_many.is_empty()
    }
}

/// A value of an Attribute. A text has quotes only if it could be taken for something else without.
fn shown(value: &Value) -> String {
    match value {
        Value::String(text)
            if !text.trim().is_empty() && serde_json::from_str::<Value>(text).is_err() =>
        {
            text.clone()
        }
        other => other.to_string(),
    }
}

/// With a comma after every three digits from the end.
fn grouped(number: i64) -> String {
    let digits = number.to_string();
    let mut grouped = String::new();
    for (position, digit) in digits.char_indices() {
        if position > 0 && (digits.len() - position).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}
