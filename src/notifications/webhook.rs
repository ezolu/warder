//! Webhooks, signed as <https://www.standardwebhooks.com> says, so that a receiver can check with a library that a request
//! comes from Warder and was not changed.

use std::str::FromStr;

use aws_lc_rs::{digest, hmac};
use axum::{
    body::Bytes,
    http::{HeaderMap, HeaderName, HeaderValue, Request, Uri, header},
};
use data_encoding::BASE64;
use http_body_util::Full;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use url::Url;

use super::{Attempt, Notification, Outcome};
use crate::{outbound::Connector, people::hex};

/// In bytes.
pub const LONGEST_ADDRESS: usize = 2048;

/// What a secret starts with.
const PREFIX: &str = "whsec_";

/// An address that requests can be sent to. Whether they may be is asked at each attempt.
// It can hold a secret, so it cannot be printed.
#[derive(Clone, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Address(Url);

impl TryFrom<String> for Address {
    type Error = &'static str;

    fn try_from(stored: String) -> Result<Self, &'static str> {
        stored.parse()
    }
}

impl From<Address> for String {
    fn from(Address(url): Address) -> Self {
        url.into()
    }
}

impl FromStr for Address {
    /// What is wrong with it, in words for whoever typed it.
    type Err = &'static str;

    fn from_str(typed: &str) -> Result<Self, &'static str> {
        let typed = typed.trim();
        if typed.is_empty() {
            return Err("Enter the address of the receiver.");
        }
        if typed.len() > LONGEST_ADDRESS {
            return Err("Use at most 2,048 characters.");
        }
        let url = Url::parse(typed).ok();
        let url = url.filter(|url| matches!(url.scheme(), "http" | "https"));
        let url = url.ok_or("Enter an address such as https://example.com/hooks/1.")?;
        if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
            return Err("Leave out the user name, the password and whatever follows a #.");
        }
        match Uri::try_from(url.as_str()) {
            Ok(_) => Ok(Self(url)),
            Err(_) => Err("Enter an address such as https://example.com/hooks/1."),
        }
    }
}

/// What a receiver checks the signature with.
// It cannot be printed either.
#[derive(Clone, Serialize, Deserialize)]
pub struct Secret(String);

impl Secret {
    pub fn random() -> Self {
        let mut key = [0; 32];
        getrandom::fill(&mut key).expect("the system has random bytes");
        Self(format!("{PREFIX}{}", BASE64.encode(&key)))
    }

    /// For the one page that shows it, to whoever had it made.
    pub fn reveal(&self) -> &str {
        &self.0
    }

    fn sign(&self, id: &str, timestamp: &str, body: &[u8]) -> String {
        let key = self.0.strip_prefix(PREFIX).unwrap_or(&self.0);
        let key = BASE64.decode(key.as_bytes());
        let key = key.expect("only `random` makes one");
        let key = hmac::Key::new(hmac::HMAC_SHA256, &key);
        let mut signature = hmac::Context::with_key(&key);
        for part in [id.as_bytes(), b".", timestamp.as_bytes(), b".", body] {
            signature.update(part);
        }
        format!("v1,{}", BASE64.encode(signature.sign().as_ref()))
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Webhook {
    pub address: Address,
    pub secret: Secret,
}

impl Webhook {
    /// Where it sends, as a key that does not show the address.
    pub(super) fn destination(&self) -> String {
        let Address(address) = &self.address;
        let hash = digest::digest(&digest::SHA256, address.as_str().as_bytes());
        format!("webhook:{}", hex(hash.as_ref()))
    }

    /// Sends `notification` in one attempt. Each attempt has the same id and body, and a signature with its own time.
    pub(super) async fn send(
        &self,
        connector: &Connector,
        notification: &Notification,
        now: Timestamp,
    ) -> Attempt {
        let Notification { id, body } = notification;
        let timestamp = now.as_second().to_string();
        let signature = self.secret.sign(id, &timestamp, body.as_bytes());
        let mut headers = HeaderMap::new();
        for (name, value) in [
            (header::CONTENT_TYPE, "application/json"),
            (header::USER_AGENT, "Warder"),
            (HeaderName::from_static("webhook-id"), id),
            (HeaderName::from_static("webhook-timestamp"), &timestamp),
            (HeaderName::from_static("webhook-signature"), &signature),
        ] {
            let value = HeaderValue::try_from(value).expect("it is plain text");
            headers.insert(name, value);
        }
        let Address(address) = &self.address;
        let mut request = Request::post(address.as_str())
            .body(Full::new(Bytes::from(body.clone())))
            .expect("an address can be sent to");
        *request.headers_mut() = headers;
        match connector.send(address, request).await {
            Ok(answer) => Attempt {
                outcome: Outcome::Answered(answer.status.as_u16()),
                wait: answer.wait,
            },
            Err(problem) => Attempt {
                outcome: Outcome::Failed(problem),
                wait: None,
            },
        }
    }
}
