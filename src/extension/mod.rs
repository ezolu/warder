//! What a binary built on the core can change (ADR 0017). It passes an [`Extension`] in [`crate::Config`]; Warder's own
//! binary passes [`NoExtension`], which gives every default.
//!
//! The trait and what goes with it may change in any release.

mod handle;
pub(crate) use self::handle::AfterCommit;
mod jobs;
pub(crate) mod pages;
mod people;
pub(crate) mod places;
pub(crate) mod tables;

use std::{fmt, future::Future, pin::Pin, sync::Arc};

pub(crate) use self::jobs::Jobs;
pub use self::people::{
    AcceptError, Browser, CreatedUser, FOUND_AT_MOST, FoundOrganisation, Membership,
    OpenInvitation, Operator, Project, ProjectState, SignIn, Told, TwoFactorUse,
};
pub use self::{
    handle::{Change, Core, Message, Reading},
    jobs::{Job, Next},
    pages::{Access, Link, Markup, Method, Pages, PagesError, Reply, Request, User},
    places::{
        Banner, ClosedOrganisation, Icon, Item, Menu, Organisation, PLACES_WAIT, Places,
        PlacesAnswer, To, Tone, Viewing,
    },
    tables::{Migration, Tables, TablesError},
};
pub use crate::{
    mailer::{Email, Of},
    people::{CreateError, Created, NewUser, Owner},
};

/// The name with which an Organisation called `name` would be created, by [`Core::create_organisation`] or
/// [`Change::create_organisation`], or the error that either would give for that name. It is the rule that both follow,
/// and nothing else of the installation is read: the name is trimmed, and then has 1 to 100 characters, none of them a
/// control character. Another Organisation may have the same name.
pub fn organisation_name(name: &str) -> Result<String, CreateError> {
    crate::people::checked_name(name)
}

