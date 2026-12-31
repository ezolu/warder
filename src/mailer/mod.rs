//! Email, through the installation's SMTP server. Which one that is can change while Warder runs, and there may be none
//! (`settings.rs`): each email goes through the one there is at its turn, and one whose turn comes while email is off is
//! dropped, unwritten.
//!
//! Emails that are not Notifications have one sending place (ADR 0024), so they go out one after the
//! other. They wait in memory, because they can hold links that let someone in, and those are never
//! stored. An email that fails is logged and not sent again: whoever waits for it can ask for another.
//!
//! An email of an Organisation is not sent while it is closed (ADR 0018): whether it is, is asked once it is the email's
//! turn, before it is written.
//!
//! Notifications are sent in places of their own, each through a connection of its own, with
//! [`Mailer::send_notification`], so that they never make the others wait.
//!
//! An Extension's emails that it keeps with its own change (`due.rs`) wait on disk instead, and take the sending place
//! only when none of the others waits. While email is off, they stay there.

mod due;
mod settings;
mod smtp;

use std::{pin::Pin, sync::Arc, time::Duration};

use tokio::{
    sync::{Mutex, mpsc, oneshot, watch},
    task::JoinHandle,
};

use jiff::Timestamp;
use lettre::transport::smtp::client::AsyncSmtpConnection;

pub(crate) use self::due::keep;
use self::{due::Due, settings::Current, smtp::Sender};
pub use self::{
    settings::{ChangeError, Problems, Settings, Trouble, Typed},
    smtp::{Failure, InvalidSmtp, Reached, Security, Server, Smtp, Step, hand_over, message},
};
use crate::{
    BaseUrl, Clock, InstallationKey, StartError,
    notifications::Channels,
    projects::ClosedOrganisations,
    storage::{self, Storage},
};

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

/// Whom an email is about.
#[derive(Clone, Copy, Debug)]
pub enum Of {
    /// A User alone, such as the link to set a new password.
    User,
    /// The Organisation with this id, such as an Invitation. None is sent while it is closed.
    Organisation(i64),
}

/// Writes an email when it is its turn, or finds that there is none to send.
type Writing = Pin<Box<dyn Future<Output = Option<Email>> + Send>>;

/// What to do once the mail server has taken an email. It is dropped if that does not happen.
type Then = Pin<Box<dyn Future<Output = ()> + Send>>;

/// Takes emails to send, and has the settings of the mail server that they go through. Cloning it is cheap.
#[derive(Clone)]
pub struct Mailer {
    waiting: mpsc::Sender<Waiting>,
    due: due::Added,
    /// It follows the database, where the environment sets no mail server.
    current: Arc<watch::Sender<Current>>,
    /// Held while the mail server is changed, until that is stored.
    changing: Arc<Mutex<()>>,
    key: Option<InstallationKey>,
    base_url: BaseUrl,
    clock: Clock,
    storage: Storage,
}

/// An email that waits for its turn.
struct Waiting {
    of: Of,
    writing: Writing,
    then: Option<Then>,
}

/// The task that sends them.
pub struct Sending {
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

/// Which mail server email goes through from the start.
pub struct Configured {
    /// The one in the environment.
    pub fixed: Option<Smtp>,
    /// What opens the password of the one that an Operator set in Settings, which is used without `fixed`.
    pub key: Option<InstallationKey>,
}

impl Mailer {
    /// Starts to send, as the server that people open at `base_url`, also the emails that wait in `storage`.
    /// `closed` says which Organisations are closed.
    pub async fn start(
        Configured { fixed, key }: Configured,
        base_url: &BaseUrl,
        (clock, storage): (Clock, Storage),
        closed: ClosedOrganisations,
    ) -> Result<(Self, Sending), StartError> {
        let current = match fixed {
            Some(smtp) => Current::fixed(Sender::new(smtp, base_url).await?),
            None => Current::load(&storage, key.as_ref(), base_url).await?,
        };
        let current = Arc::new(watch::Sender::new(current));
        let (mailer, waiting) = mpsc::channel(MOST_WAITING);
        let (stop, stopping) = oneshot::channel();
        let due = due::Added::default();
        let sending = Turns {
            current: current.subscribe(),
            due: due::Lane::new(storage.clone(), clock.clone(), due.clone()),
            clock: clock.clone(),
            closed,
        };
        let task = tokio::spawn(sending.send_until_stopped(waiting, stopping));
        let stop = Some(stop);
        let mailer = Self {
            waiting: mailer,
            due,
            current,
            changing: Arc::default(),
            key,
            base_url: base_url.clone(),
            clock,
            storage,
        };
        Ok((mailer, Sending { stop, task }))
    }

