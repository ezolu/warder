//! Channels, the Alert rules that send Notifications to them, and the tests that people send.
//!
//! What a Channel connects to, with its secrets, is a [`Connection`]. It is read only to send something. A [`Channel`],
//! which the pages show, has nothing of it.

mod gathering;
mod rules;
mod sending;
mod testing;
pub mod webhook;

use std::sync::Arc;

use jiff::Timestamp;
use rusqlite::{OptionalExtension, Row, Transaction, types::Type};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::sync::{Semaphore, watch};

pub use self::{
    rules::{AlertRule, Happenings, Saved, Settings},
    sending::Notifying,
};
use self::{
    testing::Tests,
    webhook::{Address, Secret, Webhook},
};
use crate::{
    Clock,
    links::Links,
    outbound::{Connector, Outbound, Problem},
    people::{Member, hex},
    projects::Project,
    storage::{self, Storage, timestamp},
};

/// One destination, as the pages show it.
pub struct Channel {
    pub id: i64,
    pub name: String,
    pub is_on: bool,
    /// The last test since it has had this connection.
    pub test: Option<Test>,
    /// The Notifications that wait for it, if any do.
    pub waiting: Option<Waiting>,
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
}

impl Outcome {
    /// Whether the receiver took it.
    pub fn is_delivered(self) -> bool {
        matches!(self, Self::Answered(200..=299))
    }
}

/// How a Channel sends, with its secrets.
// So it cannot be printed.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Connection {
    Webhook(Webhook),
}

impl Connection {
    /// Sends `notification` in one attempt.
    async fn send(
        &self,
        connector: &Connector,
        notification: &Notification,
        now: Timestamp,
    ) -> Outcome {
        match self {
            Self::Webhook(webhook) => webhook.send(connector, notification, now).await,
        }
    }
}

/// How many Notifications and tests are sent at the same time. More wait for their turn.
const MOST_AT_ONCE: usize = 16;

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
    /// One for each Notification or test that may be sent now.
    places: Arc<Semaphore>,
    /// Since when the Operator has muted all Notifications, if they have. It follows the database.
    muted: Arc<watch::Sender<Option<Timestamp>>>,
}

impl Channels {
    pub fn new(storage: Storage, clock: Clock, links: Links, outbound: Outbound) -> Self {
        Self {
            connector: Connector::new(outbound, clock.clone()),
            tests: Tests::default(),
            places: Arc::new(Semaphore::new(MOST_AT_ONCE)),
            muted: Arc::default(),
            storage,
            clock,
            links,
        }
    }

    /// Those of `project`, by name.
    pub async fn all(&self, project: &Project) -> Result<Vec<Channel>, storage::Error> {
        let project = project.id;
        // Asked before and after, so that a test that starts or ends meanwhile does not look interrupted.
        let mut under_way = self.tests.under_way();
        let find = move |transaction: &Transaction<'_>| {
            let mut query = transaction.prepare_cached(
                "SELECT id, name, is_on, tested_at, test_outcome,
                    (SELECT count(*) FROM notifications WHERE channel_id = channels.id),
                    (SELECT count(*) FROM notifications JOIN notified_issues ON notification_id = notifications.id
                        WHERE channel_id = channels.id),
                    (SELECT min(due_at) FROM notifications WHERE channel_id = channels.id)
                FROM channels WHERE project_id = ?1 ORDER BY name COLLATE NOCASE, id",
            )?;
            let channels = query.query_map([project], |row| {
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
                Ok(Channel {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    is_on: row.get(2)?,
                    test: test.transpose()?,
                    waiting,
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
        let (organisation, project) = (project.organisation_id, project.id);
        let add = move |transaction: &Transaction<'_>| {
            transaction.execute(
                "INSERT INTO channels (organisation_id, project_id, name, connection) VALUES (?1, ?2, ?3, ?4)",
                (organisation, project, name, to_json(&connection)),
            )?;
            Ok::<_, storage::Error>(transaction.last_insert_rowid())
        };
        let channel = self.storage.write(add).await?;
        let by = &by.user.email;
        tracing::info!(project, channel, by, "added a Channel");
        Ok(secret)
    }

    /// Changes the name of the Channel with the id `channel`, and its address if there is a new one. Returns whether there
    /// is such a Channel.
    pub async fn change(
        &self,
        by: &Member,
        project: &Project,
        channel: i64,
        name: String,
        address: Option<Address>,
    ) -> Result<bool, storage::Error> {
        let reconnects = address.is_some();
        let project = project.id;
        let change = move |transaction: &Transaction<'_>| {
            let sql = "UPDATE channels SET name = ?3 WHERE id = ?1 AND project_id = ?2";
            let found = transaction.execute(sql, (channel, project, name))? == 1;
            if let Some(address) = address {
                reconnect(transaction, project, channel, |webhook| {
                    webhook.address = address;
                })?;
            }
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
            let change = |webhook: &mut Webhook| webhook.secret = new;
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
    /// deleted. Returns whether there is such a Channel.
    pub async fn turn(
        &self,
        by: &Member,
        project: &Project,
        channel: i64,
        on: bool,
    ) -> Result<bool, storage::Error> {
        let project = project.id;
        let turn = move |transaction: &Transaction<'_>| {
            let sql = "UPDATE channels SET is_on = ?3 WHERE id = ?1 AND project_id = ?2";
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
            let by = &by.user.email;
            tracing::info!(project, channel, on, by, "turned a Channel on or off");
        }
        Ok(found)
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

/// Changes what a webhook Channel connects to, and forgets its last test, which was about something else. Returns whether
/// there is such a Channel.
fn reconnect(
    transaction: &Transaction<'_>,
    project: i64,
    channel: i64,
    change: impl FnOnce(&mut Webhook),
) -> rusqlite::Result<bool> {
    let sql = "SELECT connection FROM channels WHERE id = ?1 AND project_id = ?2";
    let found = transaction.query_row(sql, (channel, project), |row| from_json(row, 0));
    let Some(mut connection) = found.optional()?.flatten() else {
        return Ok(false);
    };
    let Connection::Webhook(webhook) = &mut connection;
    change(webhook);
    transaction.execute(
        "UPDATE channels SET connection = ?2, test_id = NULL, tested_at = NULL, test_outcome = NULL
        WHERE id = ?1",
        (channel, to_json(&connection)),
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