/// Answers the core's questions. Each has a default, which is what Warder itself does.
///
/// It is one trait for all of them (ADR 0017), and what it adds goes here as well: its tables, jobs and commands are
/// further methods that add nothing by default, as are its pages, what it puts into the core's pages and the switch for
/// many Organisations, and what later becomes of it too. What it does to the core, such as closing an Organisation, it
/// does through the [`Core`].
pub trait Extension: Send + Sync + 'static {
    /// Whether the installation holds one Organisation or many (ADR 0017). It is code, not a setting: it is asked once, as
    /// the server starts. With many, each address of an Organisation's pages starts with `/o/<id>` (ADR 0019), first-run
    /// setup is off, Organisations are created with [`Core::create_organisation`], and ingest and Notifications share
    /// their room among Organisations first. By default there is one.
    fn organisations(&self) -> Organisations {
        Organisations::One
    }

    /// Whether the installation starts with the Log disk cap (ADRs 0008 and 0018), which an Operator can turn off, set or turn on
    /// again on the Settings page. It is asked as the server starts, and holds until an Operator first saves the limits
    /// that protect the disk; from then on what they saved holds. By default it does.
    fn starts_with_log_disk_cap(&self) -> bool {
        true
    }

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

    /// Is `member` an Operator, who runs the installation (ADR 0018)? It is asked at each request to what is the
    /// Operator's, and wherever a page shows or hides it. It is an ordinary call: answer from memory. It may not wait,
    /// use the disk or the network, or fail. By default, with one Organisation, every Owner is one; with many, nobody
    /// is, as the Owners of an Organisation do not run the installation.
    fn is_operator(&self, member: &Member) -> bool {
        self.organisations() == Organisations::One && member.role == Role::Owner
    }

    /// Whether an Operator has to use 2FA. If so, a User who does not is none, whatever [`Extension::is_operator`]
    /// answers: the core looks at their 2FA as it is at each request, wherever it asks who is an Operator, so turning 2FA
    /// on or off counts at once. It is an ordinary call: answer from memory. By default they need not.
    fn operators_use_two_factor(&self) -> bool {
        false
    }

    /// What the limits of the Organisation with the id `organisation_id` are (ADR 0017). The core asks each time expiry
    /// runs, for each Organisation, and at each Invitation and each new link for one. Expiry runs when what is stored
    /// expires by the last answers, at the [`Limits::valid_until`] of each, and at once after [`Change::limits_changed`].
    /// It never asks while it holds the writer, so the answer may read the Extension's own tables.
    ///
    /// This call itself returns at once; any work goes into the future of [`LimitsAnswer::when`]. An answer that has not
    /// come within [`LIMITS_WAIT`], or is [`Unreadable`], means that the limits cannot be read: the Organisation's expiry
    /// is skipped until the next run, never run with the installation's Retention periods, and an Invitation is refused
    /// with "try again". By default every limit is the installation's, and there is none on Invitations or recipients.
    fn limits(&self, organisation_id: i64) -> LimitsAnswer {
        let _ = organisation_id;
        LimitsAnswer::now(Ok(Limits::default()))
    }

    /// The tables that it keeps in the main database, if any. Their migrations run as the server starts, after the
    /// core's. Its SQL can reach nothing but them, through [`Core`]: an attempt on any other table fails. They may hold the
    /// core's ids, but not refer to its tables, as SQLite would have to read those. Backups hold them with the rest. Nothing
    /// of them expires by itself: its jobs delete what it no longer needs, and [`Extension::purge_project`] what it keeps
    /// about a Project that is purged. By default there are none.
    fn tables(&self) -> Option<Tables> {
        None
    }

    /// The server has opened its storage and run the migrations, and hands over the [`Core`]. It is called once, as the
    /// server starts, before the jobs start and before the first command. By default it does nothing.
    fn start(&self, core: &Core) {
        let _ = core;
    }

    /// The jobs that it runs in the background. By default there are none.
    fn jobs(&self) -> Vec<Arc<dyn Job>> {
        Vec::new()
    }

    /// The commands that it adds to the command line, which the running server does: they go through its socket, as
    /// `warder recover` does (ADR 0011). No server has to run to show them in `--help`. By default there are none.
    fn commands(&self) -> &'static [CommandInfo] {
        &[]
    }

    /// Does the command called `name`, one of [`Extension::commands`], with its arguments in their order, and answers what
    /// to print or, as an `Err`, why it was not done, in words for the person who typed it. It runs on the running server.
    fn command(&self, core: Core, name: &str, arguments: Vec<String>) -> CommandAnswer {
        let _ = (core, arguments);
        let name = name.to_owned();
        Box::pin(async move { Err(format!("there is no command {name}")) })
    }

    /// The pages that it adds (ADR 0019), which look and behave like the core's: it renders the middle of each, and the
    /// core checks who may open it, puts the frame around it and builds its links. It is asked once, as the server starts,
    /// before anything else; the server does not start if an address is one of the core's. By default there are none.
    fn pages(&self) -> Pages {
        Pages::new()
    }

    /// What it puts into the places of the core's page that `viewing` describes (ADR 0019). The core asks once for each
    /// request for a page, before the page is drawn, so also for a form that then only sends the browser on. It may not
    /// use the network to answer.
    ///
    /// This call itself returns at once; any work goes into the future of [`PlacesAnswer::when`]. If the answer is
    /// [`Unreadable`], has not come within [`PLACES_WAIT`], or the Extension panics, the page is drawn without any of it,
    /// and that is logged. By default it puts nothing anywhere.
    fn places(&self, viewing: &Viewing) -> PlacesAnswer {
        let _ = viewing;
        PlacesAnswer::now(Ok(Places::default()))
    }

    /// Deletes what it keeps about the Project with the id `project`, which is being purged (ADR 0013), in the
    /// transaction that deletes the Project's own row: it is gone from then on, and its id is never used again. What it
    /// keeps after that is its own choice, such as what was counted for a bill. It may keep an email to send once the transaction
    /// commits, with [`Change::send_email`]. By default it deletes nothing.
    fn purge_project(
        &self,
        change: &Change<'_>,
        project: i64,
    ) -> Result<(), crate::storage::Error> {
        let _ = (change, project);
        Ok(())
    }
}

/// How many Organisations an installation holds, as [`Extension::organisations`] says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Organisations {
    /// One, which first-run setup makes. Warder's own.
    One,
    /// Many, which the Extension creates. `/` sends a User who belongs to none of them to `without_any`, an address
    /// within Warder written as the core's are, such as one of the Extension's own pages; one that leads anywhere else
    /// stops the server from starting.
    Many { without_any: &'static str },
}

impl Organisations {
    pub(crate) fn are_many(self) -> bool {
        matches!(self, Self::Many { .. })
    }

    /// How room and places are shared (ADR 0014): among Organisations first where there are many.
    pub(crate) fn sharing(self) -> crate::room::Sharing {
        match self {
            Self::One => crate::room::Sharing::Projects,
            Self::Many { .. } => crate::room::Sharing::Organisations,
        }
    }
}

