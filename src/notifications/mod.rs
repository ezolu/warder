//! Channels, the Alert rules that send Notifications to them, and the tests that people send.
//!
//! What a Channel connects to, with its secrets, is a [`Connection`]. It is read only to send something. A [`Channel`],
//! which the pages show, has nothing of it.

mod chat;
pub mod email;
mod gathering;
mod pausing;
mod places;
pub mod recipients;
mod rules;
mod sending;
mod testing;
pub mod webhook;

use std::sync::Arc;

use aws_lc_rs::digest;
use jiff::{SignedDuration, Timestamp};
use rusqlite::{OptionalExtension, Row, Transaction, types::Type};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::sync::watch;

pub(crate) use self::pausing::mail_server_changed;
pub use self::{
    chat::{BotToken, ChatId},
    pausing::Stop,
    rules::{AlertRule, Happenings, Saved, Settings},
    sending::{Notifying, ServerHeldBack},
};
use self::{
    chat::{Chat, Telegram},
    email::Mail,
    places::Places,
    testing::Tests,
    webhook::{Address, Secret, Webhook},
};
use crate::{
    Clock,
    links::Links,
    mailer::{Mailer, Step},
    outbound::{Connector, Outbound, Problem},
    people::{Member, hex},
    projects::Project,
    room::Sharing,
    storage::{self, Storage, timestamp},
};

/// One destination, as the pages show it.
pub struct Channel {
    pub id: i64,
    pub name: String,
    pub kind: Kind,
    pub is_on: bool,
    /// The last test since it has had this connection.
    pub test: Option<Test>,
    /// The Notifications that wait for it, if any do.
    pub waiting: Option<Waiting>,
    /// Why it does not send now, if anything is in the way.
    pub held_back: Option<HeldBack>,
    /// How many Notifications waited a day for it and were dropped, since it was last turned on.
    pub dropped: i64,
    /// Who an email Channel sends to.
    pub recipient: Option<Recipient>,
    /// Whether an email Channel sends through an SMTP server of its own.
    pub has_own_smtp: bool,
}

/// Who an email Channel sends to.
pub enum Recipient {
    Member {
        /// Of their membership.
        id: i64,
        name: String,
        email: String,
        /// Whether they want this Organisation's Notifications by email.
        wants_emails: bool,
    },
    /// A Member who has left or was removed, with the name that they had.
    Former {
        name: String,
    },
    Address(String),
}

/// Who an email Channel is to send to, as it was chosen.
pub enum To {
    /// By the id of their membership.
    Member(i64),
    /// Another address. If it is a Member's, they are chosen.
    Address(String),
}

/// A Channel that emails a Member, for the pages about them.
pub struct EmailsMember {
    /// The id of their membership.
    pub member: i64,
    pub channel_name: String,
    pub project: i64,
    pub project_name: String,
}

/// In SQL, whether the Channel `channels` may send now as far as its recipient goes: it has one, if it is a Member, they
/// want the emails, and if it is another address that has to confirm (ADR 0023), it did and has not stopped them. A
/// Channel that may not gathers nothing.
const HAS_RECIPIENT: &str = "(channels.recipient_member IS NULL OR EXISTS (SELECT 1 FROM members
    WHERE members.id = channels.recipient_member AND members.notification_emails))
    AND (NOT channels.shared_sender OR channels.recipient_address IS NULL OR EXISTS (SELECT 1 FROM email_recipients
        WHERE email_recipients.organisation_id = channels.organisation_id
            AND email_recipients.address = channels.recipient_address
            AND email_recipients.confirmed_at IS NOT NULL AND email_recipients.stopped_at IS NULL))";

