use std::{
    collections::VecDeque,
    io,
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    sync::Arc,
    thread,
};

use rusqlite::Connection;
use tokio::sync::{Notify, mpsc, oneshot};

use super::{
    Error, Lock,
    backlog::{self, Envelope, Updating},
    log_files::OpenLogFiles,
    progress::Progress,
};
use crate::{listening::Arrival, room::Held, usage::Counts};

/// How many bytes of envelopes are saved together, before other work gets its turn.
const SAVED_TOGETHER: usize = 4 * 1024 * 1024;

/// The only writable connection to each database. The writer's thread owns it.
pub(super) struct Writable {
    pub main: Connection,
    pub backlog: Connection,
    pub updating: Updating,
    pub logs: OpenLogFiles,
    /// Let go of last, once the databases are closed.
    pub _lock: Lock,
}

type Work = Box<dyn FnOnce(&mut Writable) + Send>;

/// The room that an envelope takes. It goes where the envelope goes, even if whoever sent it has gone.
pub(crate) struct EnvelopeRoom {
    /// Given back once the envelope is saved, or could not be.
    pub memory: Held,
    /// As much as [`Envelope::size`]. Once the envelope is saved, it stays taken until that leaves the
    /// Backlog.
    pub backlog: Held,
    /// The request, if the envelope has its Check-ins.
    pub arrival: Option<Arrival>,
}

/// An envelope to save in the Backlog, and whom to tell once it is safe.
struct Accepted {
    envelope: Envelope,
    room: EnvelopeRoom,
    saved: oneshot::Sender<Result<(), Error>>,
}

enum Message {
    Work(Work),
    /// Boxed, as it is much larger than the others.
    Accepted(Box<Accepted>),
    Close(oneshot::Sender<()>),
}

/// The one thread that writes. It sleeps until there is work, and ends when this is dropped.
pub(super) struct Writer(mpsc::UnboundedSender<Message>);

impl Writer {
    /// `arrived` is notified whenever something was saved in the Backlog.
    pub fn start(
        mut writable: Writable,
        arrived: Arc<Notify>,
        progress: Progress,
        counts: Counts,
    ) -> io::Result<Self> {
        let (sender, messages) = mpsc::unbounded_channel();
        thread::Builder::new()
            .name("writer".to_owned())
            .spawn(move || {
                let closing =
                    write_until_closed(&mut writable, messages, (&arrived, &progress, &counts));
                drop(writable);
                for closed in closing {
                    let _ = closed.send(());
                }
            })?;
        Ok(Self(sender))
    }

    /// Saves `envelope` in the Backlog, together with all others that wait for the writer then.
    /// Once this returns `Ok`, it is on disk.
    pub async fn accept(&self, envelope: Envelope, room: EnvelopeRoom) -> Result<(), Error> {
        let (sender, is_saved) = oneshot::channel();
        let accepted = Accepted {
            envelope,
            room,
            saved: sender,
        };
        self.0
            .send(Message::Accepted(Box::new(accepted)))
            .map_err(|_| Error::Closed)?;
        is_saved.await.map_err(|_| Error::Closed)?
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
            .map_err(|_| Error::Closed)?;
        match result.await.map_err(|_| Error::Closed)? {
            Ok(value) => Ok(value),
            Err(panic) => resume_unwind(panic),
        }
    }

    /// Returns once everything queued is done and the databases are closed.
    pub async fn close(&self) {
        let (sender, closed) = oneshot::channel();
        if self.0.send(Message::Close(sender)).is_ok() {
            let _ = closed.await;
        }
    }
}

/// Alternates between saving envelopes that wait and one piece of other work, so that neither holds up
/// the other for long, however much of it there is. Returns whom to tell that it has ended.
fn write_until_closed(
    writable: &mut Writable,
    mut messages: mpsc::UnboundedReceiver<Message>,
    told: (&Notify, &Progress, &Counts),
) -> Vec<oneshot::Sender<()>> {
    let mut work = VecDeque::new();
    let mut accepted = VecDeque::new();
    let mut closing = Vec::new();
    loop {
        // Sleeps only if there is nothing to do, and never for more to come.
        let mut next = if work.is_empty() && accepted.is_empty() {
            match messages.blocking_recv() {
                None => return closing,
                message => message,
            }
        } else {
            messages.try_recv().ok()
        };
        // All of them, as work may have come after many envelopes.
        while let Some(message) = next {
            match message {
                Message::Work(one) => work.push_back(one),
                Message::Accepted(one) => accepted.push_back(*one),
                Message::Close(closed) => {
                    // What is already queued still comes.
                    messages.close();
                    closing.push(closed);
                }
            }
            next = messages.try_recv().ok();
        }
        if !accepted.is_empty() {
            save(writable, &mut accepted, told);
        }
        if let Some(work) = work.pop_front() {
            work(writable);
        }
    }
}

/// Saves the first of the envelopes that wait, up to [`SAVED_TOGETHER`]. Those that are saved count as answered.
fn save(
    writable: &mut Writable,
    waiting: &mut VecDeque<Accepted>,
    (arrived, progress, counts): (&Notify, &Progress, &Counts),
) {
    let mut bytes = 0;
    let before = waiting.iter().take_while(|one| {
        let is_enough = bytes >= SAVED_TOGETHER;
        bytes += one.envelope.items.len();
        !is_enough
    });
    let count = before.count();
    let accepted: Vec<_> = waiting.drain(..count).collect();
    let envelopes = accepted.iter().map(|one| &one.envelope);
    let result = backlog::save(&mut writable.backlog, envelopes);
    match &result {
        Ok(()) => {
            progress.saved(&writable.backlog);
            arrived.notify_one();
        }
        Err(error) => tracing::error!(%error, "the Backlog could not be written"),
    }
    for Accepted {
        envelope,
        room,
        saved,
    } in accepted
    {
        debug_assert_eq!(room.backlog.bytes(), envelope.size());
        if result.is_ok() {
            counts.answered(&envelope);
        }
        drop(envelope);
        drop(room.memory);
        let answer = match result {
            Ok(()) => {
                room.backlog.keep();
                if let Some(arrival) = room.arrival {
                    arrival.saved();
                }
                Ok(())
            }
            Err(_) => {
                drop(room.backlog);
                if let Some(arrival) = room.arrival {
                    arrival.refuse(0);
                }
                Err(Error::NotSaved)
            }
        };
        // Whoever sent it may have gone.
        let _ = saved.send(answer);
    }
}
