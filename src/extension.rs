//! What a binary built on the core can change (ADR 0017). It passes an [`Extension`] in [`crate::Config`]; Warder's own
//! binary passes [`NoExtension`], which gives every default.
//!
//! The trait and what goes with it may change in any release.

use std::{fmt, future::Future, pin::Pin};

/// Answers the core's questions. Each has a default, which is what Warder itself does.
///
/// It is one trait for all of them (ADR 0017), and what later becomes of it goes here as well: an Organisation's limits
/// and who is an Operator are further questions with defaults; the tables, commands, jobs and pages that an Extension
/// adds, and what it puts into the core's pages, are further methods that add nothing by default; and so are the switch
/// for many Organisations and closing an Organisation.
pub trait Extension: Send + Sync + 'static {
    /// Resolves once the Extension can answer [`Extension::take`]. Until then, ingest takes nothing, and every request
    /// to it waits; the pages are open. By default it is ready at once.
    fn ready(&self) -> Ready {
        Ready::now()
    }

    /// May what `asked` describes be taken? It is asked for each Event and each batch of Logs that a request carries, once
    /// its Project is known to take data and within its Rate limit, and before it waits for room (ADR 0014). It is never
    /// asked about Check-ins.
    ///
    /// It is an ordinary call, made while the SDK waits: answer from memory. It may not wait, use the disk or the
    /// network, or fail. By default everything is taken.
    fn take(&self, asked: &Asked) -> Answer {
        let _ = asked;
        Answer::Take
    }

    /// Every [`Reason`] that [`Extension::take`] can give. The core saves what was refused by the name of its reason,
    /// and shows it later with the words that this has for that name; one that is not here is not shown.
    fn reasons(&self) -> &'static [Reason] {
        &[]
    }
}

/// Warder's own: every answer is the default.
pub struct NoExtension;

impl Extension for NoExtension {}

/// What [`Extension::ready`] returns.
pub struct Ready(Option<Pin<Box<dyn Future<Output = ()> + Send>>>);

impl Ready {
    pub fn now() -> Self {
        Self(None)
    }

    /// Ready once `ready` has finished.
    pub fn when(ready: impl Future<Output = ()> + Send + 'static) -> Self {
        Self(Some(Box::pin(ready)))
    }

    /// The future to wait for, unless it is ready now.
    pub(crate) fn into_future(self) -> Option<Pin<Box<dyn Future<Output = ()> + Send>>> {
        self.0
    }
}

/// What is to be taken, and what the core has counted (ADR 0017).
#[derive(Clone, Copy, Debug)]
pub struct Asked {
    pub organisation_id: i64,
    pub project_id: i64,
    /// What it is.
    pub carries: Carried,
    /// What the Organisation has sent that Warder answered `200` for, ever. These totals only go up, whatever expires,
    /// is set aside or is purged later, and a restart or a crash loses nothing of them. The use over a period is the
    /// difference between two readings.
    pub organisation: Totals,
    /// The same for the Project in the current hour, in UTC.
    pub this_hour: Totals,
}

/// One Event, or one batch of so many Logs. The bytes of Logs are known only once they are read, which is after this is
/// asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Carried {
    pub category: Category,
    /// 1 for an Event, and for Logs how many the SDK says the batch has.
    pub quantity: i64,
}

/// What the Extension can refuse. Check-ins are never asked about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Category {
    Events,
    Logs,
}

/// How much was taken: Events, and the bytes of Logs. A Log's size is the bytes of its message and of its Attributes'
/// names and values, where a number counts as 8 bytes and true or false as 1.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    pub events: i64,
    pub log_bytes: i64,
}

/// How much was taken of one Project in one hour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hour {
    /// When it starts.
    pub at: jiff::Timestamp,
    pub taken: Totals,
}

/// What [`Extension::take`] answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Take,
    Refuse(Refusal),
}

