//! A small Extension, as a binary built on the core passes one (ADR 0017).

use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::{oneshot, watch};
use warder::extension::{
    Answer, Asked, Category, Extension, Limits, LimitsAnswer, Member, Ready, Reason, Refusal, Role,
    Scope, Unreadable,
};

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

type Operators = Box<dyn Fn(&Member) -> bool + Send>;

/// What it answers when it is asked for an Organisation's limits.
#[derive(Clone, Copy)]
pub enum LimitsRule {
    /// These, after a moment.
    Are(Limits),
    /// That they cannot be read.
    Unreadable,
    /// Nothing, ever.
    Hang,
}

/// Takes everything, names every Owner an Operator and gives the installation's limits until it is told otherwise, and
/// keeps what it was asked.
pub struct TestExtension {
    rule: Mutex<Rule>,
    asked: Mutex<Vec<Asked>>,
    ready: Mutex<Option<oneshot::Receiver<()>>>,
    operators: Mutex<Operators>,
    limits: Mutex<LimitsRule>,
    /// How often it was asked for the limits of each Organisation, by its id.
    limits_asked: Arc<watch::Sender<Vec<i64>>>,
}

impl TestExtension {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            rule: Mutex::new(Box::new(|_| Answer::Take)),
            asked: Mutex::default(),
            ready: Mutex::default(),
            operators: Mutex::new(Box::new(|member| member.role == Role::Owner)),
            limits: Mutex::new(LimitsRule::Are(Limits::default())),
            limits_asked: Arc::default(),
        })
    }

    /// From now on, those for whom `rule` is true are the Operators.
    pub fn name_operators(&self, rule: impl Fn(&Member) -> bool + Send + 'static) {
        *lock(&self.operators) = Box::new(rule);
    }

    /// From now on, it answers as `rule` says when it is asked for limits.
    pub fn limit(&self, rule: LimitsRule) {
        *lock(&self.limits) = rule;
    }

    /// The Organisations whose limits it was asked for so far, once for each time.
    pub fn limits_asked(&self) -> Vec<i64> {
        self.limits_asked.borrow().clone()
    }

    /// Waits until it was asked for limits `times` times in all.
    pub async fn until_limits_asked(&self, times: usize) {
        let mut asked = self.limits_asked.subscribe();
        let _ = asked.wait_for(|asked| asked.len() >= times).await;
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

    fn is_operator(&self, member: &Member) -> bool {
        lock(&self.operators)(member)
    }

    fn limits(&self, organisation_id: i64) -> LimitsAnswer {
        let rule = *lock(&self.limits);
        let asked = self.limits_asked.clone();
        // Counted once the core waits for the answer.
        LimitsAnswer::when(async move {
            asked.send_modify(|asked| asked.push(organisation_id));
            match rule {
                LimitsRule::Are(limits) => {
                    tokio::task::yield_now().await;
                    Ok(limits)
                }
                LimitsRule::Unreadable => Err(Unreadable),
                LimitsRule::Hang => std::future::pending().await,
            }
        })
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
