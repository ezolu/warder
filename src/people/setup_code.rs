//! The code that first-run setup asks for (ADR 0032), so that whoever opens the address of a new server first cannot
//! become its Owner: only someone who may run a command on the server, or who chose its settings, knows it.

use std::str::FromStr;

use subtle::ConstantTimeEq;

use super::two_factor::{plain, random_letters};

/// How many letters and digits one that an Operator sets needs. Guesses are not limited, as a limit would let a stranger who
/// keeps guessing shut the Operator out.
const SHORTEST: usize = 16;

/// The code that first-run setup asks for. It is only in memory, and never in the log.
#[derive(Clone)]
pub struct SetupCode(String);

/// Why a [`SetupCode`] is refused. It does not repeat it.
#[derive(Debug, thiserror::Error)]
#[error("SETUP_CODE needs at least {SHORTEST} letters and digits, so that nobody can guess it")]
pub struct InvalidSetupCode;

impl FromStr for SetupCode {
    type Err = InvalidSetupCode;

    fn from_str(text: &str) -> Result<Self, InvalidSetupCode> {
        let text = text.trim();
        if text.chars().filter(|it| it.is_alphanumeric()).count() < SHORTEST {
            return Err(InvalidSetupCode);
        }
        Ok(Self(text.to_owned()))
    }
}

impl SetupCode {
    /// A new one, with 100 bits.
    pub(super) fn random() -> Self {
        Self([(); 4].map(|()| random_letters::<5>()).join("-"))
    }

    /// As people are shown it.
    pub(super) fn shown(&self) -> &str {
        &self.0
    }

    /// Whether `typed` is this one, however its letters are written and wherever it has spaces and dashes.
    pub(super) fn is(&self, typed: &str) -> bool {
        plain(&self.0)
            .as_bytes()
            .ct_eq(plain(typed).as_bytes())
            .into()
    }
}