/// Some categories are not taken for a while. The core answers the SDK by the rules of ADR 0005, counts what it refused,
/// and shows it with its own refusals (ADR 0014). If what was asked about is not among `categories`, it is taken, and the
/// SDK is still told to wait with those.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub categories: &'static [Category],
    pub scope: Scope,
    /// How long the SDK is to wait. At least one second is asked for.
    pub seconds: u32,
    pub reason: &'static Reason,
}

/// For whom the SDK is to wait.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// The Project of its DSN.
    Project,
    /// Every Project of its Organisation.
    Organisation,
}

/// Why something was refused, with the name that SDKs are told and the words that people read: "5 Events over the
/// monthly quota", where the words are "over the monthly quota". Make one in a `static` or `const`, so that what is
/// wrong with it stops the build.
#[derive(Clone, Copy, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Reason {
    name: &'static str,
    words: &'static str,
}

/// The names of the core's own reasons, which no Extension may take.
const CORE_NAMES: [&str; 9] = [
    "project_archived",
    "project_pending_deletion",
    "rate_limit",
    "check_in_limit",
    "too_large",
    "malformed",
    "no_room",
    "low_disk",
    "not_saved",
];

/// The most bytes a name has, and words.
const LONGEST_NAME: usize = 40;
const LONGEST_WORDS: usize = 120;

impl Reason {
    /// `name` has 1 to 40 of `a` to `z`, `0` to `9` and `_`, and is not one of the core's. `words` have 1 to 120 bytes
    /// and no control characters. Anything else panics: SDKs read the name in a header, and people the words in a page.
    pub const fn new(name: &'static str, words: &'static str) -> Self {
        let bytes = name.as_bytes();
        assert!(
            !bytes.is_empty() && bytes.len() <= LONGEST_NAME,
            "the name of a reason has 1 to 40 bytes"
        );
        let mut at = 0;
        while at < bytes.len() {
            let byte = bytes[at];
            assert!(
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_',
                "the name of a reason has only a to z, 0 to 9 and _"
            );
            at += 1;
        }
        let mut core = 0;
        while core < CORE_NAMES.len() {
            assert!(
                !same(CORE_NAMES[core], name),
                "the name of a reason is one of the core's own"
            );
            core += 1;
        }
        let bytes = words.as_bytes();
        assert!(
            !bytes.is_empty() && bytes.len() <= LONGEST_WORDS,
            "the words of a reason have 1 to 120 bytes"
        );
        let mut at = 0;
        while at < bytes.len() {
            assert!(
                !bytes[at].is_ascii_control(),
                "the words of a reason have no control characters"
            );
            at += 1;
        }
        Self { name, words }
    }

    pub fn name(&self) -> &'static str {
        self.name
    }

    pub fn words(&self) -> &'static str {
        self.words
    }
}

impl fmt::Debug for Reason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name)
    }
}

const fn same(one: &str, other: &str) -> bool {
    let (one, other) = (one.as_bytes(), other.as_bytes());
    if one.len() != other.len() {
        return false;
    }
    let mut at = 0;
    while at < one.len() {
        if one[at] != other[at] {
            return false;
        }
        at += 1;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::{CORE_NAMES, Reason};
    use crate::losses;

    #[test]
    fn the_core_knows_its_own_names() {
        for name in CORE_NAMES {
            assert!(losses::Reason::named(name).is_some(), "{name}");
        }
        let all = losses::Reason::CORE.map(losses::Reason::name);
        assert_eq!(all, CORE_NAMES);
    }

    #[test]
    #[should_panic(expected = "one of the core's own")]
    fn an_extension_cannot_take_a_name_of_the_core() {
        Reason::new("rate_limit", "over the limit");
    }

    #[test]
    #[should_panic(expected = "only a to z")]
    fn a_name_cannot_break_the_header() {
        Reason::new("quota:org,all", "over the quota");
    }

    #[test]
    #[should_panic(expected = "no control characters")]
    fn words_cannot_break_a_header() {
        Reason::new("quota", "over the quota\r\nset-cookie: a");
    }
}
