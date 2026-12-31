//! Sends the Notifications that Alert rules gathered, once they are due, and lets the Operator mute them all.
//!
//! One task, [`Notifying`], does it. It wakes when an entry is added to the history of an Issue, when a send ends, when
//! the mute changes, when a place is given back or a Channel resumes, and when the next thing is due; otherwise it sleeps.
//! A Notification is deleted once a receiver took it, so one that was under way when Warder stopped is sent again, with the
//! same id and body. What fails pauses its whole Channel, as `pausing` says, and the others go on.

use std::collections::HashSet;

use jiff::{SignedDuration, Timestamp};
use rusqlite::{OptionalExtension, Transaction};
use serde_json::json;
use tokio::{
    sync::oneshot,
    task::{JoinHandle, JoinSet},
};

use super::{
    Channels, Connection, Kind, LIMITED, Notification, Outcome, email, from_json, gathering,
    pausing::{self, Stopped},
    places::{Ready, Turns},
};
use crate::{
    events::State,
    links::Links,
    mailer::Of,
    people::{Member, Organisation},
    room::Sender,
    storage::{self, timestamp},
};

/// What holds back Notifications for the whole server.
#[derive(Default)]
pub struct ServerHeldBack {
    pub mail_server: Option<MailServerFails>,
    /// The providers that limit this server's own address, each with until when they asked, if they said. Then one
    /// Notification tests whether they still do.
    pub providers: Vec<(Kind, Option<Timestamp>)>,
}

/// The installation's mail server failed, and every Notification email through it waits.
pub struct MailServerFails {
    /// How often in a row.
    pub failures: i64,
    /// What came of the last attempt.
    pub after: Outcome,
    /// Until when they wait, before one email tests it.
    pub until: Option<Timestamp>,
}

/// How many Issues a Notification names. It says how many there were in all.
const MOST_NAMED: usize = 20;

/// When the database cannot be used, how long until it is tried again.
const RETRY: SignedDuration = SignedDuration::from_secs(10);

impl Channels {
    /// Since when the Operator has muted all Notifications, if they have. Nothing leaves the server then, tests neither.
    pub fn muted_since(&self) -> Option<Timestamp> {
        *self.muted.borrow()
    }

    /// What holds back Notifications for the whole server, for the Operator: the installation's mail server that fails,
    /// and providers that limit this server's own address.
    pub async fn held_back_everywhere(&self) -> Result<ServerHeldBack, storage::Error> {
        let find = |transaction: &Transaction<'_>| {
            let mut query = transaction.prepare_cached(
                "SELECT key, asked_until, next_at, failures, failed_with FROM destinations
                WHERE key >= 'limited:' AND key < 'limited;' ORDER BY key",
            )?;
            let mut rows = query.query([])?;
            let mut held = ServerHeldBack::default();
            while let Some(row) = rows.next()? {
                let key: String = row.get(0)?;
                let at = |column: usize| -> rusqlite::Result<Option<Timestamp>> {
                    let value: Option<i64> = row.get(column)?;
                    value.map(|value| timestamp(column, value)).transpose()
                };
                let until = at(1)?.into_iter().chain(at(2)?).max();
                let failures: Option<i64> = row.get(3)?;
                let kind = key.strip_prefix("limited:").and_then(Kind::from_key);
                match (kind, failures, from_json::<Outcome>(row, 4)?) {
                    (Some(Kind::Email), Some(failures), Some(after)) if failures > 0 => {
                        held.mail_server = Some(MailServerFails {
                            failures,
                            after,
                            until,
                        });
                    }
                    (Some(Kind::Email), ..) | (None, ..) => {}
                    (Some(kind), ..) => held.providers.push((kind, until)),
                }
            }
            Ok::<_, storage::Error>(held)
        };
        self.storage.read(find).await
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