/// Why a Channel that is on does not send.
pub enum HeldBack {
    Stopped {
        at: Timestamp,
        stop: Stop,
    },
    /// After a temporary failure, with what came of the last attempt.
    Paused {
        until: Timestamp,
        after: Outcome,
    },
    /// Because the receiver asked to be left alone for so long.
    Asked {
        until: Timestamp,
    },
    /// Because the provider limits this server, and so every Channel of it.
    Limited {
        until: Timestamp,
    },
    /// It sent 5 quickly, and the next waits for its turn.
    Spaced {
        until: Timestamp,
    },
    /// Every email through the installation's mail server waits, after it failed.
    MailServer {
        until: Timestamp,
        after: Outcome,
    },
    /// Its recipient was a Member, who is no longer.
    NeedsRecipient,
    /// Its recipient, a Member, turned off this Organisation's Notification emails.
    TurnedOff,
    /// Its recipient, another address, has not confirmed yet.
    Unconfirmed(recipients::Unconfirmed),
    /// Its recipient, another address, stopped the Organisation's emails.
    StoppedByRecipient {
        at: Timestamp,
    },
}

pub struct Waiting {
    pub notifications: i64,
    /// In all of them. One can be in more than one.
    pub issues: i64,
    /// When the first of them is due.
    pub next_at: Timestamp,
}

pub struct Test {
    pub at: Timestamp,
    pub state: TestState,
}

pub enum TestState {
    UnderWay,
    Settled(Outcome),
    /// Warder stopped, or the Channel was turned off, before it was known what came of it.
    Interrupted,
}

/// What came of one attempt to send something. It is stored, so never rename one. It holds nothing else that the receiver
/// said, so that nobody can read from a network through a Channel.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// With this HTTP status, which can also be a refusal.
    Answered(u16),
    Failed(Problem),
    /// The provider said that it limits this server's own address, and so all of its Channels.
    Limited,
    /// The mail server took the email.
    Mailed,
    /// The mail server refused at `step`, with its code if it gave one. Without one, it offers nothing there that Warder
    /// can use, such as a way to sign in.
    MailRefused {
        step: Step,
        code: Option<u16>,
    },
    /// The mail server's answer at `step` was missing, or could not be read.
    MailFailed {
        step: Step,
    },
    /// An email was to go through the installation's mail server, and there is none.
    NoMailServer,
}

impl Outcome {
    /// Whether the receiver took it.
    pub fn is_delivered(self) -> bool {
        matches!(self, Self::Answered(200..=299) | Self::Mailed)
    }

    /// What to know about one that was not delivered, and what to do, for a page or an email.
    pub fn explained(self) -> String {
        let text = match self {
            Self::Answered(status @ 300..=399) => {
                return format!(
                    "The receiver sent Warder on to another address (status {status}), and Warder does not \
                    follow. Enter the address that it leads to."
                );
            }
            Self::Answered(status) => {
                return format!("The receiver refused it with the status {status}.");
            }
            Self::MailRefused {
                step,
                code: Some(code),
            } => {
                return format!(
                    "The mail server refused {} with the code {code}.",
                    what_of(step)
                );
            }
            Self::MailRefused { step, code: None } => {
                return format!(
                    "The mail server offers nothing that Warder can use for {}.",
                    what_of(step)
                );
            }
            Self::MailFailed { step } => {
                return format!(
                    "The mail server gave no answer that Warder could read, at {}.",
                    what_of(step)
                );
            }
            Self::Mailed => "The mail server took it.",
            Self::NoMailServer => {
                "This server has no mail server to send email through. The Operator can set one, or the Channel can \
                have an SMTP server of its own."
            }
            Self::Limited => {
                "The provider limits what this server sends, to every one of its Channels, so they all wait. \
                Nothing is wrong with this Channel."
            }
            Self::Failed(problem) => match problem {
                Problem::Blocked => {
                    "The address is blocked, because it is not a public one. The Operator of this server can \
                    allow it with the setting CHANNEL_HOSTS."
                }
                Problem::Unencrypted => {
                    "Connections without encryption are blocked. Use an address that starts with https. The \
                    Operator of this server can also allow it with the setting CHANNEL_HOSTS."
                }
                Problem::NotListed => {
                    "The address is blocked, because this server sends only to hosts that are listed. The \
                    Operator of this server can allow it with the setting CHANNEL_HOSTS."
                }
                Problem::NoAddress => "The host in the address was not found.",
                Problem::NoConnection => "The receiver could not be reached.",
                Problem::Certificate => {
                    "The receiver’s certificate is not valid for the host in the address, or this server does \
                    not trust it."
                }
                Problem::NoEncryption => "No encrypted connection to the receiver could be made.",
                Problem::NoAnswer => "The receiver did not give a valid answer.",
                Problem::TimeIsUp => "The receiver took longer than 10 seconds.",
            },
        };
        text.to_owned()
    }
}