/// A command that an Extension adds, as `--help` shows it.
#[derive(Clone, Copy, Debug)]
pub struct CommandInfo {
    /// Such as `plan`. It may not be one of the core's.
    pub name: &'static str,
    /// What it does, in a line.
    pub about: &'static str,
    /// What it takes, in order. Each is required.
    pub arguments: &'static [Argument],
}

/// One argument of a [`CommandInfo`].
#[derive(Clone, Copy, Debug)]
pub struct Argument {
    /// Such as `organisation`.
    pub name: &'static str,
    pub help: &'static str,
}

/// What [`Extension::command`] returns: what to print, or why it was not done.
pub type CommandAnswer = Pin<Box<dyn Future<Output = Result<String, String>> + Send>>;

pub use crate::people::Role;

/// Who is asked about in [`Extension::is_operator`]: a User as a Member of one Organisation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Member {
    pub user_id: i64,
    pub organisation_id: i64,
    pub role: Role,
}

/// An Organisation's limits. `None` is the installation's setting, or no limit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Limits {
    /// How many whole days Events are kept after the day on which they arrived, with the runs of Cron Monitors and the
    /// counts of what SDKs dropped. From 1 to 3,650; a number outside is taken as the nearest of those.
    pub event_days: Option<u32>,
    /// The same for Logs.
    pub log_days: Option<u32>,
    /// How many Invitations, and new links for one, the Organisation may make in 24 hours.
    pub invitations_a_day: Option<u32>,
    /// How many addresses its email Channels may send to (ADR 0023).
    pub email_recipients: Option<u32>,
    /// Until when this answer holds, if it is known to change then, such as to shorter Retention periods. Expiry asks
    /// again at that time, also on an installation that is idle, so that what is then older than the new answer's
    /// periods goes at once rather than at the next run that the old answer set. A time that has passed is no reason to
    /// ask again. Expiry runs for these at most once a minute: one that comes sooner after the last run for one counts
    /// as a minute after it.
    pub valid_until: Option<jiff::Timestamp>,
}

/// The limits, or what goes into the places of a page, cannot be read now. Say why in the Extension's own log; the core
/// logs only that it happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unreadable;

/// How long the core waits for an answer of [`Extension::limits`] before it takes the limits as unreadable.
pub const LIMITS_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// What [`Extension::limits`] returns.
pub struct LimitsAnswer(Answering);

enum Answering {
    Now(Result<Limits, Unreadable>),
    Later(Pin<Box<dyn Future<Output = Result<Limits, Unreadable>> + Send>>),
}

impl LimitsAnswer {
    pub fn now(limits: Result<Limits, Unreadable>) -> Self {
        Self(Answering::Now(limits))
    }

    /// Answered once `answer` has finished.
    pub fn when(answer: impl Future<Output = Result<Limits, Unreadable>> + Send + 'static) -> Self {
        Self(Answering::Later(Box::pin(answer)))
    }

    /// The answer, if it is there without waiting.
    pub(crate) fn at_once(self) -> Result<Result<Limits, Unreadable>, Self> {
        match self.0 {
            Answering::Now(limits) => Ok(limits.map(Limits::checked)),
            later => Err(Self(later)),
        }
    }

    /// Waits for the answer for up to [`LIMITS_WAIT`] of `clock`.
    pub(crate) async fn within(
        self,
        clock: &crate::Clock,
        organisation_id: i64,
    ) -> Result<Limits, Unreadable> {
        let answered = match self.0 {
            Answering::Now(limits) => limits,
            Answering::Later(answer) => {
                let deadline = clock.now() + LIMITS_WAIT;
                tokio::select! {
                    biased;
                    limits = answer => limits,
                    () = clock.sleep_until(deadline) => {
                        tracing::warn!(organisation = organisation_id, "the Extension did not say the limits of an Organisation in time");
                        return Err(Unreadable);
                    }
                }
            }
        };
        if answered.is_err() {
            tracing::warn!(
                organisation = organisation_id,
                "the Extension could not say the limits of an Organisation"
            );
        }
        answered.map(Limits::checked)
    }
}

impl Limits {
    /// The same, with the Retention periods between 1 and 3,650 days.
    fn checked(self) -> Self {
        let days =
            |days: Option<u32>| days.map(|days| days.clamp(1, crate::keeping::Settings::MOST_DAYS));
        Self {
            event_days: days(self.event_days),
            log_days: days(self.log_days),
            ..self
        }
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
const CORE_NAMES: [&str; 10] = [
    "organization_closed",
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
