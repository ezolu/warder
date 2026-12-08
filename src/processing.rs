//! Takes what was accepted out of the Backlog, and stores the Events and Logs in it.

use std::{
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use rusqlite::Transaction;
use tokio::{
    sync::oneshot,
    task::{JoinHandle, spawn_blocking},
};

use crate::{
    Clock,
    events::{self, NewEvent, parse_payload},
    ingest::envelope::{self, Items},
    logs::{Dictionaries, NewLogs},
    storage::{self, Payloads, Storage, Waiting},
};

/// How long to wait after a failure before trying again.
const RETRY: Duration = Duration::from_secs(10);

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error(transparent)]
    Storage(#[from] storage::Error),
    #[error("the envelope {0} in the Backlog is damaged")]
    Damaged(i64),
}

/// The one task that processes. It sleeps until something arrives.
pub struct Processing {
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Processing {
    /// Starts with what is in the Backlog already.
    pub fn start(storage: Storage, clock: Clock) -> Self {
        let (stop, stopping) = oneshot::channel();
        let task = tokio::spawn(run(storage, clock, stopping));
        Self { stop, task }
    }

    /// Finishes what is being processed now. The rest stays in the Backlog for the next start.
    pub async fn stop(self) {
        let _ = self.stop.send(());
        let _ = self.task.await;
    }
}

async fn run(storage: Storage, clock: Clock, mut stopping: oneshot::Receiver<()>) {
    let dictionaries = Arc::new(Mutex::new(Dictionaries::new(&storage)));
    loop {
        // In a task of its own, so that a panic ends only that.
        let processed =
            match tokio::spawn(process_next(storage.clone(), dictionaries.clone())).await {
                Ok(result) => result.map_err(|error| error.to_string()),
                Err(panic) => Err(panic.to_string()),
            };
        let wait = async {
            match processed {
                Ok(0) => storage.arrived().await,
                Ok(_) => {}
                Err(error) => {
                    tracing::error!(error, "processing failed, and will be tried again");
                    clock.sleep_until(clock.now() + RETRY).await;
                }
            }
        };
        tokio::select! {
            biased;
            _ = &mut stopping => return,
            () = wait => {}
        }
    }
}

/// Processes the next envelopes together, and returns how many there were.
///
/// Warder can stop at any point in here, and then starts again with the same envelopes. Logs are stored
/// first, and those that are there already are left out. So is an Event whose row is there already, or
/// that an SDK sent twice. A file without a row is written again.
async fn process_next(
    storage: Storage,
    dictionaries: Arc<Mutex<Dictionaries>>,
) -> Result<usize, Error> {
    let waiting = storage.waiting().await?;
    if waiting.is_empty() {
        return Ok(0);
    }
    let ids: Vec<_> = waiting.iter().map(|one| one.id).collect();
    let count = ids.len();
    let waiting = storage
        .read(|main| events::forget_known(main, waiting))
        .await?;
    let payloads = storage.payloads().clone();
    // Slow work, which would hold up the writer.
    let preparing = spawn_blocking(move || {
        let mut dictionaries = dictionaries.lock().unwrap_or_else(PoisonError::into_inner);
        prepare(&payloads, &mut dictionaries, waiting)
    });
    let (events, logs) = preparing.await.expect("preparing panicked")?;
    logs.store(&storage).await?;
    let store = move |main: &Transaction<'_>| {
        for event in &events {
            events::store(main, event)?;
        }
        Ok(())
    };
    storage
        .write_processed::<storage::Error>(ids, store)
        .await?;
    Ok(count)
}

/// Reads what is in the envelopes, and saves the payloads of the Events.
fn prepare(
    payloads: &Payloads,
    dictionaries: &mut Dictionaries,
    waiting: Vec<Waiting>,
) -> Result<(Vec<NewEvent>, NewLogs), Error> {
    let mut saving = payloads.save();
    let mut events = Vec::new();
    let mut logs = NewLogs::default();
    for Waiting { id, envelope } in waiting {
        for item in Items::new(&envelope.items) {
            let item = item.map_err(|_| Error::Damaged(id))?;
            match (item.kind.as_str(), envelope.event_id) {
                (envelope::EVENT, Some(event_id)) => {
                    let event = parse_payload(item.payload).ok_or(Error::Damaged(id))?;
                    let event = NewEvent::new(&envelope, event_id, &event);
                    saving.add(&event.payload, item.payload)?;
                    events.push(event);
                }
                (envelope::LOGS, _) => {
                    let (project, received_at) = (envelope.project_id, envelope.received_at);
                    let added = logs.add(dictionaries, project, received_at, item.payload)?;
                    added.map_err(|_| Error::Damaged(id))?;
                }
                _ => {}
            }
        }
    }
    saving.finish()?;
    Ok((events, logs))
}