/// What a mail server was asked at `step`, as in "refused {}".
fn what_of(step: Step) -> &'static str {
    match step {
        Step::Connection => "the connection",
        Step::Encryption => "to encrypt the connection",
        Step::SignIn => "the sign-in",
        Step::Sender => "the sender",
        Step::Recipient => "the recipient",
        Step::Message => "the email",
    }
}

/// What came of one attempt, with what the receiver asked for.
#[derive(Clone, Copy, Debug)]
struct Attempt {
    outcome: Outcome,
    /// How long it asked to be left alone, if it said.
    wait: Option<SignedDuration>,
}

/// The kinds of Channel. The name of each is stored, so never rename one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Webhook,
    Slack,
    Mattermost,
    Discord,
    Telegram,
    Teams,
    Email,
}

impl Kind {
    pub const ALL: [Self; 7] = [
        Self::Email,
        Self::Slack,
        Self::Mattermost,
        Self::Discord,
        Self::Telegram,
        Self::Teams,
        Self::Webhook,
    ];

    /// As it is stored, and as forms send it.
    pub fn key(self) -> &'static str {
        match self {
            Self::Webhook => "webhook",
            Self::Slack => "slack",
            Self::Mattermost => "mattermost",
            Self::Discord => "discord",
            Self::Telegram => "telegram",
            Self::Teams => "teams",
            Self::Email => "email",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|it| it.key() == key)
    }

    /// As people call it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Webhook => "Webhook",
            Self::Slack => "Slack",
            Self::Mattermost => "Mattermost",
            Self::Discord => "Discord",
            Self::Telegram => "Telegram",
            Self::Teams => "Teams",
            Self::Email => "Email",
        }
    }

    /// The least time between two messages to the same destination (ADR 0024).
    fn gap(self) -> SignedDuration {
        match self {
            Self::Webhook | Self::Email => SignedDuration::ZERO,
            Self::Slack | Self::Mattermost => SignedDuration::from_secs(1),
            Self::Discord => SignedDuration::from_secs(2),
            Self::Telegram => SignedDuration::from_secs(4),
            Self::Teams => SignedDuration::from_secs(13),
        }
    }
}

/// The kinds of Channel that post to a chat through its incoming webhook.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatKind {
    Slack,
    Mattermost,
    Discord,
    Teams,
}

impl From<ChatKind> for Kind {
    fn from(chat: ChatKind) -> Self {
        match chat {
            ChatKind::Slack => Self::Slack,
            ChatKind::Mattermost => Self::Mattermost,
            ChatKind::Discord => Self::Discord,
            ChatKind::Teams => Self::Teams,
        }
    }
}

impl Kind {
    /// Which kind of chat it is, if it is one.
    pub fn chat(self) -> Option<ChatKind> {
        match self {
            Self::Slack => Some(ChatKind::Slack),
            Self::Mattermost => Some(ChatKind::Mattermost),
            Self::Discord => Some(ChatKind::Discord),
            Self::Teams => Some(ChatKind::Teams),
            Self::Webhook | Self::Telegram | Self::Email => None,
        }
    }
}

/// The key of a destination of the kind `kind`, from what tells it apart, which can be secret.
fn destination_key(kind: Kind, exactly: &str) -> String {
    let hash = digest::digest(&digest::SHA256, exactly.as_bytes());
    format!("{}:{}", kind.key(), hex(hash.as_ref()))
}

/// In SQL, the key in `destinations` of the pause of the provider of a Channel's `destination`, for everyone. Only
/// [`pausing`] writes it.
const LIMITED: &str = "'limited:' || substr(destination, 1, instr(destination, ':') - 1)";

/// How a Channel sends, with its secrets.
// So it cannot be printed.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Connection {
    Webhook(Webhook),
    Slack(Chat),
    Mattermost(Chat),
    Discord(Chat),
    Telegram(Telegram),
    Teams(Chat),
    Email(Mail),
}

