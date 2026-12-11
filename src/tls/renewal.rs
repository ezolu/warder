//! Keeps a certificate that is valid.
//!
//! One task sleeps until the next thing is due: to renew the certificate, or to ask the authority again when
//! it wants that. An authority can move that forward, for example when it has to revoke certificates, so it
//! says itself how often it wants to be asked (RFC 9773, section 4.3).

use std::time::Duration;

use jiff::Timestamp;
use tokio::task::JoinHandle;

use super::{
    Challenge, Serving, Tls,
    acme::{self, Advice, Authority},
    certificate::{Certificate, Stored, Unusable},
};
use crate::{
    Clock,
    storage::{self, Storage},
};

/// How long it may take to get a certificate, and to ask when to renew one.
const TIME_TO_ISSUE: Duration = Duration::from_secs(120);
const TIME_TO_ASK: Duration = Duration::from_secs(30);

/// The first and the longest pause after a failure. Each is three times as long as the one before. This
/// stays below the five failures an hour that Let's Encrypt allows.
const PAUSES: [Duration; 2] = [Duration::from_secs(60), Duration::from_secs(60 * 60)];

/// How long to wait after a success, should the new certificate be due at once. That can only be if the
/// server's clock or the authority is wrong.
const PAUSE_AFTER_SUCCESS: Duration = Duration::from_secs(60 * 60);

