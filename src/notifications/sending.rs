//! Sends the Notifications that Alert rules gathered, once they are due, and lets the Operator mute them all.
//!
//! One task, [`Notifying`], does it. It wakes when an entry is added to the history of an Issue, when a send ends, when
//! the mute changes, and when the first Notification is due; otherwise it sleeps. A Notification is deleted once a
//! receiver took it, so one that was under way when Warder stopped is sent again, with the same id and body.

use std::collections::{HashMap, HashSet};

use jiff::{SignedDuration, Timestamp};
use rusqlite::{OptionalExtension, Transaction};
use serde_json::json;
use tokio::{
    sync::oneshot,
    task::{Id, JoinHandle, JoinSet},
};

use super::{Channels, Connection, Notification, Outcome, from_json, gathering};
use crate::{
    events::State,
    links::Links,
    people::{Member, Organisation},
    storage::{self, timestamp},
};

/// How many Issues a Notification names. It says how many there were in all.
const MOST_NAMED: usize = 20;

/// How long a Notification waits after the first attempt that failed. It doubles with each, up to an hour.
const FIRST_PAUSE: SignedDuration = SignedDuration::from_secs(2);
const LONGEST_PAUSE: SignedDuration = SignedDuration::from_hours(1);

/// When the database cannot be used, how long until it is tried again.
const RETRY: SignedDuration = SignedDuration::from_secs(10);

impl Channels {
    /// Since when the Operator has muted all Notifications, if they have. Nothing leaves the server then, tests neither.
    pub fn muted_since(&self) -> Option<Timestamp> {
        *self.muted.borrow()
    }

    /// Mutes all Notifications, or lets them go out again. What waits stays, and what happens meanwhile is not sent later.
    pub async fn mute(&self, by: &Member, mute: bool) -> Result<(), storage::Error> {
        let now = self.clock.now().as_millisecond();
        let set = move |transaction: &Transaction<'_>| {
            let muted_at = transaction.query_row(
                "UPDATE notifying SET muted_at = CASE WHEN ?1 THEN coalesce(muted_at, ?2) END RETURNING muted_at",
                (mute, now),
                |row| row.get::<_, Option<i64>>(0),
            )?;
            let since = muted_at.map(|at| timestamp(0, at)).transpose();
            Ok::<_, storage::Error>(since?)
        };
        let muted = self.muted.clone();
        let follow = move |since: &Option<Timestamp>| {
            muted.send_replace(*since);
        };
        self.storage.write_then(set, follow).await?;
        let by = &by.user.email;
        tracing::info!(mute, by, "muted or resumed all Notifications");
        Ok(())
    }

    /// Reads whether the Operator has muted all Notifications.
    async fn load_mute(&self) -> Result<(), storage::Error> {
        let read = |transaction: &Transaction<'_>| {
            let sql = "SELECT muted_at FROM notifying";
            let muted_at: Option<i64> = transaction.query_row(sql, [], |row| row.get(0))?;
            Ok::<_, storage::Error>(muted_at.map(|at| timestamp(0, at)).transpose()?)
        };
        let since = self.storage.read(read).await?;
        self.muted.send_replace(since);
        Ok(())
    }

    /// Gathers what was added to the history. Returns whether there may be more.
    async fn gather(&self) -> Result<bool, storage::Error> {
        let (now, is_muted) = (self.clock.now(), self.muted_since().is_some());
        let gather = move |transaction: &Transaction<'_>| {
            Ok::<_, storage::Error>(gathering::gather(transaction, now, is_muted)?)
        };
        self.storage.write(gather).await
    }

    /// The first Notification of each Channel that is not in `busy`, if it is due, each with its Channel, and when the
    /// next of the others is due.
    async fn due(
        &self,
        busy: HashSet<i64>,
    ) -> Result<(Vec<(i64, i64)>, Option<Timestamp>), storage::Error> {
        let now = self.clock.now();
        let find = move |transaction: &Transaction<'_>| {
            // SQLite gives the other columns of the row with the least `due_at`.
            let mut query = transaction.prepare_cached(
                "SELECT id, channel_id, min(due_at) FROM notifications GROUP BY channel_id",
            )?;
            let first = query.query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, timestamp(2, row.get(2)?)?))
            })?;
            let (mut due, mut next) = (Vec::new(), None::<Timestamp>);
            for first in first {
                let (notification, channel, at) = first?;
                if busy.contains(&channel) {
                    continue;
                }
                if at <= now {
                    due.push((notification, channel));
                } else {
                    next = Some(next.map_or(at, |next| next.min(at)));
                }
            }
            Ok::<_, storage::Error>((due, next))
        };
        self.storage.read(find).await
    }

    /// Sends the Notification with the id `notification`, once there is a place for it.
    async fn send(self, notification: i64) -> Result<(), storage::Error> {
        let Ok(_place) = self.places.clone().acquire_owned().await else {
            return Ok(());
        };
        if self.muted_since().is_some() {
            return Ok(());
        }
        let links = self.links.clone();
        let start = move |transaction: &Transaction<'_>| start(transaction, notification, &links);
        let Some((connection, message)) = self.storage.write(start).await? else {
            return Ok(());
        };
        // The Operator may have muted them meanwhile.
        if self.muted_since().is_some() {
            return Ok(());
        }
        let now = self.clock.now();
        let outcome = connection.send(&self.connector, &message, now).await;
        let id = &message.id;
        tracing::info!(notification, id, ?outcome, "tried to send a Notification");
        let now = self.clock.now();
        let settle = move |transaction: &Transaction<'_>| {
            Ok::<_, storage::Error>(settle(transaction, notification, outcome, now)?)
        };
        self.storage.write(settle).await
    }
}