impl Connection {
    fn kind(&self) -> Kind {
        match self {
            Self::Webhook(_) => Kind::Webhook,
            Self::Slack(_) => Kind::Slack,
            Self::Mattermost(_) => Kind::Mattermost,
            Self::Discord(_) => Kind::Discord,
            Self::Telegram(_) => Kind::Telegram,
            Self::Teams(_) => Kind::Teams,
            Self::Email(_) => Kind::Email,
        }
    }

    /// Sends `notification` in one attempt.
    async fn send(
        &self,
        channels: &Channels,
        notification: &Notification,
        now: Timestamp,
    ) -> Attempt {
        let connector = &channels.connector;
        match self {
            Self::Email(mail) => mail.send(channels, notification, now).await,
            Self::Webhook(webhook) => webhook.send(connector, notification, now).await,
            Self::Telegram(telegram) => telegram.send(connector, notification).await,
            Self::Slack(chat) => chat.send(ChatKind::Slack, connector, notification).await,
            Self::Mattermost(chat) => {
                chat.send(ChatKind::Mattermost, connector, notification)
                    .await
            }
            Self::Discord(chat) => chat.send(ChatKind::Discord, connector, notification).await,
            Self::Teams(chat) => chat.send(ChatKind::Teams, connector, notification).await,
        }
    }

    /// The key of where it sends. Channels with the same one share what the receiver asks for, and the time between two
    /// messages.
    fn destination(&self) -> String {
        match self {
            Self::Webhook(webhook) => webhook.destination(),
            Self::Email(mail) => mail.destination(),
            Self::Telegram(telegram) => telegram.destination(),
            Self::Slack(chat) => chat.destination(ChatKind::Slack),
            Self::Mattermost(chat) => chat.destination(ChatKind::Mattermost),
            Self::Discord(chat) => chat.destination(ChatKind::Discord),
            Self::Teams(chat) => chat.destination(ChatKind::Teams),
        }
    }

    /// Changes what it connects to as `change` says. Returns whether `change` is about this kind.
    fn change(&mut self, change: Reconnect) -> bool {
        match (self, change) {
            (Self::Webhook(Webhook { address, .. }), Reconnect::Address(new))
            | (
                Self::Slack(Chat { address })
                | Self::Mattermost(Chat { address })
                | Self::Discord(Chat { address })
                | Self::Teams(Chat { address }),
                Reconnect::Address(new),
            ) => *address = new,
            (Self::Webhook(webhook), Reconnect::Secret(secret)) => webhook.secret = secret,
            (Self::Telegram(telegram), Reconnect::Telegram { token, chat }) => {
                if let Some(token) = token {
                    telegram.token = token;
                }
                if let Some(chat) = chat {
                    telegram.chat = chat;
                }
            }
            _ => return false,
        }
        true
    }
}

/// What a new chat Channel connects to.
pub enum Connect {
    /// Slack, Mattermost, Discord or Teams, with the address of its incoming webhook.
    Chat(ChatKind, Address),
    Telegram {
        token: BotToken,
        chat: ChatId,
    },
}

/// What changes about what a Channel connects to.
pub enum Reconnect {
    /// For a webhook, or a chat's incoming webhook.
    Address(Address),
    Secret(Secret),
    Telegram {
        token: Option<BotToken>,
        chat: Option<ChatId>,
    },
}

/// One message. Its id and body stay the same however often it is sent, so that a receiver can tell.
struct Notification {
    id: String,
    body: String,
}

impl Notification {
    fn new(body: &serde_json::Value) -> Self {
        let mut id = [0; 16];
        getrandom::fill(&mut id).expect("the system has random bytes");
        Self {
            id: format!("msg_{}", hex(&id)),
            body: body.to_string(),
        }
    }
}

/// Cloning it is cheap, and gives the same one.
#[derive(Clone)]
pub struct Channels {
    storage: Storage,
    clock: Clock,
    links: Links,
    connector: Connector,
    tests: Tests,
    places: Places,
    /// For email Channels, and for the Owners and Admins when a Channel stops.
    mailer: Mailer,
    /// Since when the Operator has muted all Notifications, if they have. It follows the database.
    muted: Arc<watch::Sender<Option<Timestamp>>>,
}

