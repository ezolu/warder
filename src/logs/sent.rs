//! What SDKs send as Logs: a JSON object with a list of them in `items`. It may say its version, which is
//! 2, and some SDKs leave that out.

use std::{borrow::Cow, collections::BTreeMap, fmt, mem};

use jiff::{SignedDuration, Timestamp};
use serde::{
    Deserialize, Deserializer,
    de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor},
};
use serde_json::Value;

use super::{Log, Severity};
use crate::{
    events::{hex_id, name, time, trace_id, without_half_characters},
    ingest::envelope::Malformed,
};

/// How long ago a Log can have been written. One that says it is older comes from a computer whose clock
/// is wrong, as no SDK keeps them that long, and nor does Warder unless it is told to. This also keeps one
/// batch from starting a file for every day there ever was.
const OLDEST: SignedDuration = SignedDuration::from_hours(30 * 24);

/// One Log, which can hold anything.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Sent {
    timestamp: Value,
    level: Value,
    severity_number: Value,
    body: Value,
    trace_id: Value,
    span_id: Value,
    attributes: Attributes,
}

/// Calls `each` for every Log in a batch, one by one, as all of them would take many times the memory of
/// the batch. If the batch is malformed, it may have been called for some.
pub fn read(batch: &[u8], mut each: impl FnMut(Sent)) -> Result<(), Malformed> {
    let mut json = serde_json::Deserializer::from_slice(batch);
    let read = Batch(&mut each).deserialize(&mut json);
    read.and_then(|()| json.end()).map_err(|_| Malformed)
}

/// How many Logs there are in a batch, how many bytes they have as ADR 0017 counts them ([`Sent::size`]), and the batch
/// as [`read`] can read it: like an Event, it can have text that was cut within a character.
pub fn check(batch: &[u8]) -> Result<(i64, i64, Cow<'_, [u8]>), Malformed> {
    let count = |batch: &[u8]| {
        let (mut logs, mut bytes) = (0, 0_i64);
        let counted = read(batch, |log| {
            logs += 1;
            bytes = bytes.saturating_add(log.size());
        });
        counted.map(|()| (logs, bytes))
    };
    if let Ok((logs, bytes)) = count(batch) {
        return Ok((logs, bytes, Cow::Borrowed(batch)));
    }
    let batch = without_half_characters(batch);
    let (logs, bytes) = count(&batch)?;
    Ok((logs, bytes, Cow::Owned(batch)))
}

struct Batch<'a, F>(&'a mut F);

impl<'de, F: FnMut(Sent)> DeserializeSeed<'de> for Batch<'_, F> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de, F: FnMut(Sent)> Visitor<'de> for Batch<'_, F> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a batch of Logs")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key::<String>()? {
            if key == "items" {
                map.next_value_seed(Items(self.0))?;
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(())
    }
}

struct Items<'a, F>(&'a mut F);

impl<'de, F: FnMut(Sent)> DeserializeSeed<'de> for Items<'_, F> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de, F: FnMut(Sent)> Visitor<'de> for Items<'_, F> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a list of Logs")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<(), A::Error> {
        while let Some(log) = items.next_element()? {
            (self.0)(log);
        }
        Ok(())
    }
}

#[derive(Default)]
struct Attributes(BTreeMap<String, Value>);

impl<'de> Deserialize<'de> for Attributes {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(AttributesVisitor)
    }
}

struct AttributesVisitor;

impl<'de> Visitor<'de> for AttributesVisitor {
    type Value = Attributes;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("the Attributes of a Log")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Attributes, A::Error> {
        let mut attributes = BTreeMap::new();
        while let Some((key, attribute)) = map.next_entry::<String, Attribute>()? {
            attributes.insert(key, attribute.value());
        }
        Ok(Attributes(attributes))
    }