    /// What may be sent now, and when the next of the rest is due. Drops what waited for a day first.
    async fn plan(&self) -> Result<(Vec<Ready>, Option<Timestamp>), storage::Error> {
        loop {
            let now = self.clock.now();
            // Before the read: a place given back during it wakes the task, which plans again.
            let taken = self.places.taken();
            let find = move |transaction: &Transaction<'_>| plan(transaction, &taken, now);
            let (ready, next, is_old) = self.storage.read(find).await?;
            if !is_old {
                return Ok((ready, next));
            }
            let drop_old = move |transaction: &Transaction<'_>| {
                Ok::<_, storage::Error>(drop_old(transaction, now)?)
            };
            self.storage.write(drop_old).await?;
        }
    }

    /// Sends the first Notification that is due for `channel`. The caller holds its place.
    async fn send(&self, channel: i64) -> Result<(), storage::Error> {
        let links = self.links.clone();
        let now = self.clock.now();
        let start = move |transaction: &Transaction<'_>| start(transaction, channel, now, &links);
        let Some((notification, connection, message)) = self.storage.write(start).await? else {
            return Ok(());
        };
        // The Operator may have muted them meanwhile.
        if self.muted_since().is_some() {
            return Ok(());
        }
        let through = pausing::ThroughInstallation::begin(&self.mailer, &connection.destination());
        let attempt = connection.send(self, &message, self.clock.now()).await;
        let (id, outcome) = (&message.id, attempt.outcome);
        tracing::info!(
            channel,
            notification,
            id,
            ?outcome,
            "tried to send a Notification"
        );
        let now = self.clock.now();
        let settle = move |transaction: &Transaction<'_>| {
            if attempt.outcome.is_delivered() {
                let sql = "DELETE FROM notifications WHERE id = ?1";
                transaction.execute(sql, [notification])?;
            } else if through.is_some_and(|it| it.is_outdated()) {
                // It is sent again at once, through the mail server there is now.
                return Ok(None);
            }
            Ok::<_, storage::Error>(pausing::settle(transaction, channel, attempt, false, now)?)
        };
        let stopped = self.storage.write(settle).await?;
        if let Some(stopped) = stopped {
            tracing::warn!(channel, "a Channel was stopped");
            self.tell(&stopped);
        }
        Ok(())
    }

    /// Emails the Owners and Admins that a Channel stopped, if there is a mail server.
    fn tell(&self, stopped: &Stopped) {
        let Some(mailer) = self.mailer.on() else {
            return;
        };
        let of = Of::Organisation(stopped.organisation_id());
        for email in stopped.emails(&self.links) {
            mailer.send(of, async { Some(email) });
        }
    }
}

/// What may be sent now: the Channels that are free, whose first Notification is due, and that nothing holds back. Also
/// when the next of the others is due, and whether anything waited for a day.
fn plan(
    main: &Transaction<'_>,
    taken: &HashSet<i64>,
    now: Timestamp,
) -> Result<(Vec<Ready>, Option<Timestamp>, bool), storage::Error> {
    let mut query = main.prepare_cached(&format!(
        "SELECT channels.id, channels.organisation_id, channels.project_id, min(notifications.due_at),
            channels.stopped_at IS NOT NULL, channels.paused_until, channels.spaced_until,
            destinations.asked_until, destinations.next_at, limited.asked_until, limited.next_at,
            channels.destination
        FROM notifications
        JOIN channels ON channels.id = notifications.channel_id
        LEFT JOIN destinations ON destinations.key = channels.destination
        LEFT JOIN destinations AS limited ON limited.key = {LIMITED}
        GROUP BY notifications.channel_id"
    ))?;
    let rows = query.query_map([], |row| {
        let channel: i64 = row.get(0)?;
        let sender = Sender {
            organisation_id: row.get(1)?,
            project_id: row.get(2)?,
        };
        let due: i64 = row.get(3)?;
        let is_stopped: bool = row.get(4)?;
        let spaced = pausing::next_in_turn(row.get(6)?);
        let waits = [
            row.get(5)?,
            spaced,
            row.get(7)?,
            row.get(8)?,
            row.get(9)?,
            row.get(10)?,
        ];
        let ready_at = waits.into_iter().flatten().fold(due, i64::max);
        let is_email = email::is_through_installation(&row.get::<_, String>(11)?);
        Ok((channel, sender, due, is_stopped, ready_at, is_email))
    })?;
    let (now_ms, day) = (now.as_millisecond(), pausing::DAY.as_millis() as i64);
    let (mut ready, mut next, mut is_old) = (Vec::new(), None::<i64>, false);
    for row in rows {
        let (channel, sender, due, is_stopped, ready_at, is_email) = row?;
        let dropped_at = due + day;
        if dropped_at <= now_ms {
            is_old = true;
            continue;
        }
        let at = match (is_stopped, !taken.contains(&channel)) {
            (true, _) => dropped_at,
            // Wakes the task when it ends.
            (false, false) => continue,
            (false, true) if ready_at <= now_ms => {
                let due_at = timestamp(3, due)?;
                ready.push(Ready {
                    channel,
                    sender,
                    due_at,
                    is_email,
                });
                continue;
            }
            (false, true) => ready_at.min(dropped_at),
        };
        next = Some(next.map_or(at, |next| next.min(at)));
    }
    let next = next.map(|at| timestamp(0, at)).transpose()?;
    Ok((ready, next, is_old))
}