impl Channels {
    pub fn new(
        storage: Storage,
        clock: Clock,
        links: Links,
        outbound: Outbound,
        mailer: Mailer,
        sharing: Sharing,
    ) -> Self {
        Self {
            connector: Connector::new(outbound, clock.clone()),
            tests: Tests::default(),
            // As ingest shares its room.
            places: Places::new(sharing),
            mailer,
            muted: Arc::default(),
            storage,
            clock,
            links,
        }
    }

    /// Those of `project`, by name.
    pub async fn all(&self, project: &Project) -> Result<Vec<Channel>, storage::Error> {
        let (project, now) = (project.id, self.clock.now());
        // Asked before and after, so that a test that starts or ends meanwhile does not look interrupted.
        let mut under_way = self.tests.under_way();
        let find = move |transaction: &Transaction<'_>| {
            let sql = format!(
                "SELECT id, name, is_on, tested_at, test_outcome,
                    (SELECT count(*) FROM notifications WHERE channel_id = channels.id),
                    (SELECT count(*) FROM notifications JOIN notified_issues ON notification_id = notifications.id
                        WHERE channel_id = channels.id),
                    (SELECT min(due_at) FROM notifications WHERE channel_id = channels.id),
                    stopped_at, stopped_for, paused_until, failed_with, spaced_until,
                    (SELECT asked_until FROM destinations WHERE key = destination),
                    (SELECT max(coalesce(asked_until, 0), coalesce(next_at, 0)) FROM destinations
                        WHERE key = {LIMITED}),
                    dropped, (SELECT key FROM json_each(connection)),
                    recipient_member, recipient_name, recipient_address,
                    (SELECT json_array(users.name, users.email,
                        CASE WHEN members.notification_emails THEN json('true') ELSE json('false') END) FROM members
                        JOIN users ON users.id = members.user_id WHERE members.id = recipient_member),
                    json_extract(connection, '$.email.smtp') IS NOT NULL,
                    (SELECT failed_with FROM destinations WHERE key = {LIMITED}),
                    shared_sender AND recipient_address IS NOT NULL, {}
                FROM channels WHERE project_id = ?1 ORDER BY name COLLATE NOCASE, id",
                recipients::STATE
            );
            let mut query = transaction.prepare_cached(&sql)?;
            let channels = query.query_map((project, now.as_millisecond()), |row| {
                let outcome = from_json(row, 4)?;
                let test = row.get::<_, Option<i64>>(3)?.map(|at| {
                    Ok::<_, rusqlite::Error>(Test {
                        at: timestamp(3, at)?,
                        state: outcome.map_or(TestState::Interrupted, TestState::Settled),
                    })
                });
                let waiting = match row.get::<_, Option<i64>>(7)? {
                    Some(next_at) => Some(Waiting {
                        notifications: row.get(5)?,
                        issues: row.get(6)?,
                        next_at: timestamp(7, next_at)?,
                    }),
                    None => None,
                };
                let is_on = row.get(2)?;
                let recipient = recipient(row, 17)?;
                let mut held_back = match is_on {
                    true => pausing::held_back(row, 8, now, waiting.is_some())?,
                    false => None,
                };
                if let (Some(HeldBack::Limited { until }), Some(after)) =
                    (&held_back, from_json(row, 22)?)
                {
                    held_back = Some(HeldBack::MailServer {
                        until: *until,
                        after,
                    });
                }
                match &recipient {
                    Some(Recipient::Former { .. }) if is_on => {
                        held_back = Some(HeldBack::NeedsRecipient);
                    }
                    Some(Recipient::Member {
                        wants_emails: false,
                        ..
                    }) if is_on => held_back = Some(HeldBack::TurnedOff),
                    _ => {}
                }
                let confirms: bool = row.get(23)?;
                if confirms && is_on {
                    let state = recipients::state_of(row, 24)?;
                    if let Some(unsent) = recipients::held_back(state, now)? {
                        held_back = Some(unsent);
                    }
                }
                let kind: String = row.get(16)?;
                let kind = Kind::from_key(&kind).ok_or_else(|| {
                    rusqlite::Error::InvalidColumnType(16, "kind".to_owned(), Type::Text)
                })?;
                Ok(Channel {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    kind,
                    is_on,
                    test: test.transpose()?,
                    waiting,
                    held_back,
                    dropped: row.get(15)?,
                    recipient,
                    has_own_smtp: row.get(21)?,
                })
            })?;
            Ok::<_, storage::Error>(channels.collect::<Result<Vec<_>, _>>()?)
        };
        let mut channels = self.storage.read(find).await?;
        under_way.extend(self.tests.under_way());
        for channel in &mut channels {
            if let Some(test) = &mut channel.test
                && matches!(test.state, TestState::Interrupted)
                && under_way.contains(&channel.id)
            {
                test.state = TestState::UnderWay;
            }
        }
        Ok(channels)
    }

    /// Adds a webhook Channel, and returns the secret that its requests are signed with. It cannot be read again.
    pub async fn add_webhook(
        &self,
        by: &Member,
        project: &Project,
        name: String,
        address: Address,
    ) -> Result<Secret, storage::Error> {
        let secret = Secret::random();
        let connection = Connection::Webhook(Webhook {
            address,
            secret: secret.clone(),
        });
        self.add(by, project, name, connection).await?;
        Ok(secret)
    }

    /// Adds a Channel to a chat. What it connects to cannot be read again.
    pub async fn add_chat(
        &self,
        by: &Member,
        project: &Project,
        name: String,
        connect: Connect,
    ) -> Result<(), storage::Error> {
        let connection = match connect {
            Connect::Chat(ChatKind::Slack, address) => Connection::Slack(Chat { address }),
            Connect::Chat(ChatKind::Mattermost, address) => {
                Connection::Mattermost(Chat { address })
            }
            Connect::Chat(ChatKind::Discord, address) => Connection::Discord(Chat { address }),
            Connect::Chat(ChatKind::Teams, address) => Connection::Teams(Chat { address }),
            Connect::Telegram { token, chat } => Connection::Telegram(Telegram { token, chat }),
        };
        self.add(by, project, name, connection).await
    }

    async fn add(
        &self,
        by: &Member,
        project: &Project,
        name: String,
        connection: Connection,
    ) -> Result<(), storage::Error> {
        let (organisation, project) = (project.organisation_id, project.id);
        let add = move |transaction: &Transaction<'_>| {
            transaction.execute(
                "INSERT INTO channels (organisation_id, project_id, name, connection, destination)
                VALUES (?1, ?2, ?3, ?4, ?5)",
                (
                    organisation,
                    project,
                    name,
                    to_json(&connection),
                    connection.destination(),
                ),
            )?;
            Ok::<_, storage::Error>(transaction.last_insert_rowid())
        };
        let channel = self.storage.write(add).await?;
        let by = &by.user.email;
        tracing::info!(project, channel, by, "added a Channel");
        Ok(())
    }

    /// Changes the name of the Channel with the id `channel`, and what it connects to if `reconnect` says. Returns whether
    /// there is such a Channel, of the kind that `reconnect` is about.
    pub async fn change(
        &self,
        by: &Member,
        project: &Project,
        channel: i64,
        name: String,
        reconnect: Option<Reconnect>,
    ) -> Result<bool, storage::Error> {
        let reconnects = reconnect.is_some();
        let project = project.id;
        let change = move |transaction: &Transaction<'_>| {
            if let Some(change) = reconnect
                && !self::reconnect(transaction, project, channel, change)?
            {
                return Ok(false);
            }
            let sql = "UPDATE channels SET name = ?3 WHERE id = ?1 AND project_id = ?2";
            let found = transaction.execute(sql, (channel, project, name))? == 1;
            Ok::<_, storage::Error>(found)
        };
        let found = self.storage.write(change).await?;
        if found && reconnects {
            self.tests.interrupt(channel);
        }
        if found {
            let by = &by.user.email;
            tracing::info!(project, channel, reconnects, by, "changed a Channel");
        }
        Ok(found)
    }

    /// Gives a webhook Channel another secret, and returns it. `None` if there is no such Channel.
    pub async fn renew_secret(
        &self,
        by: &Member,
        project: &Project,
        channel: i64,
    ) -> Result<Option<Secret>, storage::Error> {
        let (secret, project) = (Secret::random(), project.id);
        let new = secret.clone();
        let change = move |transaction: &Transaction<'_>| {
            let change = Reconnect::Secret(new);
            Ok::<_, storage::Error>(reconnect(transaction, project, channel, change)?)
        };
        if !self.storage.write(change).await? {
            return Ok(None);
        }
        self.tests.interrupt(channel);
        let by = &by.user.email;
        tracing::info!(project, channel, by, "changed the secret of a Channel");
        Ok(Some(secret))
    }

    /// Turns a Channel on or off. While it is off, nothing is sent to it, and the Notifications that waited for it are
    /// deleted. Turning one on that is on resumes it, if it was stopped. Returns whether there is such a Channel.
    pub async fn turn(
        &self,
        by: &Member,
        project: &Project,
        channel: i64,
        on: bool,
    ) -> Result<bool, storage::Error> {
        let project = project.id;
        let turn = move |transaction: &Transaction<'_>| {
            // What waited goes out together, after the stop or pause that this ends.
            let sql = "UPDATE channels SET is_on = ?3, digest_next = failures > 0 OR stopped_at IS NOT NULL,
                failures = 0, failing_since = NULL, failed_with = NULL, paused_until = NULL, stopped_at = NULL,
                stopped_for = NULL, dropped = 0
                WHERE id = ?1 AND project_id = ?2";
            let found = transaction.execute(sql, (channel, project, on))? == 1;
            if found && !on {
                let sql = "DELETE FROM notifications WHERE channel_id = ?1";
                transaction.execute(sql, [channel])?;
            }
            Ok::<_, storage::Error>(found)
        };
        let found = self.storage.write(turn).await?;
        if found {
            if !on {
                self.tests.interrupt(channel);
            }
            self.places.nudge();
            let by = &by.user.email;
            tracing::info!(project, channel, on, by, "turned a Channel on or off");
        }
        Ok(found)
    }

    /// Has the task that sends look again at what waits, as something was put there.
    pub(crate) fn nudge(&self) {
        self.places.nudge();
    }

    /// Ends the tests under way of `channels`.
    pub fn interrupt_tests(&self, channels: &[i64]) {
        for channel in channels {
            self.tests.interrupt(*channel);
        }
    }

    /// Returns whether there was such a Channel.
    pub async fn delete(
        &self,
        by: &Member,
        project: &Project,
        channel: i64,
    ) -> Result<bool, storage::Error> {
        let project = project.id;
        let delete = move |transaction: &Transaction<'_>| {
            let sql = "DELETE FROM channels WHERE id = ?1 AND project_id = ?2";
            let deleted = transaction.execute(sql, (channel, project))?;
            Ok::<_, storage::Error>(deleted == 1)
        };
        let deleted = self.storage.write(delete).await?;
        if deleted {
            self.tests.interrupt(channel);
            let by = &by.user.email;
            tracing::info!(project, channel, by, "deleted a Channel");
        }
        Ok(deleted)
    }
}

