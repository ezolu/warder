use std::{
    collections::VecDeque,
    fs::File,
    io,
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    sync::Arc,
    thread,
};

use rusqlite::Connection;
use tokio::sync::{Notify, mpsc, oneshot};

use super::{
    Error,
    backlog::{self, Envelope},
};

/// How much work may wait for the writer before those who ask for more wait to be queued.
const QUEUE: usize = 64;

/// How many bytes of envelopes are saved together, before other work gets its turn.
const SAVED_TOGETHER: usize = 4 * 1024 * 1024;

/// The only writable connection to each database. The writer's thread owns it.
pub(super) struct Writable {
    pub main: Connection,
    pub backlog: Connection,
    /// Let go of last, once the databases are closed.
    pub _lock: File,
}

type Work = Box<dyn FnOnce(&mut Writable) + Send>;

/// An envelope to save in the Backlog, and whom to tell once it is safe.
type Accepted = (Envelope, oneshot::Sender<Result<(), Error>>);

enum Message {
    Work(Work),
    Accepted(Accepted),
    Close(oneshot::Sender<()>),
}

/// The one thread that writes. It sleeps until there is work, and ends when this is dropped.
pub(super) struct Writer(mpsc::Sender<Message>);

impl Writer {
    /// `arrived` is notified whenever something was saved in the Backlog.
    pub fn start(mut writable: Writable, arrived: Arc<Notify>) -> io::Result<Self> {
        let (sender, messages) = mpsc::channel(QUEUE);
        thread::Builder::new()
            .name("writer".to_owned())
            .spawn(move || {
                let closing = write_until_closed(&mut writable, messages, &arrived);
                drop(writable);
                for closed in closing {
                    let _ = closed.send(());
                }
            })?;
        Ok(Self(sender))
    }

    /// Saves `envelope` in the Backlog, together with all others that wait for the writer then.
    /// Once this returns `Ok`, it is on disk.
    pub async fn accept(&self, envelope: Envelope) -> Result<(), Error> {
        let (sender, saved) = oneshot::channel();
        self.0
            .send(Message::Accepted((envelope, sender)))
            .await
            .map_err(|_| Error::Closed)?;
        saved.await.map_err(|_| Error::Closed)?
    }

    /// Runs `work` after all other work queued before it. A panic in it goes to the caller, and the
    /// writer carries on.
    pub async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Writable) -> T + Send + 'static,
    ) -> Result<T, Error> {
        let (sender, result) = oneshot::channel();
        let work = Box::new(move |writable: &mut Writable| {
            // Unwinding drops the transaction, which rolls it back.
            let _ = sender.send(catch_unwind(AssertUnwindSafe(|| work(writable))));
        });
        self.0
            .send(Message::Work(work))
            .await
            .map_err(|_| Error::Closed)?;
        match result.await.map_err(|_| Error::Closed)? {
            Ok(value) => Ok(value),
            Err(panic) => resume_unwind(panic),
        }
    }

    /// Returns once everything queued is done and the databases are closed.
    pub async fn close(&self) {
        let (sender, closed) = oneshot::channel();
        if self.0.send(Message::Close(sender)).await.is_ok() {
            let _ = closed.await;
        }
    }
}

/// Alternates between saving every envelope that waits and one piece of other work, so that neither
/// holds up the other for long. Returns whom to tell that it has ended.
fn write_until_closed(
    writable: &mut Writable,
    mut messages: mpsc::Receiver<Message>,
    arrived: &Notify,
) -> Vec<oneshot::Sender<()>> {
    let mut work = VecDeque::new();
    let mut closing = Vec::new();
    loop {
        // Sleeps only if there is nothing to do, and never for more to come.
        let mut next = if work.is_empty() {
            match messages.blocking_recv() {
                None => return closing,
                message => message,
            }
        } else {
            messages.try_recv().ok()
        };
        let mut accepted = Vec::new();
        let mut bytes = 0;
        while let Some(message) = next {
            match message {
                Message::Work(one) => work.push_back(one),
                Message::Accepted(one) => {
                    bytes += one.0.items.len();
                    accepted.push(one);
                }
                Message::Close(closed) => {
                    // What is already queued still comes.
                    messages.close();
                    closing.push(closed);
                }
            }
            let is_enough = bytes >= SAVED_TOGETHER || work.len() >= QUEUE;
            next = if is_enough {
                None
            } else {
                messages.try_recv().ok()
            };
        }
        if !accepted.is_empty() {
            save(writable, accepted, arrived);
        }
        if let Some(work) = work.pop_front() {
            work(writable);
        }
    }
}

fn save(writable: &mut Writable, accepted: Vec<Accepted>, arrived: &Notify) {
    let envelopes = accepted.iter().map(|(envelope, _)| envelope);
    let saved = backlog::save(&mut writable.backlog, envelopes);
    match &saved {
        Ok(()) => arrived.notify_one(),
        Err(error) => tracing::error!(%error, "the Backlog could not be written"),
    }
    for (_, sender) in accepted {
        let answer = if saved.is_ok() {
            Ok(())
        } else {
            Err(Error::NotSaved)
        };
        // Whoever sent it may have gone.
        let _ = sender.send(answer);
    }
}
