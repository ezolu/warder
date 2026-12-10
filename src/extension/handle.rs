//! What the core hands an Extension to work with (ADR 0017): its tables in the main database, the core's functions that
//! take part in the same transaction, the counts of what was taken, and its jobs.

use std::{cell::Cell, collections::HashMap, sync::Arc};

use jiff::Timestamp;
use rusqlite::{Params, Row, Statement, Transaction};
use tokio::sync::Notify;

use super::{
    Extension,
    tables::{Enforced, Rules, as_the_core},
};
use crate::{
    Clock, Usage,
    cron_monitors::CronMonitors,
    notifications::Channels,
    people::{CreateError, Created, Owner, People},
    projects::{Closing, Projects},
    storage::{Error, Storage},
};

/// The core, as an Extension sees it. Cloning it is cheap, and gives the same one.
///
/// The Extension gets it in [`Extension::start`], and with each command and run of a job.
#[derive(Clone)]
pub struct Core(Arc<Inner>);

struct Inner {
    storage: Storage,
    clock: Clock,
    channels: Channels,
    people: People,
    projects: Projects,
    cron_monitors: CronMonitors,
    rules: Rules,
    extension: Arc<dyn Extension>,
    /// Each job's, by its name.
    jobs: HashMap<&'static str, Arc<Notify>>,
}

impl Core {
    pub(crate) fn new(
        storage: Storage,
        clock: Clock,
        channels: Channels,
        people: People,
        (projects, cron_monitors): (Projects, CronMonitors),
        extension: Arc<dyn Extension>,
        jobs: &[Arc<dyn super::Job>],
    ) -> Self {
        let rules = Rules::of(extension.tables().as_ref());
        let jobs_given = jobs.len();
        let jobs: HashMap<_, _> = jobs
            .iter()
            .map(|job| (job.name(), Arc::default()))
            .collect();
        assert_eq!(
            jobs.len(),
            jobs_given,
            "each of the Extension's jobs has a name of its own"
        );
        Self(Arc::new(Inner {
            storage,
            clock,
            channels,
            people,
            projects,
            cron_monitors,
            rules,
            extension,
            jobs,
        }))
    }

    /// Creates an Organisation called `name`, with `owner` as its first Owner, in a transaction of its own (ADR 0017).
    /// Where the installation holds one Organisation, as [`Extension::organisations`] says, it is refused once there is
    /// one.
    pub async fn create_organisation(
        &self,
        name: &str,
        owner: Owner,
    ) -> Result<Created, CreateError> {
        let holds_many = self.0.extension.organisations().are_many();
        self.0
            .people
            .create_organisation(name, owner, holds_many)
            .await
    }

    /// Closes the Organisation with the id `organisation_id`, in a transaction of its own, without losing its data (ADR
    /// 0018). While it is closed, ingest refuses all that its DSNs are sent, Check-ins too, for an hour at a time, with
    /// the scope `organization` and the reason `organization_closed`. Nothing about it is sent: no Notification, also
    /// none of [`Change::notify`], no Invitation and no request to confirm an address, and no email to its Owners; what
    /// waits for its Channels is dropped. Its pages are shut to every Member, who see only that it is closed, with what
    /// [`Places::closed_organisation`](super::Places::closed_organisation) gives. Its Cron Monitors stop expecting runs.
    /// Its data is kept, and expires by age as ever, and a Project pending deletion is still purged when its time comes.
    ///
    /// Returns whether it was open until now. It stays closed until [`Core::open_organisation`], also over a restart.
    pub async fn close_organisation(&self, organisation_id: i64) -> Result<bool, Error> {
        let closing = Closing {
            cron_monitors: &self.0.cron_monitors,
            channels: &self.0.channels,
            people: &self.0.people,
        };
        let projects = &self.0.projects;
        projects.close_organisation(organisation_id, closing).await
    }

    /// Opens the Organisation with the id `organisation_id` again, in a transaction of its own. The same DSNs take data at
    /// once, though SDKs that were refused wait for up to an hour first. Its Projects are as they were: an Archived
    /// Project is still archived, and one pending deletion still is, with its time counted on. Each Cron Monitor waits for
    /// its next Check-in before it expects runs again. Nothing that happened while it was closed is sent. Returns whether
    /// it was closed until now.
    pub async fn open_organisation(&self, organisation_id: i64) -> Result<bool, Error> {
        let people = &self.0.people;
        self.0
            .projects
            .open_organisation(organisation_id, people)
            .await
    }

    /// The server's clock. Wait with it, never with another, so that tests can move it.
    pub fn clock(&self) -> &Clock {
        &self.0.clock
    }

    /// What was answered `200` for.
    pub fn usage(&self) -> Usage {
        Usage::new(self.0.storage.clone())
    }