/// Puts `message` of an Extension into the queue of each Channel of `project` that may send, due at `now`. Nothing is put
/// there while the Operator has muted all Notifications, nor for a Project that is archived, pending deletion or gone, or
/// whose Organisation is closed. Returns for how many Channels.
pub(crate) fn queue_message(
    main: &Transaction<'_>,
    project: i64,
    message: &crate::extension::Message,
    now: Timestamp,
) -> rusqlite::Result<usize> {
    let muted: bool = main.query_row("SELECT muted_at IS NOT NULL FROM notifying", [], |row| {
        row.get(0)
    })?;
    if muted {
        return Ok(0);
    }
    let message = serde_json::json!({ "title": message.title, "text": message.text });
    main.execute(
        &format!(
            "INSERT INTO notifications (organisation_id, project_id, channel_id, is_digest, due_at, message)
            SELECT channels.organisation_id, channels.project_id, channels.id, 0, ?2, ?3 FROM channels
            JOIN projects ON projects.id = channels.project_id
            JOIN organisations ON organisations.id = projects.organisation_id
            WHERE channels.project_id = ?1 AND channels.is_on AND {HAS_RECIPIENT}
                AND projects.archived_at IS NULL AND projects.deleted_at IS NULL
                AND organisations.closed_at IS NULL"
        ),
        (project, now.as_millisecond(), message.to_string()),
    )
}

