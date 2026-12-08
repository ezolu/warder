//! The language in which people search Logs, and the form that a search has once it is read.
//!
//! ```text
//! either    = both ("OR" both)*
//! both      = condition ("AND"? condition)*
//! condition = "NOT" condition | "(" either ")" | text | "-"? key operator value
//! operator  = ":" | "=" | ">" | ">=" | "<" | "<="
//! ```
//!
//! Text, keys and values can be in quotes, as in JSON. A value without them is a number, `true` or `false`,
//! or a list in JSON if it looks like one, and otherwise text. A type in front decides it: `string:42`.

mod written;

use std::{cmp::Ordering, slice};

use serde::{Deserialize, Serialize};
use serde_json::{Number, Value};

use super::{Log, Severity};
use crate::{events::hex_id, people::hex};

/// How long a search can be, in bytes. It has to fit into an address.
const LONGEST: usize = 4096;

/// How long the parts of it can be, in bytes.
const LONGEST_TEXT: usize = 512;
const LONGEST_KEY: usize = 256;
const LONGEST_VALUE: usize = 2048;

const MOST_CONDITIONS: usize = 64;
const DEEPEST: usize = 8;

/// Keys that mean something else than the Attribute of that name. To search for that, put [`ATTRIBUTE`] in
/// front.
const RESERVED: [&str; 7] = [
    "severity",
    "environment",
    "release",
    "pattern",
    "trace_id",
    "span_id",
    "service",
];

const ATTRIBUTE: &str = "attr.";

/// A search as it can be stored. A change to [`Condition`] that cannot read what was stored before, or
/// would find something else with it, needs a new [`Version`].
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Search {
    version: Version,
    /// `None` finds every Log.
    pub condition: Option<Condition>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
enum Version {
    #[default]
    #[serde(rename = "1")]
    One,
}

/// What can be true of a Log.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Condition {
    All(Vec<Condition>),
    Any(Vec<Condition>),
    /// Also true of a Log that has no such value at all.
    Not(Box<Condition>),
    /// These words follow each other in the message.
    Text(String),
    /// The number of the severity is one of these, or between them.
    Severity {
        lowest: u8,
        highest: u8,
    },
    Environment(String),
    Release(String),
    /// What the message was made from.
    Pattern(String),
    /// In hex, as are those of spans.
    Trace(String),
    Span(String),
    /// One of the values, if the Attribute is a list.
    Attribute {
        key: String,
        comparison: Comparison,
        value: Value,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Comparison {
    /// The type is the same too.
    Equal,
    Less,
    AtMost,
    Greater,
    AtLeast,
}

/// What is wrong with a search, in words for the person who typed it.
#[derive(Clone, Debug, PartialEq)]
pub struct Mistake(pub String);

fn mistake<T>(text: impl Into<String>) -> Result<T, Mistake> {
    Err(Mistake(text.into()))
}

impl Search {
    pub fn parse(text: &str) -> Result<Self, Mistake> {
        if text.len() > LONGEST {
            return mistake("This search is too long. It can have up to 4,096 bytes.");
        }
        let mut parser = Parser {
            rest: text.trim(),
            conditions: 0,
        };
        let condition = match parser.rest {
            "" => None,
            _ => Some(parser.either(0)?),
        };
        if !parser.rest.is_empty() {
            return mistake("There is a “)” without a “(” before it.");
        }
        let version = Version::One;
        Ok(Self { version, condition })
    }
}

/// Some of the numbers of severities, each as a bit.
#[derive(Clone, Copy, Debug)]
pub struct Severities(u32);

impl Severities {
    pub fn contain(self, number: u8) -> bool {
        self.0 >> number & 1 == 1
    }
}

impl Search {
    /// The severities that it finds, if it looks at nothing else.
    pub fn severities(&self) -> Option<Severities> {
        let mut severities = 0;
        for number in 0..=24 {
            let is_found = match &self.condition {
                Some(condition) => condition.holds_for(number)?,
                None => true,
            };
            severities |= u32::from(is_found) << number;
        }
        Some(Severities(severities))
    }
}

impl Condition {
    /// Whether it is true of a Log with this severity, if nothing else matters.
    fn holds_for(&self, number: u8) -> Option<bool> {
        let each = |all: &[Self]| -> Option<Vec<bool>> {
            all.iter().map(|it| it.holds_for(number)).collect()
        };
        match self {
            Self::All(all) => each(all).map(|all| all.into_iter().all(|it| it)),
            Self::Any(any) => each(any).map(|any| any.into_iter().any(|it| it)),
            Self::Not(condition) => condition.holds_for(number).map(|holds| !holds),
            Self::Severity { lowest, highest } => Some((*lowest..=*highest).contains(&number)),
            _ => None,
        }
    }
}

/// `search` with `term` added to it, so that both have to be true. `None` if that is too long.
pub fn add(search: &str, term: &str) -> Option<String> {
    let search = search.trim();
    let both = match Search::parse(search).ok().and_then(|it| it.condition) {
        None => term.to_owned(),
        Some(Condition::All(all)) if is_among(term, &all) => search.to_owned(),
        Some(condition) if is_among(term, slice::from_ref(&condition)) => search.to_owned(),
        Some(Condition::Any(_)) => format!("({search}) {term}"),
        Some(_) => format!("{search} {term}"),
    };
    Search::parse(&both).is_ok().then_some(both)
}

fn is_among(term: &str, conditions: &[Condition]) -> bool {
    let condition = Search::parse(term).ok().and_then(|it| it.condition);
    condition.is_some_and(|condition| conditions.contains(&condition))
}

/// What to search for to find Logs that share a value with one. Each is `None` if the Log has no such value,
/// or if it is too long.
pub struct Terms<'a>(pub &'a Log);

impl Terms<'_> {
    pub fn severity(&self) -> Option<String> {
        Some(severity_term(self.0.severity))
    }

    pub fn environment(&self) -> Option<String> {
        environment_term(self.0.environment.as_deref()?)
    }

    pub fn release(&self) -> Option<String> {
        release_term(self.0.release.as_deref()?)
    }

    pub fn pattern(&self) -> Option<String> {
        pattern_term(self.0.template.as_deref()?)
    }

    pub fn trace(&self) -> Option<String> {
        Some(trace_term(&self.0.trace_id?))
    }

    pub fn span(&self) -> Option<String> {
        Some(format!("span_id:{}", hex(&self.0.span_id?)))
    }

    /// Of a long message, only the start.
    pub fn message(&self) -> Option<String> {
        let mut start = self.0.message.as_str();
        if start.len() > LONGEST_TEXT {
            start = &start[..start.floor_char_boundary(LONGEST_TEXT)];
            // Without the last word, which may be cut.
            let end = start.rfind(char::is_whitespace)?;
            start = &start[..end];
        }
        valid(quoted(start.trim()))
    }

    pub fn attribute(&self, key: &str) -> Option<String> {
        attribute_term(key, self.0.attributes.get(key)?)
    }
}

