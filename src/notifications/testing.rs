//! Tests, which people send to see whether a Channel works. They go out at once, and nothing sends one again.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, PoisonError},
};

use rusqlite::{OptionalExtension, Transaction};
use serde_json::json;
use tokio::{sync::watch, task::AbortHandle};

use super::{Channels, Connection, Notification, email, from_json, pausing, to_json};
use crate::{people::Member, projects::Project, room::Sender, storage};

/// The tests under way, at most one for each Channel. A clone has the same.
#[derive(Clone, Default)]
pub struct Tests {
    under_way: Arc<Mutex<HashMap<i64, UnderWay>>>,
}

struct UnderWay {
    /// The test's own id.
    id: String,
    task: AbortHandle,
    /// Closed once it is settled.
    settled: watch::Receiver<()>,
}

/// Dropped when a test is settled, in whatever way.
struct Settling {
    tests: Tests,
    channel: i64,
    id: String,
    _settled: watch::Sender<()>,
}

impl Drop for Settling {
    fn drop(&mut self) {
        self.tests.change(|all| {
            // Another may have taken its place.
            if all.get(&self.channel).is_some_and(|it| it.id == self.id) {
                all.remove(&self.channel);
            }
        });
    }
}

impl Tests {
    /// The ids of the Channels that are being tested.
    pub fn under_way(&self) -> HashSet<i64> {
        self.change(|all| all.keys().copied().collect())
    }

    /// Ends the test of a Channel, because it is not about what the Channel is now.
    pub fn interrupt(&self, channel: i64) {
        if let Some(test) = self.change(|all| all.remove(&channel)) {
            test.task.abort();
        }
    }

    fn change<T>(&self, change: impl FnOnce(&mut HashMap<i64, UnderWay>) -> T) -> T {
        change(
            &mut self
                .under_way
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }
}

impl Channels {
    /// Sends a test to the Channel with the id `channel`, unless one is under way. Returns at once, with what returns when
    /// the test is settled. `None` if there is no such Channel, or if it is off.
    ///
    /// The test goes on if the caller leaves.
    pub async fn test(
        &self,
        by: &Member,
        project: &Project,
        channel: i64,
    ) -> Result<Option<impl Future<Output = ()> + use<>>, storage::Error> {
        let id = project.id;
        let find = move |transaction: &Transaction<'_>| {
            let sql = "SELECT 1 FROM channels WHERE id = ?1 AND project_id = ?2 AND is_on";
            Ok::<_, storage::Error>(transaction.prepare_cached(sql)?.exists((channel, id))?)
        };
        if !self.storage.read(find).await? {
            return Ok(None);
        }

        let issues = project.address("issues");
        let issues = self.links.in_organisation(&by.organisation, &issues);
        let notification = Notification::new(&json!({
            "version": 1,
            "kind": "test",
            "project": {
                "id": project.id,
                "name": project.name,
                "url": self.links.with_origin(&issues),
            },
        }));
        let mut settled = self.tests.change(|all| {
            let test = all.entry(channel).or_insert_with(|| {
                let (sender, settled) = watch::channel(());
                let id = notification.id.clone();
                let settling = Settling {
                    tests: self.tests.clone(),
                    channel,
                    id: id.clone(),
                    _settled: sender,
                };
                let channels = self.clone();
                let task = tokio::spawn(async move {
                    if let Err(error) = channels.send_test(channel, &notification).await {
                        tracing::error!(channel, %error, "a test of a Channel failed");
                    }
                    drop(settling);
                });
                let task = task.abort_handle();
                UnderWay { id, task, settled }
            });
            test.settled.clone()
        });
        Ok(Some(async move {
            // Nothing is ever sent, so this is when the sender is dropped.
            let _ = settled.changed().await;
        }))
    }

    async fn send_test(
        &self,
        channel: i64,
        notification: &Notification,
    ) -> Result<(), storage::Error> {
        let (id, now) = (notification.id.clone(), self.clock.now());
        let start = move |transaction: &Transaction<'_>| {
            let started = transaction.query_row(
                "UPDATE channels SET test_id = ?2, tested_at = ?3, test_outcome = NULL
                WHERE id = ?1 AND is_on
                    AND (SELECT archived_at IS NULL AND deleted_at IS NULL FROM projects
                        WHERE projects.id = project_id)
                    AND (SELECT closed_at IS NULL FROM organisations
                        WHERE organisations.id = organisation_id)
                RETURNING connection, organisation_id, project_id",
                (channel, id, now.as_millisecond()),
                |row| {
                    let sender = Sender {
                        organisation_id: row.get(1)?,
                        project_id: row.get(2)?,
                    };
                    Ok(from_json::<Connection>(row, 0)?.map(|it| (it, sender)))
                },
            );
            let Some((mut connection, sender)) = started.optional()?.flatten() else {
                return Ok(None);
            };
            // An email Channel without a recipient sends nothing, tests neither.
            if !email::address(transaction, channel, &mut connection)? {
                let sql = "UPDATE channels SET test_id = NULL, tested_at = NULL WHERE id = ?1";
                transaction.execute(sql, [channel])?;
                return Ok(None);
            }
            Ok::<_, storage::Error>(Some((connection, sender)))
        };
        // It may just have been turned off or deleted, or its Project archived or deleted, or its Organisation closed.
        let Some((connection, sender)) = self.storage.write(start).await? else {
            return Ok(());
        };
        // It does not wait for the Channel's own pause or its spacing, but for what the receiver asked, the time between
        // two messages to its destination, and a provider that limits this server. It counts for the spacing of what
        // follows.
        let _waits = self.places.test_waits(channel);
        let kind = connection.kind();
        let is_email = email::is_through_installation(&connection.destination());
        let place = loop {
            let place = self.places.for_test(sender, channel, is_email).await;
            let now = self.clock.now();
            let take_turn = move |transaction: &Transaction<'_>| {
                if let Some(until) = pausing::destination_waits(transaction, channel, now)? {
                    return Ok(Some(until));
                }
                pausing::take_turn(transaction, channel, true, now)?;
                pausing::take_destination(transaction, channel, kind, now)?;
                Ok::<_, storage::Error>(None)
            };
            match self.storage.write(take_turn).await? {
                None => break place,
                Some(until) => {
                    drop(place);
                    self.clock.sleep_until(until).await;
                }
            }
        };
        let now = self.clock.now();
        let through = pausing::ThroughInstallation::begin(&self.mailer, &connection.destination());
        let attempt = connection.send(self, notification, now).await;
        let outcome = attempt.outcome;
        tracing::info!(channel, ?outcome, "tested a Channel");
        let (id, now) = (notification.id.clone(), self.clock.now());
        let settle = move |transaction: &Transaction<'_>| {
            // Not if the Channel connects to something else by now.
            let sql = "UPDATE channels SET test_outcome = ?3 WHERE id = ?1 AND test_id = ?2";
            let is_outdated = !outcome.is_delivered() && through.is_some_and(|it| it.is_outdated());
            if transaction.execute(sql, (channel, id, to_json(&outcome)))? == 1 && !is_outdated {
                pausing::settle(transaction, channel, attempt, true, now)?;
            }
            Ok::<_, storage::Error>(())
        };
        self.storage.write(settle).await?;
        drop(place);
        Ok(())
    }

    /// Ends the tests that are under way, because the server is stopping.
    pub fn stop(&self) {
        for (_, test) in self.tests.change(std::mem::take) {
            test.task.abort();
        }
    }
}