/// Drops what waits to be sent to the Channels of `project`, because it is being archived or deleted: nothing about it is
/// sent later.
/// Returns the ids of its Channels, whose tests [`Channels::interrupt_tests`] ends after the commit.
pub fn drop_waiting(main: &Transaction<'_>, project: i64) -> rusqlite::Result<Vec<i64>> {
    main.prepare_cached("DELETE FROM notifications WHERE project_id = ?1")?
        .execute([project])?;
    let mut query = main.prepare_cached("SELECT id FROM channels WHERE project_id = ?1")?;
    let channels = query.query_map([project], |row| row.get(0))?;
    channels.collect()
}

/// The same for every Project of the Organisation with the id `organisation`, which is being closed (ADR 0018).
pub fn drop_waiting_in(main: &Transaction<'_>, organisation: i64) -> rusqlite::Result<Vec<i64>> {
    main.prepare_cached("DELETE FROM notifications WHERE organisation_id = ?1")?
        .execute([organisation])?;
    let mut query = main.prepare_cached("SELECT id FROM channels WHERE organisation_id = ?1")?;
    let channels = query.query_map([organisation], |row| row.get(0))?;
    channels.collect()
}

/// Who an email Channel sends to, from the columns from `first` on: `recipient_member`, `recipient_name`,
/// `recipient_address`, and the Member's name, address and choice about emails as JSON, if they are one.
fn recipient(row: &Row<'_>, first: usize) -> rusqlite::Result<Option<Recipient>> {
    let member: Option<i64> = row.get(first)?;
    let address: Option<String> = row.get(first + 2)?;
    let found: Option<(String, String, bool)> = from_json(row, first + 3)?;
    Ok(match (member, found, address) {
        (Some(id), Some((name, email, wants_emails)), _) => Some(Recipient::Member {
            id,
            name,
            email,
            wants_emails,
        }),
        (Some(_), None, _) => Some(Recipient::Former {
            name: row.get::<_, Option<String>>(first + 1)?.unwrap_or_default(),
        }),
        (None, _, address) => address.map(Recipient::Address),
    })
}