/// What to search for to find the Logs of a trace.
pub fn trace_term(id: &[u8; 16]) -> String {
    format!("trace_id:{}", hex(id))
}

/// What to search for to find the Logs with this value. Those that can be too long are `None` then.
pub fn severity_term(severity: Severity) -> String {
    format!("severity:{}", severity.name())
}

pub fn environment_term(name: &str) -> Option<String> {
    valid(format!("environment:{}", quoted(name)))
}

pub fn release_term(name: &str) -> Option<String> {
    valid(format!("release:{}", quoted(name)))
}

pub fn pattern_term(template: &str) -> Option<String> {
    valid(format!("pattern:{}", quoted(template)))
}

pub fn attribute_term(key: &str, value: &Value) -> Option<String> {
    valid(format!("{}:{}", written_key(key), written_value(value)))
}

/// The key of an Attribute, as it has to be typed.
fn written_key(key: &str) -> String {
    let is_plain = !key.starts_with('-')
        && !["AND", "OR", "NOT"].contains(&key)
        && key.chars().all(|it| !it.is_whitespace() && !ends_word(it));
    let is_taken = key.is_empty() || RESERVED.contains(&key) || key.starts_with(ATTRIBUTE);
    let key = format!("{}{key}", if is_taken { ATTRIBUTE } else { "" });
    if is_plain { key } else { quoted(&key) }
}

/// Its value. Text is always in quotes.
fn written_value(value: &Value) -> String {
    match value {
        Value::Null | Value::Object(_) => format!("json:{}", quoted(&value.to_string())),
        other => other.to_string(),
    }
}

fn quoted(text: &str) -> String {
    Value::from(text).to_string()
}

fn valid(term: String) -> Option<String> {
    Search::parse(&term).is_ok().then_some(term)
}

/// Whether `character` ends a word that is not in quotes.
fn ends_word(character: char) -> bool {
    matches!(character, '(' | ')' | '"' | ':' | '=' | '<' | '>')
}

/// Reads a search from its start to its end. There is never a space at the start of the rest.
struct Parser<'a> {
    rest: &'a str,
    conditions: usize,
}