/// When to ask again if the authority did not answer, and the limits on what it may want.
const ASK_AGAIN_IN: Duration = Duration::from_secs(6 * 60 * 60);
const ASK_AT_MOST_EVERY: Duration = Duration::from_secs(60 * 60);
const ASK_AT_LEAST_EVERY: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error(transparent)]
    Acme(#[from] acme::Error),
    #[error(transparent)]
    Unusable(#[from] Unusable),
    #[error("the certificate authority took too long")]
    TimeIsUp,
}

/// The task that gets and renews the certificate.
pub struct Renewal(JoinHandle<()>);

impl Renewal {
    /// Serves the certificate that is stored, if there is one, and starts to keep it valid.
    pub async fn start(
        tls: Tls,
        host: String,
        serving: Serving,
        challenge: Challenge,
        storage: Storage,
        clock: Clock,
    ) -> Result<Self, storage::Error> {
        let (directory, of) = (tls.directory.clone(), host.clone());
        let stored = storage.read(move |transaction| Stored::load(transaction, &directory, &of));
        let stored = stored.await?.and_then(|it| {
            let certificate = Certificate::new(&it.chain, &it.private_key);
            let log =
                |error: &Unusable| tracing::error!(%error, "a stored certificate is of no use");
            certificate.inspect_err(log).ok()
        });
        if let Some(certificate) = &stored {
            serving.set(certificate);
        }
        let authority = Authority {
            tls,
            host,
            challenge,
            storage,
            clock,
        };
        let keeping = keep_valid(authority, serving, stored.map(Current::new));
        Ok(Self(tokio::spawn(keeping)))
    }

    /// Gives up what is under way. It starts anew with the next server.
    pub async fn stop(self) {
        self.0.abort();
        let _ = self.0.await;
    }
}

/// The certificate that is served, and when to renew it.
struct Current {
    certificate: Certificate,
    renew_at: Timestamp,
    /// The window that the authority suggested, in which `renew_at` then is.
    window: Option<(Timestamp, Timestamp)>,
    /// When to ask for that window again, unless the authority has none.
    ask_at: Option<Timestamp>,
}

impl Current {
    fn new(certificate: Certificate) -> Self {
        Self {
            renew_at: two_thirds(&certificate),
            window: None,
            // At once.
            ask_at: Some(Timestamp::MIN),
            certificate,
        }
    }

    fn follow(&mut self, advice: &Advice, now: Timestamp) {
        let window = (advice.start, advice.end);
        if advice.end <= advice.start || advice.end >= self.certificate.not_after {
            tracing::warn!("the certificate authority suggests no usable time to renew");
            self.window = None;
            self.renew_at = two_thirds(&self.certificate);
        } else if self.window != Some(window) {
            self.window = Some(window);
            self.renew_at = random_time(window);
            tracing::info!(renew_at = %self.renew_at, "the certificate authority said when to renew");
        }
        let pause = advice
            .ask_again_in
            .clamp(ASK_AT_MOST_EVERY, ASK_AT_LEAST_EVERY);
        self.ask_at = Some(now + pause);
    }
}

async fn keep_valid(authority: Authority, serving: Serving, mut current: Option<Current>) {
    let clock = authority.clock.clone();
    let mut pause = PAUSES[0];
    let mut failed = false;
    // Not before this, whatever is due.
    let mut issue_from = Timestamp::MIN;
    loop {
        if let Some(current) = &mut current {
            ask_if_due(&authority, current).await;
        }
        let issue_at = current.as_ref().map_or(Timestamp::MIN, |it| it.renew_at);
        let issue_at = issue_at.max(issue_from);
        if issue_at > clock.now() {
            let ask_at = current.as_ref().and_then(|it| it.ask_at);
            clock
                .sleep_until(ask_at.map_or(issue_at, |ask_at| ask_at.min(issue_at)))
                .await;
            continue;
        }

        // If the last try did replace it, but the answer was lost, the authority refuses to replace it again.
        let replaces = current
            .as_ref()
            .filter(|it| it.window.is_some() && !failed)
            .map(|it| &it.certificate);
        match issue(&authority, replaces).await {
            Ok(certificate) => {
                serving.set(&certificate);
                let expires_at = certificate.not_after;
                tracing::info!(host = authority.host, %expires_at, "got a certificate");
                current = Some(Current::new(certificate));
                (failed, pause) = (false, PAUSES[0]);
                issue_from = clock.now() + PAUSE_AFTER_SUCCESS;
            }
            Err(error) => {
                issue_from = clock.now() + pause;
                let host = &authority.host;
                tracing::error!(host, %error, try_again_at = %issue_from, "got no certificate");
                (failed, pause) = (true, PAUSES[1].min(pause * 3));
            }
        }
    }
}

async fn issue(
    authority: &Authority,
    replaces: Option<&Certificate>,
) -> Result<Certificate, Error> {
    let clock = &authority.clock;
    let replaces = replaces.map(Certificate::own);
    let issued = tokio::select! {
        issued = authority.issue(replaces) => issued.map_err(Error::from),
        () = clock.sleep_until(clock.now() + TIME_TO_ISSUE) => Err(Error::TimeIsUp),
    };
    authority.challenge.clear();
    let issued = issued?;
    let certificate = Certificate::new(&issued.chain, &issued.private_key)?;

    let (directory, host) = (authority.tls.directory.clone(), authority.host.clone());
    let now = clock.now();
    let saving = authority
        .storage
        .write(move |transaction| issued.save(transaction, &directory, &host, now));
    if let Err(error) = saving.await {
        // It is still good until the server stops.
        tracing::error!(%error, "the new certificate was not stored");
    }
    Ok(certificate)
}

/// Asks the authority when to renew, if it is time to. It must not be asked about one that has expired.
async fn ask_if_due(authority: &Authority, current: &mut Current) {
    let clock = &authority.clock;
    let now = clock.now();
    if current.ask_at.is_none_or(|ask_at| ask_at > now) {
        return;
    }
    if current.certificate.not_after <= now {
        current.ask_at = None;
        return;
    }
    let advice = tokio::select! {
        advice = authority.advice(current.certificate.own()) => advice.map_err(Error::from),
        () = clock.sleep_until(now + TIME_TO_ASK) => Err(Error::TimeIsUp),
    };
    match advice {
        Ok(Some(advice)) => current.follow(&advice, clock.now()),
        Ok(None) => current.ask_at = None,
        Err(error) => {
            tracing::warn!(%error, "the certificate authority did not say when to renew");
            current.ask_at = Some(clock.now() + ASK_AGAIN_IN);
        }
    }
}

/// When two thirds of the time for which `certificate` is valid are over.
fn two_thirds(certificate: &Certificate) -> Timestamp {
    let lifetime = certificate.not_after.duration_since(certificate.not_before);
    certificate.not_before + lifetime * 2 / 3
}

/// Any time in the window, so that not everyone renews at the same moment.
fn random_time((start, end): (Timestamp, Timestamp)) -> Timestamp {
    let random = getrandom::u64().expect("the system has random bytes");
    let seconds = end.duration_since(start).as_secs().unsigned_abs().max(1);
    start + Duration::from_secs(random % seconds)
}