    /// PHP writes an empty object like this.
    fn visit_seq<A: SeqAccess<'de>>(self, mut list: A) -> Result<Attributes, A::Error> {
        while list.next_element::<IgnoredAny>()?.is_some() {}
        Ok(Attributes::default())
    }

    fn visit_unit<E>(self) -> Result<Attributes, E> {
        Ok(Attributes::default())
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Attribute {
    Typed {
        value: Value,
        #[serde(default)]
        r#type: Value,
    },
    Plain(Value),
}

impl Attribute {
    /// The value as JSON, which tells its type: a double has a decimal point.
    fn value(self) -> Value {
        let (value, kind) = match self {
            Self::Plain(value) => return value,
            Self::Typed { value, r#type } => (value, r#type),
        };
        match (kind.as_str(), &value) {
            (Some("double"), Value::Number(number)) => number.as_f64().map_or(value, Value::from),
            // JavaScript cannot write a large one as a number.
            (Some("integer"), Value::String(text)) => {
                let signed = text.parse::<i64>().map(Value::from);
                let number = signed.or_else(|_| text.parse::<u64>().map(Value::from));
                number.unwrap_or(value)
            }
            _ => value,
        }
    }
}

impl Sent {
    /// How many bytes it has, as ADR 0017 counts them for an Extension: those of its message, and of its Attributes'
    /// names and values, where a number counts as 8 bytes and true or false as 1. A list or an object counts as its JSON,
    /// and so does a message that is not text.
    pub fn size(&self) -> i64 {
        let attributes = self.attributes.0.iter();
        let attributes = attributes.map(|(name, value)| name.len() as i64 + size_of_value(value));
        let message = match &self.body {
            Value::Null => 0,
            Value::String(text) => text.len() as i64,
            // As the message is shown.
            other => other.to_string().len() as i64,
        };
        message.saturating_add(attributes.sum())
    }

    /// Whether it says when it was written.
    pub fn has_time(&self) -> bool {
        time(&self.timestamp).is_some()
    }

    /// When it was written, if its batch was received at `received_at`: when the SDK says, unless that
    /// cannot be.
    pub fn happened_at(&self, received_at: Timestamp) -> Timestamp {
        let can_be = |said: &Timestamp| (received_at - OLDEST..=received_at).contains(said);
        let said = time(&self.timestamp).filter(can_be);
        said.unwrap_or(received_at)
    }

    pub fn into_log(self, happened_at: Timestamp) -> Log {
        let mut attributes = self.attributes.0;
        let mut take = |key: &str| {
            // One that cannot be used stays an Attribute.
            let name = name(attributes.get(key)?)?;
            attributes.remove(key);
            Some(name)
        };
        let environment = take("sentry.environment");
        let release = take("sentry.release");
        let template = take("sentry.message.template");
        // Python says it there, and the others beside the Attributes.
        let number = attributes.get("sentry.severity_number");
        let number = number.and_then(Severity::numbered);
        let severity = Severity::numbered(&self.severity_number)
            .or(number)
            .unwrap_or_else(|| Severity::named(self.level.as_str().unwrap_or_default()));
        if number == Some(severity) {
            attributes.remove("sentry.severity_number");
        }
        let text = attributes.get("sentry.severity_text");
        if text.and_then(Value::as_str) == Some(severity.name()) {
            attributes.remove("sentry.severity_text");
        }
        Log {
            happened_at,
            severity,
            message: message(self.body),
            environment,
            release,
            template,
            trace_id: self.trace_id.as_str().and_then(trace_id),
            span_id: self.span_id.as_str().and_then(hex_id),
            attributes,
        }
    }
}

fn message(mut body: Value) -> String {
    match &mut body {
        Value::Null => String::new(),
        Value::String(text) => mem::take(text),
        other => other.to_string(),
    }
}

fn size_of_value(value: &Value) -> i64 {
    match value {
        Value::Null => 0,
        Value::Bool(_) => 1,
        Value::Number(_) => 8,
        Value::String(text) => text.len() as i64,
        other => other.to_string().len() as i64,
    }
}