/// Something typed, and whether it was in quotes.
struct Typed {
    text: String,
    is_quoted: bool,
}

impl<'a> Parser<'a> {
    fn either(&mut self, depth: usize) -> Result<Condition, Mistake> {
        let mut any = vec![self.both(depth)?];
        while self.take_word("OR") {
            any.push(self.both(depth)?);
        }
        Ok(one_or(any, Condition::Any))
    }

    fn both(&mut self, depth: usize) -> Result<Condition, Mistake> {
        let mut all = vec![self.condition(depth)?];
        while !self.rest.is_empty() && !self.rest.starts_with(')') && self.word() != "OR" {
            self.take_word("AND");
            all.push(self.condition(depth)?);
        }
        Ok(one_or(all, Condition::All))
    }

    fn condition(&mut self, depth: usize) -> Result<Condition, Mistake> {
        self.conditions += 1;
        if self.conditions > MOST_CONDITIONS {
            return mistake("This search has too many conditions. It can have up to 64.");
        }
        if depth > DEEPEST {
            return mistake("This search has too many brackets or NOTs within each other.");
        }
        if self.rest.is_empty()
            || self.rest.starts_with(')')
            || ["AND", "OR"].contains(&self.word())
        {
            return mistake(
                "Something is missing. AND and OR need a condition on both sides, NOT needs one after \
                it, and brackets need one between them. To search for these words, put them in quotes.",
            );
        }
        if self.take_word("NOT") {
            return Ok(Condition::Not(Box::new(self.condition(depth + 1)?)));
        }
        if self.rest.starts_with('(') {
            self.skip(1);
            let condition = self.either(depth + 1)?;
            if !self.rest.starts_with(')') {
                return mistake("There is a “(” without a “)” after it.");
            }
            self.skip(1);
            return Ok(condition);
        }
        let typed = match self.word() {
            "" => self.quoted()?,
            word => self.take(word),
        };
        let Some((operator, comparison)) = self.operator() else {
            return text(typed.text);
        };
        if typed.text.is_empty() {
            return mistake(format!(
                "There is nothing before “{operator}”. Put the name of a value there, as in user.id:42, or \
                put text with “{operator}” in quotes."
            ));
        }
        self.skip(operator.len());
        let excluded = typed.text.strip_prefix('-');
        let excluded = excluded.filter(|key| !typed.is_quoted && !key.is_empty());
        let key = excluded.unwrap_or(&typed.text);
        let condition = self.comparison(key, operator, comparison)?;
        Ok(match excluded {
            Some(_) => Condition::Not(Box::new(condition)),
            None => condition,
        })
    }

    fn comparison(
        &mut self,
        key: &str,
        operator: &str,
        comparison: Comparison,
    ) -> Result<Condition, Mistake> {
        if key.len() > LONGEST_KEY {
            return mistake("The name of a value can have up to 256 bytes.");
        }
        let kind = KINDS.into_iter().find(|kind| {
            let after = self.rest.strip_prefix(kind);
            after.is_some_and(|rest| rest.starts_with(':'))
        });
        if let Some(kind) = kind {
            self.skip(kind.len() + 1);
        }
        let value = self.value()?;
        let Some(value) = value else {
            return mistake(format!("There is no value after “{key}{operator}”."));
        };
        if value.text.len() > LONGEST_VALUE {
            return mistake(format!(
                "The value of “{key}” is too long. It can have up to 2,048 bytes."
            ));
        }
        let only_equal = |condition| match comparison {
            Comparison::Equal => Ok(condition),
            _ => mistake(format!(
                "“{key}” has no order. Use “{key}:” to search for one value of it."
            )),
        };
        match key {
            "severity" => severity(&value.text, comparison),
            "environment" => only_equal(Condition::Environment(value.text)),
            "release" => only_equal(Condition::Release(value.text)),
            "pattern" => only_equal(Condition::Pattern(value.text)),
            "trace_id" => match hex_id::<16>(&value.text) {
                Some(id) => only_equal(Condition::Trace(hex(&id))),
                None => mistake("The id of a trace has 32 digits from 0 to f."),
            },
            "span_id" => match hex_id::<8>(&value.text) {
                Some(id) => only_equal(Condition::Span(hex(&id))),
                None => mistake("The id of a span has 16 digits from 0 to f."),
            },
            _ => {
                let value = typed_value(key, kind, value)?;
                if comparison != Comparison::Equal && !value.is_number() {
                    return mistake(format!(
                        "“{key}{operator}” needs a number after it, as in {key}{operator}100."
                    ));
                }
                let key = match key {
                    "service" => "service.name",
                    _ => key.strip_prefix(ATTRIBUTE).unwrap_or(key),
                };
                Ok(Condition::Attribute {
                    key: key.to_owned(),
                    comparison,
                    value,
                })
            }
        }
    }

