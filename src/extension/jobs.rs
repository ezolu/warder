//! An Extension's jobs (ADR 0017), which work in the background. Each wakes only when it said that something is due, or
//! when it is woken, and none keeps a timer while nothing is due (ADR 0016).

use std::{future::Future, pin::Pin, sync::Arc};

use jiff::Timestamp;
use tokio::{sync::watch, task::JoinSet};

use super::Core;

/// Work that an Extension does in the background.
pub trait Job: Send + Sync + 'static {
    /// Unique among the Extension's jobs, such as `invoices`. [`Core::wake`] wakes it by this.
    fn name(&self) -> &'static str;

    /// Does what is due, and says when it runs next. It runs once as the server starts, and after that when that time has
    /// come on the server's clock, or when it is woken. What fails is the job's to log and try again: say when.
    ///
    /// When the server stops, a run under way has as long as the requests under way to finish, up to 5 seconds, and is
    /// then dropped wherever it is. A write that it queued is done whole or not at all.
    fn run(&self, core: Core) -> Pin<Box<dyn Future<Output = Next> + Send>>;
}

/// When a job runs next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    At(Timestamp),
    /// Only once it is woken.
    WhenWoken,
}

/// The tasks of an Extension's jobs.
pub(crate) struct Jobs {
    stop: watch::Sender<bool>,
    running: JoinSet<()>,
}

impl Jobs {
    pub fn start(core: &Core, jobs: Vec<Arc<dyn Job>>) -> Self {
        let (stop, stopping) = watch::channel(false);
        let mut running = JoinSet::new();
        for job in jobs {
            running.spawn(run(job, core.clone(), stopping.clone()));
        }
        Self { stop, running }
    }

    /// Starts no more runs, and returns once those under way have ended.
    pub async fn finish(&mut self) {
        self.stop.send_replace(true);
        while self.running.join_next().await.is_some() {}
    }

    /// Ends the runs under way.
    pub fn abort(&mut self) {
        self.running.abort_all();
    }
}

async fn run(job: Arc<dyn Job>, core: Core, mut stopping: watch::Receiver<bool>) {
    let woken = core.job_waker(job.name());
    loop {
        if *stopping.borrow_and_update() {
            return;
        }
        let next = job.run(core.clone()).await;
        let is_due = async {
            match next {
                Next::At(at) => core.clock().sleep_until(at).await,
                Next::WhenWoken => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            _ = stopping.changed() => return,
            () = woken.notified() => {}
            () = is_due => {}
        }
    }
}