    /// Whether email is on now: whether there is a mail server that Warder can use.
    pub fn is_on(&self) -> bool {
        self.current.borrow().sender.is_some()
    }

    /// Itself while email is on. Ask each time, as an Operator can change that while Warder runs.
    pub fn on(&self) -> Option<&Self> {
        self.is_on().then_some(self)
    }

    /// Sends the email that `writing` returns, if it returns one. This does not wait for any of it, so it
    /// takes as long whether there is an email or not. If it is `of` an Organisation that is closed when it is its turn,
    /// `writing` does not run, and nothing is sent.
    ///
    /// `writing` runs in the sending place, so it may look things up and store them, but must not wait for
    /// anything outside Warder.
    pub fn send(&self, of: Of, writing: impl Future<Output = Option<Email>> + Send + 'static) {
        self.queue(of, Box::pin(writing), None);
    }

    /// The same, and runs `then` once the mail server has taken the email. Whatever else becomes of it, `then` is
    /// dropped without being run: if too many wait, if the mail server fails, if `writing` returns none, and if
    /// Warder stops before. So a value in it can tell that the email is settled by being dropped.
    ///
    /// `then` runs in the sending place too.
    pub fn send_then(
        &self,
        of: Of,
        writing: impl Future<Output = Option<Email>> + Send + 'static,
        then: impl Future<Output = ()> + Send + 'static,
    ) {
        self.queue(of, Box::pin(writing), Some(Box::pin(then)));
    }

    /// Tells it that a transaction that committed may have kept emails with [`keep`], which are due now.
    pub(crate) fn kept(&self) {
        self.due.added();
    }

    fn queue(&self, of: Of, writing: Writing, then: Option<Then>) {
        let waiting = Waiting { of, writing, then };
        if self.waiting.try_send(waiting).is_err() {
            tracing::warn!("an email was dropped, because too many wait or the server is stopping");
        }
    }
}

impl Mailer {
    /// Hands `email`, a Notification, to the mail server at once, in the caller's place. It has no time limit, so the
    /// caller needs one. Says at which step it failed, if it did, or `None` if email is off.
    pub async fn send_notification(
        &self,
        email: &Email,
        now: Timestamp,
    ) -> Option<Result<(), Failure>> {
        let sender = self.current.borrow().sender.clone()?;
        let mut connection = match sender.send_in_steps(email, now, &Reached::default()).await {
            Ok(connection) => connection,
            Err(failure) => return Some(Err(failure)),
        };
        // Only to be polite, and the caller's time limit covers it.
        let _ = connection.quit().await;
        Some(Ok(()))
    }
}

/// Why an email was not sent in the time that it has.
#[derive(Clone, Copy, Debug)]
pub enum NotSent {
    Failed(Failure),
    /// The mail server took longer than 10 seconds, and was at this step then.
    TimeIsUp(Step),
}

impl NotSent {
    /// At which step, and with which code if the mail server gave one.
    fn at(self) -> (Step, Option<u16>) {
        match self {
            Self::Failed(failure) => (failure.step, failure.code),
            Self::TimeIsUp(step) => (step, None),
        }
    }
}

impl Mailer {
    /// Hands `email`, a test for whoever asked for it, to the mail server at once, in the caller's place and within 10
    /// seconds. Nothing pauses if it fails, and nothing that waits is sent sooner if it does not. Returns `None` if
    /// email is off.
    pub async fn send_test(&self, email: &Email) -> Option<Result<(), NotSent>> {
        let sender = self.current.borrow().sender.clone()?;
        let to = &email.to;
        let taken = async { tracing::info!(to, "sent a test email") };
        let sent = send_in_steps(&sender, &self.clock, email, taken).await;
        if let Err(why) = sent {
            let (step, code) = why.at();
            tracing::error!(to, ?step, code, "a test email was not sent");
        }
        Some(sent)
    }
}

/// The mail server's settings, which an Operator changes (ADR 0033).
impl Mailer {
    pub fn settings(&self) -> Arc<Settings> {
        self.current.borrow().settings.clone()
    }

    /// Whether there is an Installation key, without which no password can be stored (ADR 0034).
    pub fn has_key(&self) -> bool {
        self.key.is_some()
    }

    /// How often the mail server changed since the start. What failed before the last change says nothing of the one
    /// there is now. On the writer, this is exact.
    pub fn changes(&self) -> u64 {
        self.current.borrow().changes
    }

