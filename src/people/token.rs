use std::fmt::Write;

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// The random secret in a browser's cookie or in a link that works once, with 256 bits.
///
/// Every browser gets one with its first page, and a new one when someone signs in. Only the
/// second kind is a session. The server keeps only the hash of a session's or a link's. The token that each form carries
/// is another hash of it, so it needs no storage, and who reads it in a page cannot sign in with it.
#[derive(Clone)]
pub struct Token(String);

impl Token {
    pub fn random() -> Self {
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes).expect("the system has random bytes");
        Self(hex(&bytes))
    }

    /// Reads what came in a cookie or an address, which could be anything.
    pub fn parse(text: &str) -> Option<Self> {
        let is_hex = |byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
        (text.len() == 64 && text.bytes().all(is_hex)).then(|| Self(text.to_owned()))
    }

    /// The value for the browser's cookie or for the link, and for nothing else.
    pub fn secret(&self) -> &str {
        &self.0
    }

    /// What every form in this browser carries.
    pub fn for_forms(&self) -> String {
        hex(&self.hash("form"))
    }

    pub fn is_for_forms(&self, text: &str) -> bool {
        self.for_forms().as_bytes().ct_eq(text.as_bytes()).into()
    }

    /// What the server keeps of a session's token.
    pub(super) fn stored(&self) -> [u8; 32] {
        self.hash("session")
    }

    /// What the server keeps of the token in a link. One is never the other.
    pub(super) fn stored_for_link(&self) -> [u8; 32] {
        self.hash("link")
    }

    fn hash(&self, purpose: &str) -> [u8; 32] {
        Sha256::digest(format!("warder {purpose} {}", self.0)).into()
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}