    /// The word at the start, if it is not in quotes.
    fn word(&self) -> &'a str {
        let end = |it: char| it.is_whitespace() || ends_word(it);
        &self.rest[..self.rest.find(end).unwrap_or(self.rest.len())]
    }

    fn take_word(&mut self, word: &str) -> bool {
        let is_next = self.word() == word;
        if is_next {
            self.skip(word.len());
        }
        is_next
    }

    fn skip(&mut self, bytes: usize) {
        self.rest = self.rest[bytes..].trim_start();
    }

    /// Takes `word` from the start.
    fn take(&mut self, word: &str) -> Typed {
        self.skip(word.len());
        Typed {
            text: word.to_owned(),
            is_quoted: false,
        }
    }

    /// Takes what is in quotes at the start. If there is none, it is empty.
    fn quoted(&mut self) -> Result<Typed, Mistake> {
        let text = match self.rest.starts_with('"') {
            true => self.json(
                "A “\"” is missing. Text in quotes has one at its start and one at its end.",
            )?,
            false => String::new(),
        };
        Ok(Typed {
            text,
            is_quoted: true,
        })
    }

    /// Takes the JSON at the start.
    fn json<T: Deserialize<'a>>(&mut self, unfinished: &str) -> Result<T, Mistake> {
        let mut values = serde_json::Deserializer::from_str(self.rest).into_iter::<T>();
        match values.next() {
            Some(Ok(value)) => {
                let end = values.byte_offset();
                self.skip(end);
                Ok(value)
            }
            Some(Err(error)) if error.is_eof() => mistake(unfinished),
            _ => mistake(
                "Something in quotes or in a list cannot be read. They are written as in JSON, where \\ is \
                written as \\\\ and \" as \\\".",
            ),
        }
    }

    fn operator(&self) -> Option<(&'static str, Comparison)> {
        let operators = [
            (":", Comparison::Equal),
            ("=", Comparison::Equal),
            (">=", Comparison::AtLeast),
            ("<=", Comparison::AtMost),
            (">", Comparison::Greater),
            ("<", Comparison::Less),
        ];
        let mut operators = operators.into_iter();
        operators.find(|(operator, _)| self.rest.starts_with(operator))
    }

    /// Takes a value, which goes on to the next space if it is not in quotes, or returns `None` if there is
    /// none.
    fn value(&mut self) -> Result<Option<Typed>, Mistake> {
        if self.rest.starts_with('"') {
            return self.quoted().map(Some);
        }
        if self.rest.starts_with('[') {
            let list: Value = self.json("A “]” is missing at the end of a list.")?;
            return Ok(Some(Typed {
                text: list.to_string(),
                is_quoted: false,
            }));
        }
        let end = |it: char| it.is_whitespace() || matches!(it, '(' | ')' | '"');
        let value = &self.rest[..self.rest.find(end).unwrap_or(self.rest.len())];
        Ok((!value.is_empty()).then(|| self.take(value)))
    }
}

fn one_or(mut conditions: Vec<Condition>, several: fn(Vec<Condition>) -> Condition) -> Condition {
    match conditions.len() {
        1 => conditions.remove(0),
        _ => several(conditions),
    }
}

fn text(text: String) -> Result<Condition, Mistake> {
    if text.len() > LONGEST_TEXT {
        return mistake("The text to search for is too long. It can have up to 512 bytes.");
    }
    if !text.contains(char::is_alphanumeric) {
        return mistake(format!(
            "“{text}” has no letter or digit. Only words can be searched for."
        ));
    }
    Ok(Condition::Text(text))
}

fn severity(text: &str, comparison: Comparison) -> Result<Condition, Mistake> {
    let named = || {
        let severity = Severity::named(text);
        let is_known = severity.0 > 0 || ["unknown", "unspecified"].contains(&text);
        is_known.then(|| match severity.0 {
            0 => (0, 0),
            lowest => (lowest, lowest + 3),
        })
    };
    let numbered = text.parse().ok().filter(|number| *number <= 24);
    let Some((first, last)) = numbered.map(|number| (number, number)).or_else(named) else {
        return mistake(format!(
            "“{text}” is not a severity. Use trace, debug, info, warn, error, fatal or unknown, or a number \
            from 0 to 24."
        ));
    };
    // If nothing can be lower or higher, the lowest is above the highest, and no Log is found.
    let (lowest, highest) = match comparison {
        Comparison::Equal => (first, last),
        Comparison::AtLeast => (first, 24),
        Comparison::Greater => (last + 1, 24),
        Comparison::AtMost => (0, last),
        Comparison::Less if first == 0 => (1, 0),
        Comparison::Less => (0, first - 1),
    };
    Ok(Condition::Severity { lowest, highest })
}

