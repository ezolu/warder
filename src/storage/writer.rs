use std::{
    fs::File,
    io,
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    thread,
};

use rusqlite::Connection;
use tokio::sync::{mpsc, oneshot};

use super::Error;

/// How much work may wait for the writer before those who ask for more wait to be queued.
const QUEUE: usize = 64;

/// The only writable connection to each database. The writer's thread owns it.
pub(super) struct Writable {
    pub main: Connection,
    /// Let go of last, once the databases are closed.
    pub _lock: File,
}

enum Message {
    Work(Box<dyn FnOnce(&mut Writable) + Send>),
    Close(oneshot::Sender<()>),
}

/// The one thread that writes. It sleeps until there is work, and ends when this is dropped.
pub(super) struct Writer(mpsc::Sender<Message>);

impl Writer {
    pub fn start(mut writable: Writable) -> io::Result<Self> {
        let (sender, mut messages) = mpsc::channel(QUEUE);
        thread::Builder::new()
            .name("writer".to_owned())
            .spawn(move || {
                let mut closing = Vec::new();
                while let Some(message) = messages.blocking_recv() {
                    match message {
                        Message::Work(work) => work(&mut writable),
                        Message::Close(closed) => {
                            // What is already queued still comes.
                            messages.close();
                            closing.push(closed);
                        }
                    }
                }
                drop(writable);
                for closed in closing {
                    let _ = closed.send(());
                }
            })?;
        Ok(Self(sender))
    }

    /// Runs `work` after everything queued before it. A panic in it goes to the caller, and the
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
