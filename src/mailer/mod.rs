//! Email, through the installation's SMTP server.
//!
//! Emails that are not Notifications have one sending place (ADR 0024), so they go out one after the
//! other. They wait in memory, because they can hold links that let someone in, and those are never
//! stored. An email that fails is logged and not sent again: whoever waits for it can ask for another.
//!
//! Notifications are sent in places of their own, each through a connection of its own, with
//! [`Mailer::send_notification`], so that they never make the others wait.

mod smtp;

use std::{pin::Pin, sync::Arc, time::Duration};

use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
};

use jiff::Timestamp;

use self::smtp::Sender;
pub use self::smtp::{Failure, InvalidSmtp, Smtp, Step, hand_over, message};
use crate::{BaseUrl, Clock};

/// How long sending one email may take.
const TIME_TO_SEND: Duration = Duration::from_secs(10);

/// How many emails can wait. More only come when the mail server hangs, or when someone floods Warder.
const MOST_WAITING: usize = 100;

pub struct Email {
    pub to: String,
    pub subject: String,
    /// Plain text.
    pub text: String,
}

/// Writes an email when it is its turn, or finds that there is none to send.
type Writing = Pin<Box<dyn Future<Output = Option<Email>> + Send>>;

/// What to do once the mail server has taken an email. It is dropped if that does not happen.
type Then = Pin<Box<dyn Future<Output = ()> + Send>>;

/// Takes emails to send. Cloning it is cheap.
#[derive(Clone)]
pub struct Mailer {
    waiting: mpsc::Sender<(Writing, Option<Then>)>,
    sender: Arc<Sender>,
}

/// The task that sends them.
pub struct Sending {
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

impl Mailer {
    /// Starts to send through `smtp`, as the server that people open at `base_url`.
    pub async fn start(
        smtp: Smtp,
        base_url: &BaseUrl,
        clock: Clock,
    ) -> Result<(Self, Sending), InvalidSmtp> {
        let sender = Arc::new(Sender::new(smtp, base_url).await?);
        let (mailer, waiting) = mpsc::channel(MOST_WAITING);
        let (stop, stopping) = oneshot::channel();
        let task = tokio::spawn(send_until_stopped(sender.clone(), clock, waiting, stopping));
        let stop = Some(stop);
        let mailer = Self {
            waiting: mailer,
            sender,
        };
        Ok((mailer, Sending { stop, task }))
    }

    /// Sends the email that `writing` returns, if it returns one. This does not wait for any of it, so it
    /// takes as long whether there is an email or not.
    ///
    /// `writing` runs in the sending place, so it may look things up and store them, but must not wait for
    /// anything outside Warder.
    pub fn send(&self, writing: impl Future<Output = Option<Email>> + Send + 'static) {
        self.queue(Box::pin(writing), None);
    }

    /// The same, and runs `then` once the mail server has taken the email. Whatever else becomes of it, `then` is
    /// dropped without being run: if too many wait, if the mail server fails, if `writing` returns none, and if
    /// Warder stops before. So a value in it can tell that the email is settled by being dropped.
    ///
    /// `then` runs in the sending place too.
    pub fn send_then(
        &self,
        writing: impl Future<Output = Option<Email>> + Send + 'static,
        then: impl Future<Output = ()> + Send + 'static,
    ) {
        self.queue(Box::pin(writing), Some(Box::pin(then)));
    }

    fn queue(&self, writing: Writing, then: Option<Then>) {
        if self.waiting.try_send((writing, then)).is_err() {
            tracing::warn!("an email was dropped, because too many wait or the server is stopping");
        }
    }
}

impl Mailer {
    /// Hands `email`, a Notification, to the mail server at once, in the caller's place. It has no time limit, so the
    /// caller needs one. Says at which step it failed, if it did.
    pub async fn send_notification(&self, email: &Email, now: Timestamp) -> Result<(), Failure> {
        let mut connection = self.sender.send_notification(email, now).await?;
        // Only to be polite, and the caller's time limit covers it.
        let _ = connection.quit().await;
        Ok(())
    }
}

impl Sending {
    /// Takes no more emails, and returns once those that wait were sent.
    pub async fn finish(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        let _ = (&mut self.task).await;
    }

    /// Drops the emails that wait, and the one under way.
    pub fn abort(&self) {
        self.task.abort();
    }
}

async fn send_until_stopped(
    sender: Arc<Sender>,
    clock: Clock,
    mut waiting: mpsc::Receiver<(Writing, Option<Then>)>,
    mut stopping: oneshot::Receiver<()>,
) {
    loop {
        let next = tokio::select! {
            biased;
            _ = &mut stopping, if !waiting.is_closed() => {
                waiting.close();
                continue;
            }
            next = waiting.recv() => next,
        };
        let Some((writing, then)) = next else { return };
        if let Some(email) = writing.await {
            send(&sender, &clock, &email, then).await;
        }
    }
}

async fn send(sender: &Sender, clock: &Clock, email: &Email, then: Option<Then>) {
    let now = clock.now();
    let time_is_up = clock.sleep_until(now + TIME_TO_SEND);
    tokio::pin!(time_is_up);
    let sent = tokio::select! {
        sent = sender.send(email, now) => sent,
        () = &mut time_is_up => Err(smtp::Error::TimeIsUp),
    };
    let (to, subject) = (&email.to, &email.subject);
    match sent {
        Ok(mut connection) => {
            tracing::info!(to, subject, "sent an email");
            if let Some(then) = then {
                then.await;
            }
            // Only to be polite, so it does not matter whether the server answers.
            tokio::select! {
                _ = connection.quit() => {}
                () = time_is_up => {}
            }
        }
        Err(error) => tracing::error!(to, subject, %error, "an email was not sent"),
    }
}