    /// Sends all email through the mail server that was `typed`, from now on, also what waits, for `channels` too. An empty
    /// password keeps the one there is, if it goes to the same server and user.
    pub async fn change(
        &self,
        by: &str,
        typed: &Typed,
        channels: &Channels,
    ) -> Result<(), ChangeError> {
        let changing = self.changing.clone().lock_owned().await;
        let current = self.current.borrow().clone();
        let key = match (&*current.settings, &self.key) {
            (Settings::Environment(_), _) | (_, None) => return Err(ChangeError::Closed),
            (_, Some(key)) => key,
        };
        let smtp = typed.read(current.saved()).map_err(ChangeError::Wrong)?;
        let store = settings::store(&smtp, key);
        let server = smtp.server.clone();
        let (host, port) = (server.host.clone(), server.port);
        let sender = Sender::new(smtp, &self.base_url).await?;
        let settings = Settings::Saved {
            server,
            trouble: None,
        };
        self.replace(store, (settings, Some(sender)), channels, changing)
            .await?;
        tracing::info!(by, host, port, "changed the mail server");
        Ok(())
    }

    /// Deletes the mail server that is set in Settings, with its password. Emails that wait in memory are dropped.
    pub async fn turn_off(&self, by: &str, channels: &Channels) -> Result<(), ChangeError> {
        let changing = self.changing.clone().lock_owned().await;
        if matches!(*self.settings(), Settings::Environment(_)) {
            return Err(ChangeError::Closed);
        }
        let delete =
            |main: &rusqlite::Transaction<'_>| main.execute("DELETE FROM smtp", []).map(drop);
        self.replace(delete, (Settings::Off, None), channels, changing)
            .await?;
        tracing::info!(by, "turned off email");
        Ok(())
    }

