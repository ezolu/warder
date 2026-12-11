//! What becomes of the emails that bring a link, for whoever asked for one.
//!
//! The database has how a link is to get to the person, and `sent` only once the mail server has taken the email. Those
//! under way are in memory, as the emails are, so one that is lost in any way, a restart too, shows as not sent.

use std::{
    collections::HashSet,
    sync::{Arc, Mutex, PoisonError},
};

use tokio::sync::oneshot;

use super::Token;

/// What became of a link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// Whoever made it was shown the link, to pass it on.
    Shown,
    /// Its email waits for its turn, or for the mail server.
    UnderWay,
    /// The mail server has taken the email.
    Sent,
    /// There was an email to send, and it was not sent. Nothing sends it again by itself.
    Failed,
}

/// The links whose emails are under way, by what the server keeps of their tokens.
#[derive(Clone, Default)]
pub struct UnderWay(Arc<Mutex<HashSet<[u8; 32]>>>);

/// Those that were under way at one moment.
pub struct WereUnderWay(HashSet<[u8; 32]>);

/// The email with one link, for as long as this exists. Whoever sends it drops this when it is settled, so however an
/// email is lost, its link does not stay [`Delivery::UnderWay`].
pub struct BeingSent {
    all: UnderWay,
    token: [u8; 32],
    /// Only dropped, which [`BeingSent::settled`] sees.
    settled: Option<oneshot::Sender<()>>,
}

impl UnderWay {
    pub fn add(&self, token: &Token) -> BeingSent {
        let token = token.stored_for_link();
        self.change(|all| all.insert(token));
        BeingSent {
            all: self.clone(),
            token,
            settled: None,
        }
    }

    /// To be asked before the database is: an email that is settled meanwhile is stored by then, and never looks lost.
    pub fn now(&self) -> WereUnderWay {
        WereUnderWay(self.change(|all| all.clone()))
    }

    fn change<T>(&self, change: impl FnOnce(&mut HashSet<[u8; 32]>) -> T) -> T {
        change(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl WereUnderWay {
    /// What became of the link with `token`, for which the database has `stored`.
    pub fn delivery(&self, stored: &str, token: &[u8; 32]) -> Delivery {
        match stored {
            "shown" => Delivery::Shown,
            "sent" => Delivery::Sent,
            _ if self.0.contains(token) => Delivery::UnderWay,
            _ => Delivery::Failed,
        }
    }
}

impl BeingSent {
    /// What the server keeps of the token in the link.
    pub(super) fn token(&self) -> [u8; 32] {
        self.token
    }

    /// What returns once this is dropped.
    pub fn settled(&mut self) -> impl Future<Output = ()> + Send + use<> {
        let (settled, is_settled) = oneshot::channel();
        self.settled = Some(settled);
        async move {
            let _ = is_settled.await;
        }
    }
}

impl Drop for BeingSent {
    fn drop(&mut self) {
        self.all.change(|all| all.remove(&self.token));
    }
}