/// Drops the Notifications that waited for a day, and counts them on their Channels.
fn drop_old(main: &Transaction<'_>, now: Timestamp) -> rusqlite::Result<()> {
    let before = (now - pausing::DAY).as_millisecond();
    main.execute(
        "UPDATE channels SET dropped = dropped + (
            SELECT count(*) FROM notifications WHERE channel_id = channels.id AND due_at <= ?1
        )
        WHERE id IN (SELECT channel_id FROM notifications WHERE due_at <= ?1)",
        [before],
    )?;
    let dropped = main.execute("DELETE FROM notifications WHERE due_at <= ?1", [before])?;
    tracing::warn!(dropped, "dropped Notifications that waited for a day");
    Ok(())
}

/// Starts an attempt to send the first Notification that is due for `channel`, with its id: if it is the first attempt,
/// the Notification gets its id and its body now. If the Channel sends again after a pause, what waited is put together
/// first. Returns `None` if there is nothing to send: if its Channel is off, stopped or waits for its turn, or if all of
/// the Issues are muted by now, and then the Notification is deleted.
fn start(
    main: &Transaction<'_>,
    channel: i64,
    now: Timestamp,
    links: &Links,
) -> Result<Option<(i64, Connection, Notification)>, storage::Error> {
    let found = main
        .query_row(
            "SELECT is_on AND stopped_at IS NULL, digest_next, connection FROM channels WHERE id = ?1",
            [channel],
            |row| Ok((row.get::<_, bool>(0)?, row.get::<_, bool>(1)?, from_json(row, 2)?)),
        )
        .optional()?;
    let Some((true, digest_next, Some(connection))) = found else {
        return Ok(None);
    };
    let mut connection: Connection = connection;
    // Its Member may have left, or turned the emails off.
    if !email::address(main, channel, &mut connection)? {
        return Ok(None);
    }
    if digest_next {
        put_together(main, channel, now)?;
        let sql = "UPDATE channels SET digest_next = 0 WHERE id = ?1";
        main.execute(sql, [channel])?;
    }
    let first = main
        .query_row(
            "SELECT id, message_id, body FROM notifications WHERE channel_id = ?1 AND due_at <= ?2
            ORDER BY due_at, id LIMIT 1",
            (channel, now.as_millisecond()),
            |row| {
                let message = match (row.get(1)?, row.get(2)?) {
                    (Some(id), Some(body)) => Some(Notification { id, body }),
                    _ => None,
                };
                Ok((row.get::<_, i64>(0)?, message))
            },
        )
        .optional()?;
    let Some((notification, message)) = first else {
        return Ok(None);
    };
    if pausing::destination_waits(main, channel, now)?.is_some()
        || pausing::take_turn(main, channel, false, now)?.is_some()
    {
        return Ok(None);
    }
    pausing::take_destination(main, channel, connection.kind(), now)?;
    let message = match message {
        Some(message) => Some(message),
        None => compose(main, notification, links)?,
    };
    let Some(message) = message else {
        main.execute("DELETE FROM notifications WHERE id = ?1", [notification])?;
        return Ok(None);
    };
    let sql = "UPDATE notifications SET tries = tries + 1 WHERE id = ?1";
    main.execute(sql, [notification])?;
    Ok(Some((notification, connection, message)))
}

