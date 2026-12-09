//! A small Extension, as a binary built on the core passes one (ADR 0017).

use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::oneshot;
use warder::extension::{Answer, Asked, Category, Extension, Ready, Reason, Refusal, Scope};

/// Its reasons to refuse.
pub static REASONS: [Reason; 2] = [
    Reason::new("over_quota", "over the monthly quota"),
    // Text that a page must escape.
    Reason::new("paused", "while the plan was <b>paused</b>"),
];

pub fn over_quota() -> &'static Reason {
    &REASONS[0]
}

pub fn paused() -> &'static Reason {
    &REASONS[1]
}

type Rule = Box<dyn Fn(&Asked) -> Answer + Send>;

/// Takes everything until it is told otherwise, and keeps what it was asked.
pub struct TestExtension {
    rule: Mutex<Rule>,
    asked: Mutex<Vec<Asked>>,
    ready: Mutex<Option<oneshot::Receiver<()>>>,
}

impl TestExtension {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            rule: Mutex::new(Box::new(|_| Answer::Take)),
            asked: Mutex::default(),
            ready: Mutex::default(),
        })
    }

    /// One that is ready once the test sends to what this returns. After a restart, it is ready at once.
    pub fn not_ready() -> (Arc<Self>, oneshot::Sender<()>) {
        let (ready, is_ready) = oneshot::channel();
        let extension = Self::new();
        *lock(&extension.ready) = Some(is_ready);
        (extension, ready)
    }

    /// From now on, it answers as `rule` says.
    pub fn answer(&self, rule: impl Fn(&Asked) -> Answer + Send + 'static) {
        *lock(&self.rule) = Box::new(rule);
    }

    /// What it was asked so far, and forgets it.
    pub fn asked(&self) -> Vec<Asked> {
        std::mem::take(&mut lock(&self.asked))
    }
}

impl Extension for TestExtension {
    fn ready(&self) -> Ready {
        match lock(&self.ready).take() {
            Some(is_ready) => Ready::when(async {
                let _ = is_ready.await;
            }),
            None => Ready::now(),
        }
    }

    fn take(&self, asked: &Asked) -> Answer {
        lock(&self.asked).push(*asked);
        lock(&self.rule)(asked)
    }

    fn reasons(&self) -> &'static [Reason] {
        &REASONS
    }
}

/// Refuses `categories` for `seconds`.
pub fn refuse(
    categories: &'static [Category],
    scope: Scope,
    seconds: u32,
    reason: &'static Reason,
) -> Answer {
    Answer::Refuse(Refusal {
        categories,
        scope,
        seconds,
        reason,
    })
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