/// Changes what a Channel connects to, and forgets its last test, which was about something else. Returns whether there
/// is such a Channel, of the kind that `change` is about.
fn reconnect(
    transaction: &Transaction<'_>,
    project: i64,
    channel: i64,
    change: Reconnect,
) -> rusqlite::Result<bool> {
    let sql = "SELECT connection FROM channels WHERE id = ?1 AND project_id = ?2";
    let found = transaction.query_row(sql, (channel, project), |row| from_json(row, 0));
    let Some(mut connection): Option<Connection> = found.optional()?.flatten() else {
        return Ok(false);
    };
    if !connection.change(change) {
        return Ok(false);
    }
    transaction.execute(
        "UPDATE channels SET connection = ?2, destination = ?3, test_id = NULL, tested_at = NULL,
            test_outcome = NULL
        WHERE id = ?1",
        (channel, to_json(&connection), connection.destination()),
    )?;
    Ok(true)
}

fn to_json(value: &impl Serialize) -> String {
    serde_json::to_string(value).expect("it can be written as JSON")
}

/// The JSON in a column. The error says nothing of what is there, as it can be secret.
fn from_json<T: DeserializeOwned>(row: &Row<'_>, column: usize) -> rusqlite::Result<Option<T>> {
    let text: Option<String> = row.get(column)?;
    let read = text.map(|text| serde_json::from_str(&text));
    let read = read.transpose();
    read.map_err(|_| rusqlite::Error::InvalidColumnType(column, "JSON".to_owned(), Type::Text))
}
