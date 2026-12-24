//! The Patterns view: which Log patterns a search finds, with how many Logs each has.

use std::cmp::Reverse;

use askama::{Template, filters::HtmlSafe};

use super::to_the_second;
use crate::{
    links::Link,
    logs::{Pattern, Patterns, Reach, pattern_term},
    pages::{date, number, visit::Visit},
};

/// How many Log patterns are shown. The rest are counted together.
const SHOWN: usize = 1000;

#[derive(Template)]
#[template(path = "logs/patterns.html")]
pub struct Counted<'a> {
    pub visit: &'a Visit,
    /// The orders, each with its link and whether it is this one.
    pub orders: [(&'static str, Link, bool); 2],
    pub period: String,
    /// `None` if others were counting for too long.
    pub counts: Option<Counts>,
}

impl HtmlSafe for Counted<'_> {}

/// What the template uses.
impl Counted<'_> {
    /// The heading if there are no Log patterns.
    fn nothing(&self, counts: &Counts) -> String {
        match counts.back_to {
            Some(_) => "No Log patterns found yet".to_owned(),
            None => format!("No Log patterns in {}", self.period),
        }
    }
}

pub struct Counts {
    /// How far back it got, if not through.
    back_to: Option<String>,
    rows: Vec<Row>,
    /// How many Logs have other Log patterns.
    others: i64,
    /// How many have none.
    without: i64,
}

struct Row {
    template: String,
    logs: i64,
    since: String,
    /// The list of its Logs, or `None` if the search for them is too long.
    list: Option<Link>,
}

impl Counts {
    /// `list` adds a term to the search, and leads to the Logs that it then finds.
    pub fn new(
        Patterns {
            reach,
            mut patterns,
            mut others,
            without,
        }: Patterns,
        newest_first: bool,
        list: impl Fn(Option<String>) -> Option<Link>,
    ) -> Self {
        patterns.sort_by(|one, other| {
            let order = |it: &Pattern| Reverse((newest_first.then_some(it.since), it.logs));
            let order = order(one).cmp(&order(other));
            order.then_with(|| one.template.cmp(&other.template))
        });
        let more = patterns.iter().skip(SHOWN);
        others += more.map(|pattern| pattern.logs).sum::<i64>();
        patterns.truncate(SHOWN);
        let row = |pattern: Pattern| Row {
            list: list(pattern_term(&pattern.template)),
            template: pattern.template,
            logs: pattern.logs,
            since: date(&pattern.since),
        };
        Self {
            back_to: match reach {
                Reach::BackTo(time) => Some(to_the_second(&time)),
                Reach::Everything | Reach::Newest => None,
            },
            rows: patterns.into_iter().map(row).collect(),
            others,
            without,
        }
    }
}

fn amount(count: &i64) -> String {
    number(*count)
}

fn logs(count: &i64) -> String {
    match count {
        1 => "1 Log".to_owned(),
        count => format!("{} Logs", number(*count)),
    }
}