    /// Runs `work` on the one writer, in one transaction on the main database, which it shares with whatever core function
    /// it calls through the [`Change`].
    ///
    /// If `work` returns `Ok`, all of it is safely on disk when this returns `Ok`. If it returns an error or panics,
    /// nothing is changed. Once queued, it runs even if the caller goes away. Everything else that writes waits for it,
    /// so anything slow is done before or after.
    pub async fn write<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Change<'_>) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        let (rules, now) = (self.0.rules, self.0.clock.now());
        let in_transaction = move |transaction: &Transaction<'_>| {
            let change = Change {
                transaction,
                now,
                notified: Cell::new(false),
            };
            let value = {
                let _enforced = Enforced::start(Some(rules));
                work(&change)?
            };
            Ok::<_, Error>((value, change.notified.get()))
        };
        let channels = self.0.channels.clone();
        let nudge = move |(_, notified): &(T, bool)| {
            if *notified {
                channels.nudge();
            }
        };
        let (value, _) = self.0.storage.write_then(in_transaction, nudge).await?;
        Ok(value)
    }

    /// Runs `work` on a read-only connection to the main database. All its queries see the database as it was at the
    /// first of them, whatever the writer does meanwhile.
    pub async fn read<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Reading<'_>) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        let rules = self.0.rules;
        let in_transaction = move |transaction: &Transaction<'_>| {
            let _enforced = Enforced::start(Some(rules));
            work(&Reading { transaction })
        };
        self.0.storage.read(in_transaction).await
    }

    /// Has the job called `name` run as soon as it can, also if it waits for something later. If it runs now, it runs
    /// again after that.
    pub fn wake(&self, name: &str) {
        match self.0.jobs.get(name) {
            Some(job) => job.notify_one(),
            None => tracing::error!(job = name, "the Extension has no such job to wake"),
        }
    }

    pub(crate) fn extension(&self) -> &Arc<dyn Extension> {
        &self.0.extension
    }

    pub(crate) fn job_waker(&self, name: &str) -> Arc<Notify> {
        self.0.jobs[name].clone()
    }

    /// Lets the Extension delete what it keeps about the Project with the id `project`, in the transaction that purges it.
    pub(crate) fn purge(
        &self,
        transaction: &Transaction<'_>,
        project: i64,
        now: Timestamp,
    ) -> Result<(), Error> {
        let change = Change {
            transaction,
            now,
            notified: Cell::new(false),
        };
        let _enforced = Enforced::start(Some(self.0.rules));
        self.0.extension.purge_project(&change, project)
    }
}

/// An Extension's SQL on its own tables, which nothing else can reach. An attempt on any other fails as it is prepared.
macro_rules! own_sql {
    () => {
        /// Runs one statement, and returns how many rows it changed.
        pub fn execute(&self, sql: &str, params: impl Params) -> Result<usize, Error> {
            Ok(self.transaction.execute(sql, params)?)
        }

        /// The first row of what one statement returns, as `row` reads it.
        pub fn query_row<T>(
            &self,
            sql: &str,
            params: impl Params,
            row: impl FnOnce(&Row<'_>) -> rusqlite::Result<T>,
        ) -> Result<T, Error> {
            Ok(self.transaction.query_row(sql, params, row)?)
        }

        /// One statement to run, as often as needed.
        pub fn prepare(&self, sql: &str) -> Result<Statement<'_>, Error> {
            Ok(self.transaction.prepare(sql)?)
        }
    };
}

/// An Extension's transaction on the writer, for [`Core::write`].
pub struct Change<'a> {
    transaction: &'a Transaction<'a>,
    now: Timestamp,
    /// Whether a Notification was put into the queue.
    notified: Cell<bool>,
}

impl Change<'_> {
    own_sql!();

    /// Sends `message` to every Channel of the Project with the id `project` that is on, once this transaction commits.
    /// It goes out as every Notification does: it waits in the same queue, and is sent at least once, in the same places,
    /// pauses and turns. Returns to how many Channels.
    ///
    /// Nothing is sent while the Operator has muted all Notifications, nor about a Project that is archived, pending
    /// deletion or gone, or whose Organisation is closed; that is not sent later either.
    pub fn notify(&self, project: i64, message: &Message) -> Result<usize, Error> {
        let queued = as_the_core(|| {
            crate::notifications::queue_message(self.transaction, project, message, self.now)
        })?;
        if queued > 0 {
            self.notified.set(true);
        }
        Ok(queued)
    }
}

/// An Extension's reading, for [`Core::read`].
pub struct Reading<'a> {
    transaction: &'a Transaction<'a>,
}

impl Reading<'_> {
    own_sql!();
}

/// What an Extension says to the Channels of a Project, in the Notification's body as a webhook receives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    /// One line, such as "80% of this month's Events are taken".
    pub title: String,
    /// What to know or do about it.
    pub text: String,
}
