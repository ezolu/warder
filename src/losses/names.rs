//! What can be lost and why, each with the name that is stored and the words that people read. The
//! lists are closed, so that an SDK cannot fill memory or the database with names of its own. Only an Extension adds
//! reasons, in code.

use crate::extension;

macro_rules! named {
    ($(#[$about:meta])* $type:ident: $words:ty { $($variant:ident = $name:literal, $text:expr;)* }) => {
        $(#[$about])*
        #[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
        pub enum $type {
            $($variant),*
        }

        impl $type {
            pub fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $name),*
                }
            }

            pub fn named(name: &str) -> Option<Self> {
                match name {
                    $($name => Some(Self::$variant),)*
                    _ => None,
                }
            }

            pub fn words(self) -> $words {
                match self {
                    $(Self::$variant => $text),*
                }
            }
        }
    };
}

named! {
    /// What was lost, with what Warder stores first. The name is the category that SDKs know it by.
    /// The words are for one of it and for more.
    Kind: (&'static str, &'static str) {
        Events = "error", ("Event", "Events");
        Logs = "log_item", ("Log", "Logs");
        LogBytes = "log_byte", ("byte of Logs", "bytes of Logs");
        CheckIns = "monitor", ("Check-in", "Check-ins");
        Transactions = "transaction", ("transaction", "transactions");
        Spans = "span", ("span", "spans");
        Sessions = "session", ("session", "sessions");
        Replays = "replay", ("replay", "replays");
        Profiles = "profile", ("profile", "profiles");
        ProfileChunks = "profile_chunk", ("part of a profile", "parts of profiles");
        UiProfileChunks = "profile_chunk_ui", ("part of a UI profile", "parts of UI profiles");
        Metrics = "trace_metric", ("metric", "metrics");
        MetricBuckets = "metric_bucket", ("group of metrics", "groups of metrics");
        // Some SDKs count them, and some count their bytes.
        Attachments = "attachment", ("attachment or byte of one", "attachments or bytes of them");
        Feedback = "feedback", ("piece of user feedback", "pieces of user feedback");
        Other = "other", ("of other data", "of other data");
    }
}

/// Why Warder refused something: the core's own reasons, which are a closed list, or one of the Extension's, which it
/// declares in code (ADR 0017). The name is also what SDKs are told. The words follow what was refused: "5 Events over
/// the Rate limit".
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Reason {
    OrganisationClosed,
    Archived,
    PendingDeletion,
    RateLimit,
    CheckInLimit,
    TooLarge,
    Malformed,
    NoRoom,
    LowDisk,
    NotSaved,
    /// Its name and words were checked when it was made, and no core name is among them.
    Extension(&'static extension::Reason),
}

impl Reason {
    /// The core's own.
    pub const CORE: [Self; 10] = [
        Self::OrganisationClosed,
        Self::Archived,
        Self::PendingDeletion,
        Self::RateLimit,
        Self::CheckInLimit,
        Self::TooLarge,
        Self::Malformed,
        Self::NoRoom,
        Self::LowDisk,
        Self::NotSaved,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::OrganisationClosed => "organization_closed",
            Self::Archived => "project_archived",
            Self::PendingDeletion => "project_pending_deletion",
            Self::RateLimit => "rate_limit",
            Self::CheckInLimit => "check_in_limit",
            Self::TooLarge => "too_large",
            Self::Malformed => "malformed",
            Self::NoRoom => "no_room",
            Self::LowDisk => "low_disk",
            Self::NotSaved => "not_saved",
            Self::Extension(reason) => reason.name(),
        }
    }

    /// One of the core's own, by its name.
    pub fn named(name: &str) -> Option<Self> {
        Self::CORE.into_iter().find(|reason| reason.name() == name)
    }

    /// The same, or one of `extension`'s.
    pub fn named_among(name: &str, extension: &'static [extension::Reason]) -> Option<Self> {
        let theirs = || extension.iter().find(|reason| reason.name() == name);
        Self::named(name).or_else(|| theirs().map(Self::Extension))
    }

    pub fn words(self) -> &'static str {
        match self {
            Self::OrganisationClosed => "while the Organisation was closed",
            Self::Archived => "while the Project was archived",
            Self::PendingDeletion => "while the Project was pending deletion",
            Self::RateLimit => "over the Rate limit",
            Self::CheckInLimit => "over the limit of 3,000 a minute",
            Self::TooLarge => "too large",
            Self::Malformed => "that could not be read",
            Self::NoRoom => "that Warder had no room for",
            Self::LowDisk => "while the disk of the server was nearly full",
            Self::NotSaved => "that could not be saved",
            Self::Extension(reason) => reason.words(),
        }
    }
}

named! {
    /// Why an SDK says it dropped something. The names are Sentry's.
    SdkReason: &'static str {
        ToldToStop = "ratelimit_backoff", "Warder had told the SDK to wait or stop";
        Network = "network_error", "Warder could not be reached";
        Refused = "send_error", "Warder or a proxy refused it";
        SampleRate = "sample_rate", "Left out by the SDK’s sample rate";
        BeforeSend = "before_send", "Dropped by the application’s own filter";
        EventProcessor = "event_processor", "Dropped by an event processor in the application";
        Ignored = "ignored", "The application’s settings ignore it";
        QueueOverflow = "queue_overflow", "The SDK’s queue was full";
        BufferOverflow = "buffer_overflow", "The SDK’s buffer was full";
        CacheOverflow = "cache_overflow", "The SDK’s cache was full";
        Backpressure = "backpressure", "The SDK sent less because it was overloaded";
        InsufficientData = "insufficient_data", "It held too little to be of use";
        Internal = "internal_sdk_error", "An error in the SDK";
        Other = "other", "Another reason";
    }
}