/// The types that can be in front of a value.
const KINDS: [&str; 7] = ["string", "i64", "u64", "double", "boolean", "array", "json"];

fn typed_value(key: &str, kind: Option<&str>, typed: Typed) -> Result<Value, Mistake> {
    let Typed { text, is_quoted } = typed;
    let json = || serde_json::from_str(&text).ok();
    let double = || text.parse().ok().and_then(Number::from_f64);
    let value = match kind {
        None if is_quoted => return Ok(text.into()),
        None => return inferred(key, text),
        Some("string") => return Ok(text.into()),
        Some("i64") => text.parse::<i64>().ok().map(Value::from),
        Some("u64") => text.parse::<u64>().ok().map(Value::from),
        Some("double") => double().map(Value::from),
        Some("boolean") => text.parse::<bool>().ok().map(Value::from),
        Some("array") => json().filter(Value::is_array),
        Some(_) => json(),
    };
    let kind = kind.unwrap_or_default();
    value.map_or_else(
        || mistake(format!("“{text}” is not of the type {kind}.")),
        Ok,
    )
}

/// The value that `text` is if nothing says its type.
fn inferred(key: &str, text: String) -> Result<Value, Mistake> {
    if text.starts_with('[')
        && let Ok(list) = serde_json::from_str(&text)
    {
        return Ok(list);
    }
    if let Ok(value) = text.parse::<bool>() {
        return Ok(value.into());
    }
    if let Ok(number) = text.parse::<i64>() {
        return Ok(number.into());
    }
    if let Ok(number) = text.parse::<u64>() {
        return Ok(number.into());
    }
    // Others, such as `inf`, are numbers for Rust only.
    let digits = text.strip_prefix(['-', '+']).unwrap_or(&text);
    let looks_like_one = digits.starts_with(|it: char| it.is_ascii_digit() || it == '.');
    match text.parse::<f64>() {
        Ok(number) if looks_like_one => {
            let is_whole = digits.bytes().all(|it| it.is_ascii_digit());
            match Number::from_f64(number).filter(|_| !is_whole) {
                Some(number) => Ok(number.into()),
                None => mistake(format!(
                    "The number after “{key}” is too large. If it is text, put it in quotes."
                )),
            }
        }
        _ => Ok(text.into()),
    }
}

impl Comparison {
    /// Whether it is true of an Attribute that is `found`, or of a value in it if that is a list.
    pub fn holds(self, found: &Value, wanted: &Value) -> bool {
        if self.holds_for_one(found, wanted) {
            return true;
        }
        match found {
            Value::Array(list) if !wanted.is_array() => {
                list.iter().any(|found| self.holds_for_one(found, wanted))
            }
            _ => false,
        }
    }

    fn holds_for_one(self, found: &Value, wanted: &Value) -> bool {
        if self == Self::Equal {
            return found == wanted;
        }
        let (Value::Number(found), Value::Number(wanted)) = (found, wanted) else {
            return false;
        };
        match compare(found, wanted) {
            Ordering::Less => matches!(self, Self::Less | Self::AtMost),
            Ordering::Equal => matches!(self, Self::AtMost | Self::AtLeast),
            Ordering::Greater => matches!(self, Self::Greater | Self::AtLeast),
        }
    }
}

/// Compares what the numbers are, whatever their types. Large whole numbers are not rounded.
fn compare(one: &Number, other: &Number) -> Ordering {
    match (one.as_i128(), other.as_i128()) {
        (Some(one), Some(other)) => one.cmp(&other),
        (Some(one), None) => compare_whole(one, other),
        (None, Some(other)) => compare_whole(other, one).reverse(),
        (None, None) => one
            .as_f64()
            .partial_cmp(&other.as_f64())
            .expect("they are finite"),
    }
}

fn compare_whole(whole: i128, double: &Number) -> Ordering {
    let double = double.as_f64().expect("every number can be one");
    // Exact, or at the end of what an `i128` can be, which is far beyond any whole number here.
    let floor = double.floor();
    match whole.cmp(&(floor as i128)) {
        Ordering::Equal if double > floor => Ordering::Less,
        order => order,
    }
}
