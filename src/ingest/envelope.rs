//! Sentry's envelopes: a line of JSON with the header, then items. Each item is a line of JSON with
//! its own header, and a payload that ends after the length given there, or else with its line.

use serde::Deserialize;

/// The type of the item that holds an Event.
pub const EVENT: &str = "event";

/// It does not follow the format, so what comes after cannot be read either.
#[derive(Debug, PartialEq)]
pub struct Malformed;

#[derive(Deserialize)]
pub struct Header {
    pub event_id: Option<String>,
    pub dsn: Option<String>,
}

/// Reads the header, and returns it with what follows.
pub fn header(envelope: &[u8]) -> Result<(Header, &[u8]), Malformed> {
    let (line, rest) = line(envelope);
    let header = serde_json::from_slice(line).map_err(|_| Malformed)?;
    Ok((header, rest))
}

#[derive(Debug)]
pub struct Item<'a> {
    pub kind: String,
    pub payload: &'a [u8],
    /// The header and the payload, as they were sent.
    pub whole: &'a [u8],
}

/// The items in what follows the header. After an error there are no more.
pub struct Items<'a>(&'a [u8]);

impl<'a> Items<'a> {
    pub fn new(items: &'a [u8]) -> Self {
        Self(items)
    }

    fn read(&mut self) -> Result<Item<'a>, Malformed> {
        #[derive(Deserialize)]
        struct Header {
            r#type: String,
            length: Option<usize>,
        }
        let all = self.0;
        let (header, rest) = line(all);
        let header: Header = serde_json::from_slice(header).map_err(|_| Malformed)?;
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
            whole: &all[..all.len() - rest.len()],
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

/// The first line, without its end, and what follows.
fn line(text: &[u8]) -> (&[u8], &[u8]) {
    match text.iter().position(|byte| *byte == b'\n') {
        Some(end) => (&text[..end], &text[end + 1..]),
        None => (text, &[]),
    }
}