    /// Runs `store`, and once that is on disk, uses what it stored, even if the caller has gone. Nobody else changes the
    /// mail server until then, as `changing` is held.
    async fn replace(
        &self,
        store: impl FnOnce(&rusqlite::Transaction<'_>) -> rusqlite::Result<()> + Send + 'static,
        (settings, sender): (Settings, Option<Sender>),
        channels: &Channels,
        changing: tokio::sync::OwnedMutexGuard<()>,
    ) -> Result<(), storage::Error> {
        let now = self.clock.now();
        let store = move |main: &rusqlite::Transaction<'_>| {
            store(main)?;
            settings::start_afresh(main, now)?;
            Ok::<_, storage::Error>(())
        };
        let (mailer, channels) = (self.clone(), channels.clone());
        let follow = move |(): &()| {
            mailer.current.send_modify(|current| {
                *current = Current {
                    settings: Arc::new(settings),
                    sender: sender.map(Arc::new),
                    changes: current.changes + 1,
                };
            });
            channels.nudge();
            drop(changing);
        };
        self.storage.write_then(store, follow).await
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

/// How long the emails that are due wait, once the mail server did not take one.
#[derive(Clone, Copy)]
struct Pause {
    until: Timestamp,
    /// The [`Current::changes`] of the mail server that did not. They wait for no other.
    changes: u64,
}

/// What sends the emails that wait, each in its turn.
struct Turns {
    current: watch::Receiver<Current>,
    clock: Clock,
    closed: ClosedOrganisations,
    due: due::Lane,
}

impl Turns {
    async fn send_until_stopped(
        mut self,
        mut waiting: mpsc::Receiver<Waiting>,
        mut stopping: oneshot::Receiver<()>,
    ) {
        let mut pause: Option<Pause> = None;
        loop {
            let (is_on, changes) = {
                let current = self.current.borrow_and_update();
                (current.sender.is_some(), current.changes)
            };
            // Another mail server may take what the last did not. It may have been set while the email was tried.
            let paused_until = pause.filter(|it| it.changes == changes).map(|it| it.until);
            let next = tokio::select! {
                biased;
                _ = &mut stopping, if !waiting.is_closed() => {
                    waiting.close();
                    continue;
                }
                Ok(()) = self.current.changed() => continue,
                next = waiting.recv() => next,
                // Only when none of the others waits, and never once it stops: they wait on disk until the next start.
                due = self.due.next(paused_until), if is_on && !waiting.is_closed() => {
                    pause = self.send_due(due).await;
                    continue;
                }
            };
            let Some(Waiting { of, writing, then }) = next else {
                return;
            };
            if self.is_closed(of) {
                continue;
            }
            let Some(sender) = self.sender() else {
                tracing::info!("an email was not sent, as email is off");
                continue;
            };
            if let Some(email) = writing.await {
                send(&sender, &self.clock, &email, then).await;
            }
        }
    }

    /// What sends now, unless email is off.
    fn sender(&self) -> Option<Arc<Sender>> {
        self.current.borrow().sender.clone()
    }

    /// Whether an email `of` someone is not to be sent, because its Organisation is closed.
    fn is_closed(&self, of: Of) -> bool {
        let Of::Organisation(organisation) = of else {
            return false;
        };
        let closed = self.closed.is_closed(organisation);
        if closed {
            tracing::info!(
                organisation,
                "an email of a closed Organisation was not sent"
            );
        }
        closed
    }

    /// Sends `due`, and deletes it once the mail server has taken it, before anything else. One that the mail server
    /// refuses for good, or that cannot be written, is dropped at once. Returns how long the next that is due waits, if
    /// it does: only after a failure that may be the mail server's.
    async fn send_due(&mut self, due: Due) -> Option<Pause> {
        let Current {
            sender, changes, ..
        } = self.current.borrow().clone();
        // It waits on disk until email is on again.
        let sender = sender?;
        if self.is_closed(due.of) {
            self.due.settle(due.id).await;
            return None;
        }
        let (to, subject) = (&due.email.to, &due.email.subject);
        let (lane, id) = (&mut self.due, due.id);
        let taken = async {
            tracing::info!(to, subject, "sent an email");
            lane.settle(id).await;
        };
        match send_in_steps(&sender, &self.clock, &due.email, taken).await {
            Ok(()) => None,
            // The mail server there is now has not been asked yet.
            Err(_) if self.current.borrow().changes != changes => None,
            Err(NotSent::Failed(failure)) if is_refused_for_good(failure) => {
                tracing::error!(
                    to,
                    subject,
                    step = ?failure.step,
                    code = failure.code,
                    "the mail server refused an email of the Extension for good, which is dropped"
                );
                self.due.settle(due.id).await;
                None
            }
            Err(why) => {
                let (step, code) = why.at();
                tracing::error!(to, subject, ?step, code, "an email was not sent");
                let current = self.current.clone();
                let is_current = move || current.borrow().changes == changes;
                self.due.failed(&due, is_current).await;
                let until = self.clock.now() + due::PAUSE;
                Some(Pause { until, changes })
            }
        }
    }
}

/// Whether `failure` says that the mail server will never take this email, though it is well: it refused its recipient
/// or the email itself with a code that does not start with 4, or it cannot be written for that recipient. Sending it
/// again would only hold up the others.
fn is_refused_for_good(failure: Failure) -> bool {
    matches!(failure.step, Step::Recipient | Step::Message)
        && failure.refused
        && !matches!(failure.code, Some(400..=499))
}

/// Sends `email` in its turn, and runs `then` once the mail server has taken it. What came of it is only logged.
async fn send(sender: &Sender, clock: &Clock, email: &Email, then: Option<Then>) {
    let (to, subject) = (&email.to, &email.subject);
    let taken = async {
        tracing::info!(to, subject, "sent an email");
        if let Some(then) = then {
            then.await;
        }
    };
    let now = clock.now();
    let sent = in_time(clock, now, sender.send(email, now), taken).await;
    if let Err(error) = sent.unwrap_or(Err(smtp::Error::TimeIsUp)) {
        tracing::error!(to, subject, %error, "an email was not sent");
    }
}

/// Hands `email` over step by step, and runs `taken` once the mail server has taken it.
async fn send_in_steps(
    sender: &Sender,
    clock: &Clock,
    email: &Email,
    taken: impl Future<Output = ()>,
) -> Result<(), NotSent> {
    let (now, reached) = (clock.now(), Reached::default());
    let sending = sender.send_in_steps(email, now, &reached);
    let sent = in_time(clock, now, sending, taken).await;
    match sent {
        Some(sent) => sent.map_err(NotSent::Failed),
        None => Err(NotSent::TimeIsUp(reached.step())),
    }
}

/// Runs `sending`, which hands an email over and returns the connection, and then `taken` before anything else. Returns
/// `None` if [`TIME_TO_SEND`] from `now` on is up first.
async fn in_time<E>(
    clock: &Clock,
    now: Timestamp,
    sending: impl Future<Output = Result<AsyncSmtpConnection, E>>,
    taken: impl Future<Output = ()>,
) -> Option<Result<(), E>> {
    let time_is_up = clock.sleep_until(now + TIME_TO_SEND);
    tokio::pin!(time_is_up);
    let sent = tokio::select! {
        sent = sending => sent,
        () = &mut time_is_up => return None,
    };
    let mut connection = match sent {
        Ok(connection) => connection,
        Err(error) => return Some(Err(error)),
    };
    taken.await;
    // Only to be polite, so it does not matter whether the server answers.
    tokio::select! {
        _ = connection.quit() => {}
        () = time_is_up => {}
    }
    Some(Ok(()))
}