/// Puts the Notifications of `channel` that are due and were never tried into one digest. Those that were tried are sent
/// again unchanged.
fn put_together(main: &Transaction<'_>, channel: i64, now: Timestamp) -> rusqlite::Result<()> {
    let mut query = main.prepare_cached(
        "SELECT id FROM notifications WHERE channel_id = ?1 AND due_at <= ?2 AND body IS NULL AND message IS NULL
        ORDER BY due_at, id",
    )?;
    let waited = query.query_map((channel, now.as_millisecond()), |row| row.get(0))?;
    let waited: Vec<i64> = waited.collect::<Result<_, _>>()?;
    if waited.len() < 2 {
        return Ok(());
    }
    let waited = serde_json::Value::from(waited).to_string();
    main.execute(
        "INSERT INTO notifications (organisation_id, project_id, channel_id, is_digest, due_at)
        SELECT organisation_id, project_id, channel_id, 1, min(due_at) FROM notifications
        WHERE id IN (SELECT value FROM json_each(?1))",
        [&waited],
    )?;
    let digest = main.last_insert_rowid();
    // An Issue that is in more than one keeps what first put it there.
    main.execute(
        "INSERT OR IGNORE INTO notified_issues (notification_id, issue_id, organisation_id, happening, history_id)
        SELECT ?2, issue_id, organisation_id, happening, history_id FROM notified_issues
        WHERE notification_id IN (SELECT value FROM json_each(?1)) ORDER BY history_id",
        (&waited, digest),
    )?;
    main.execute(
        "DELETE FROM notifications WHERE id IN (SELECT value FROM json_each(?1))",
        [&waited],
    )?;
    Ok(())
}

/// Gives the Notification with the id `notification` its id and its body, which never change after this. `None` if all
/// of its Issues are muted by now.
fn compose(
    main: &Transaction<'_>,
    notification: i64,
    links: &Links,
) -> Result<Option<Notification>, storage::Error> {
    let (is_digest, project, project_name, organisation, extensions) = main.query_row(
        "SELECT is_digest, projects.id, projects.name, organisations.id, organisations.name,
            organisations.requires_2fa, message, organisations.public_id
        FROM notifications
        JOIN projects ON projects.id = notifications.project_id
        JOIN organisations ON organisations.id = notifications.organisation_id
        WHERE notifications.id = ?1",
        [notification],
        |row| {
            let organisation = Organisation {
                id: row.get(3)?,
                public_id: row.get(7)?,
                name: row.get(4)?,
                requires_2fa: row.get(5)?,
            };
            Ok((
                row.get::<_, bool>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                organisation,
                row.get::<_, Option<String>>(6)?,
            ))
        },
    )?;
    let link = |address: &str| {
        let link = links.in_organisation(&organisation, &format!("/projects/{project}/{address}"));
        links.with_origin(&link)
    };
    let project = json!({ "id": project, "name": project_name, "url": link("issues") });
    if let Some(extensions) = extensions {
        let said: serde_json::Value = serde_json::from_str(&extensions).unwrap_or_default();
        let message = Notification::new(&json!({
            "version": 1,
            "kind": "message",
            "project": project,
            "title": said["title"],
            "text": said["text"],
        }));
        main.execute(
            "UPDATE notifications SET message_id = ?2, body = ?3 WHERE id = ?1",
            (notification, &message.id, &message.body),
        )?;
        return Ok(Some(message));
    }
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
        "project": project,
        "count": issues.len(),
        "issues": named.collect::<Vec<_>>(),
    }));
    main.execute(
        "UPDATE notifications SET message_id = ?2, body = ?3 WHERE id = ?1",
        (notification, &message.id, &message.body),
    )?;
    Ok(Some(message))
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
        if channels.mailer.is_on() {
            let found =
                |main: &Transaction<'_>| Ok::<_, storage::Error>(pausing::mail_server_found(main)?);
            channels.storage.write(found).await?;
        }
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
    let mut freed = channels.places.freed();
    let mut sending = JoinSet::new();
    let mut turns = Turns::default();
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
        freed.mark_unchanged();
        if !is_muted {
            match channels.plan().await {
                Ok((ready, next)) => {
                    for (ready, place) in channels.places.share(&mut turns, ready) {
                        let channel = ready.channel;
                        let channels = channels.clone();
                        sending.spawn(async move {
                            if let Err(error) = channels.send(channel).await {
                                tracing::error!(channel, %error, "a Notification could not be sent, and will be again");
                                // Its Channel waits meanwhile.
                                let clock = &channels.clock;
                                clock.sleep_until(clock.now() + RETRY).await;
                            }
                            drop(place);
                        });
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
            // Neither can fail: `channels` holds the senders.
            _ = muted.changed() => {}
            _ = freed.changed() => {}
            Some(_) = sending.join_next() => {}
            () = is_due => {}
        }
    }
    sending.shutdown().await;
}
