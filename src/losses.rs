//! What did not reach a Project: what Warder refused.

/// What was refused, as far as SDKs can be told to stop sending it and people to look for it.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Kind {
    Events,
}

impl Kind {
    /// The name that SDKs know it by. They stop sending only what is named.
    pub fn category(self) -> &'static str {
        match self {
            Self::Events => "error",
        }
    }

    pub fn words(self) -> &'static str {
        match self {
            Self::Events => "Events",
        }
    }
}

/// Why Warder refused something.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Reason {
    RateLimit,
}

impl Reason {
    /// The name that SDKs are told.
    pub fn name(self) -> &'static str {
        match self {
            Self::RateLimit => "rate_limit",
        }
    }

    /// What people are told, after what was refused: "5 Events over the Rate limit".
    pub fn words(self) -> &'static str {
        match self {
            Self::RateLimit => "over the Rate limit",
        }
    }
}
