//! Tests, which people send to see whether a Channel works. They go out at once, and nothing sends one again.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, PoisonError},
};

use rusqlite::{OptionalExtension, Transaction};
use serde_json::json;
use tokio::{
    sync::{Semaphore, watch},
    task::AbortHandle,
};

use super::{Channels, Connection, Notification, Outcome, from_json, to_json};
use crate::{people::Member, projects::Project, storage};

/// How many are sent at the same time. More wait for their turn.
const MOST_AT_ONCE: usize = 16;

/// The tests under way, at most one for each Channel. A clone has the same.
#[derive(Clone)]
pub struct Tests {
    under_way: Arc<Mutex<HashMap<i64, UnderWay>>>,
    places: Arc<Semaphore>,
}

struct UnderWay {
    /// The test's own id.
    id: String,
    task: AbortHandle,
    /// Closed once it is settled.
    settled: watch::Receiver<()>,
}

impl Default for Tests {
    fn default() -> Self {
        Self {
            under_way: Arc::default(),
            places: Arc::new(Semaphore::new(MOST_AT_ONCE)),
        }
    }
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
                WHERE id = ?1 AND is_on RETURNING connection",
                (channel, id, now.as_millisecond()),
                |row| from_json(row, 0),
            );
            Ok::<_, storage::Error>(started.optional()?.flatten())
        };
        // It may just have been turned off or deleted.
        let Some(connection) = self.storage.write(start).await? else {
            return Ok(());
        };
        let place = self.tests.places.acquire().await;
        let now = self.clock.now();
        let outcome = match connection {
            Connection::Webhook(webhook) => webhook.send(&self.connector, notification, now).await,
        };
        drop(place);
        tracing::info!(channel, ?outcome, "tested a Channel");
        self.settle(channel, notification.id.clone(), outcome).await
    }

    async fn settle(
        &self,
        channel: i64,
        id: String,
        outcome: Outcome,
    ) -> Result<(), storage::Error> {
        let settle = move |transaction: &Transaction<'_>| {
            // Not if the Channel connects to something else by now.
            let sql = "UPDATE channels SET test_outcome = ?3 WHERE id = ?1 AND test_id = ?2";
            transaction.execute(sql, (channel, id, to_json(&outcome)))?;
            Ok(())
        };
        self.storage.write(settle).await
    }

    /// Ends the tests that are under way, because the server is stopping.
    pub fn stop(&self) {
        for (_, test) in self.tests.change(std::mem::take) {
            test.task.abort();
        }
    }
}