/// Starts an attempt to send the Notification with the id `notification`: if it is the first, the Notification gets its
/// id and its body now. Returns `None` if there is nothing to send, and then it is deleted: if its Channel is off, or if
/// all of its Issues are muted by now.
fn start(
    main: &Transaction<'_>,
    notification: i64,
    links: &Links,
) -> Result<Option<(Connection, Notification)>, storage::Error> {
    let found = main
        .query_row(
            "SELECT message_id, body, channels.is_on, channels.connection
            FROM notifications JOIN channels ON channels.id = channel_id
            WHERE notifications.id = ?1",
            [notification],
            |row| {
                let message = match (row.get(0)?, row.get(1)?) {
                    (Some(id), Some(body)) => Some(Notification { id, body }),
                    _ => None,
                };
                Ok((message, row.get::<_, bool>(2)?, from_json(row, 3)?))
            },
        )
        .optional()?;
    let Some((message, is_on, connection)) = found else {
        return Ok(None);
    };
    let message = match (is_on, message) {
        (false, _) => None,
        (true, Some(message)) => Some(message),
        (true, None) => compose(main, notification, links)?,
    };
    let (Some(message), Some(connection)) = (message, connection) else {
        main.execute("DELETE FROM notifications WHERE id = ?1", [notification])?;
        return Ok(None);
    };
    let sql = "UPDATE notifications SET tries = tries + 1 WHERE id = ?1";
    main.execute(sql, [notification])?;
    Ok(Some((connection, message)))
}

