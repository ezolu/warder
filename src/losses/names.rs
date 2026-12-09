//! What can be lost and why, each with the name that is stored and the words that people read. The
//! lists are closed, so that an SDK cannot fill memory or the database with names of its own.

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

named! {
    /// Why Warder refused something. The name is also what SDKs are told. The words follow what was
    /// refused: "5 Events over the Rate limit".
    Reason: &'static str {
        Archived = "project_archived", "while the Project was archived";
        PendingDeletion = "project_pending_deletion", "while the Project was pending deletion";
        RateLimit = "rate_limit", "over the Rate limit";
        CheckInLimit = "check_in_limit", "over the limit of 3,000 a minute";
        TooLarge = "too_large", "too large";
        Malformed = "malformed", "that could not be read";
        NoRoom = "no_room", "that Warder had no room for";
        LowDisk = "low_disk", "while the disk of the server was nearly full";
        NotSaved = "not_saved", "that could not be saved";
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