/// Gives the Notification with the id `notification` its id and its body, which never change after this. `None` if all
/// of its Issues are muted by now.
fn compose(
    main: &Transaction<'_>,
    notification: i64,
    links: &Links,
) -> Result<Option<Notification>, storage::Error> {
    let (is_digest, project, project_name, organisation) = main.query_row(
        "SELECT is_digest, projects.id, projects.name, organisations.id, organisations.name,
            organisations.requires_2fa
        FROM notifications
        JOIN projects ON projects.id = notifications.project_id
        JOIN organisations ON organisations.id = notifications.organisation_id
        WHERE notifications.id = ?1",
        [notification],
        |row| {
            let organisation = Organisation {
                id: row.get(3)?,
                name: row.get(4)?,
                requires_2fa: row.get(5)?,
            };
            Ok((
                row.get::<_, bool>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                organisation,
            ))
        },
    )?;
    let mut query = main.prepare_cached(
        "SELECT issues.id, issues.title, happening FROM notified_issues
        JOIN issues ON issues.id = notified_issues.issue_id
        WHERE notification_id = ?1 AND issues.state <> ?2 ORDER BY history_id",
    )?;
    let issues = query.query_map((notification, State::Muted.name()), |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    let issues: Vec<_> = issues.collect::<Result<_, _>>()?;
    if issues.is_empty() {
        return Ok(None);
    }
    let link = |address: &str| {
        let link = links.in_organisation(&organisation, &format!("/projects/{project}/{address}"));
        links.with_origin(&link)
    };
    let named = issues
        .iter()
        .take(MOST_NAMED)
        .map(|(id, title, happening)| {
            json!({
                "id": id,
                "title": title,
                "happening": happening,
                "url": link(&format!("issues/{id}")),
            })
        });
    let message = Notification::new(&json!({
        "version": 1,
        "kind": if is_digest { "digest" } else { "issues" },
        "project": { "id": project, "name": project_name, "url": link("issues") },
        "count": issues.len(),
        "issues": named.collect::<Vec<_>>(),
    }));
    main.execute(
        "UPDATE notifications SET message_id = ?2, body = ?3 WHERE id = ?1",
        (notification, &message.id, &message.body),
    )?;
    Ok(Some(message))
}

/// Deletes the Notification with the id `notification` if the receiver took it. If not, it waits a little longer after each
/// attempt, up to an hour.
fn settle(
    main: &Transaction<'_>,
    notification: i64,
    outcome: Outcome,
    now: Timestamp,
) -> rusqlite::Result<()> {
    if outcome.is_delivered() {
        main.execute("DELETE FROM notifications WHERE id = ?1", [notification])?;
        return Ok(());
    }
    let tries: Option<i64> = main
        .query_row(
            "SELECT tries FROM notifications WHERE id = ?1",
            [notification],
            |row| row.get(0),
        )
        .optional()?;
    let Some(tries) = tries else {
        return Ok(());
    };
    let doublings = u32::try_from(tries.clamp(1, 32) - 1).unwrap_or(0);
    let pause = FIRST_PAUSE
        .checked_mul(2_i32.saturating_pow(doublings))
        .map_or(LONGEST_PAUSE, |pause| pause.min(LONGEST_PAUSE));
    let due = (now + pause).as_millisecond();
    main.execute(
        "UPDATE notifications SET due_at = ?2 WHERE id = ?1",
        (notification, due),
    )?;
    Ok(())
}

/// The one task that gathers and sends Notifications. It sleeps until the first is due, and has no timer if there is none.
pub struct Notifying {
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Notifying {
    /// Starts with what was due while Warder did not run. What was added to the history before is gathered first, as it
    /// would have been then.
    pub async fn start(channels: Channels) -> Result<Self, storage::Error> {
        channels.load_mute().await?;
        while channels.gather().await? {}
        let (stop, stopping) = oneshot::channel();
        let task = tokio::spawn(run(channels, stopping));
        Ok(Self { stop, task })
    }

    /// Ends the sends under way. Those Notifications are sent again after the next start.
    pub async fn stop(self) {
        let _ = self.stop.send(());
        let _ = self.task.await;
    }
}

async fn run(channels: Channels, mut stopping: oneshot::Receiver<()>) {
    let mut muted = channels.muted.subscribe();
    let mut sending = JoinSet::new();
    // The Channel of each send under way.
    let mut busy: HashMap<Id, i64> = HashMap::new();
    let mut to_gather = true;
    loop {
        let mut wake_at = None;
        let now = channels.clock.now();
        if to_gather {
            match channels.gather().await {
                Ok(more) => to_gather = more,
                Err(error) => {
                    tracing::error!(%error, "Notifications could not be gathered, and will be tried again");
                    wake_at = Some(now + RETRY);
                }
            }
            if to_gather {
                wake_at = Some(now);
            }
        }
        let is_muted = muted.borrow_and_update().is_some();
        if !is_muted {
            match channels.due(busy.values().copied().collect()).await {
                Ok((due, next)) => {
                    for (notification, channel) in due {
                        let clock = channels.clock.clone();
                        let send = channels.clone().send(notification);
                        let task = sending.spawn(async move {
                            if let Err(error) = send.await {
                                tracing::error!(notification, %error, "a Notification could not be sent, and will be again");
                                // Its Channel waits meanwhile.
                                clock.sleep_until(clock.now() + RETRY).await;
                            }
                        });
                        busy.insert(task.id(), channel);
                    }
                    wake_at = [wake_at, next].into_iter().flatten().min();
                }
                Err(error) => {
                    tracing::error!(%error, "Notifications could not be read, and will be tried again");
                    wake_at = Some(now + RETRY);
                }
            }
        }
        let is_due = async {
            match wake_at {
                Some(at) => channels.clock.sleep_until(at).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            _ = &mut stopping => break,
            () = channels.storage.history_written() => to_gather = true,
            // Cannot fail: `channels` holds the sender.
            _ = muted.changed() => {}
            Some(sent) = sending.join_next_with_id() => {
                let task = match sent {
                    Ok((task, ())) => task,
                    Err(error) => error.id(),
                };
                busy.remove(&task);
            }
            () = is_due => {}
        }
    }
    sending.shutdown().await;
}
