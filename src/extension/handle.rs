//! What the core hands an Extension to work with (ADR 0017): its tables in the main database, the core's functions that
//! take part in the same transaction, the counts of what was taken, and its jobs.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    future::Future,
    sync::Arc,
};

use jiff::Timestamp;
use rusqlite::{Params, Row, Statement, Transaction};
use tokio::sync::Notify;

use super::{
    Extension, User,
    people::{
        self, AcceptError, Browser, CreatedUser, FoundOrganisation, Membership, Operator, SignIn,
        core_reads,
    },
    tables::{Enforced, Rules, as_the_core},
};
use crate::{
    Clock, Usage,
    cron_monitors::CronMonitors,
    keeping::Keeping,
    links::Links,
    mailer::{Email, Mailer, Of},
    notifications::Channels,
    people::{self as core_people, CreateError, Created, JoinError, NewUser, Owner, People},
    projects::{Projects, Turned},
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
    keeping: Keeping,
    links: Links,
    mailer: Mailer,
    rules: Rules,
    extension: Arc<dyn Extension>,
    /// Each job's, by its name.
    jobs: HashMap<&'static str, Arc<Notify>>,
}

impl Core {
    pub(crate) fn new(
        storage: Storage,
        clock: Clock,
        people: People,
        (projects, cron_monitors, keeping): (Projects, CronMonitors, Keeping),
        (channels, links, mailer): (Channels, Links, Mailer),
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
            keeping,
            links,
            mailer,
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

    /// Closes the Organisation with the id `organisation_id`, in a transaction of its own, as [`Change::close_organisation`]
    /// does in the Extension's, without losing its data (ADR 0018). While it is closed, ingest refuses all that its DSNs are sent, Check-ins too, for an hour at a time, with
    /// the scope `organization` and the reason `organization_closed`. Nothing about it is sent: no Notification, also
    /// none of [`Change::notify`], no Invitation and no request to confirm an address, and no email to its Owners; what
    /// waits for its Channels is dropped. Its pages are shut to every Member, who see only that it is closed, with what
    /// [`Places::closed_organisation`](super::Places::closed_organisation) gives. Its Cron Monitors stop expecting runs.
    /// Its data is kept, and expires by age as ever, and a Project pending deletion is still purged when its time comes.
    ///
    /// Returns whether it was open until now. It stays closed until [`Core::open_organisation`], also over a restart.
    pub async fn close_organisation(&self, organisation_id: i64) -> Result<bool, Error> {
        self.write(move |change| change.close_organisation(organisation_id))
            .await
    }

    /// Opens the Organisation with the id `organisation_id` again, in a transaction of its own, as
    /// [`Change::open_organisation`] does in the Extension's. The same DSNs take data at
    /// once, though SDKs that were refused wait for up to an hour first. Its Projects are as they were: an Archived
    /// Project is still archived, and one pending deletion still is, with its time counted on. Each Cron Monitor waits for
    /// its next Check-in before it expects runs again. Nothing that happened while it was closed is sent. Returns whether
    /// it was closed until now.
    pub async fn open_organisation(&self, organisation_id: i64) -> Result<bool, Error> {
        self.write(move |change| change.open_organisation(organisation_id))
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

    /// Checks the details of a User that is to be created with [`Change::create_user`], and hashes the password, which
    /// takes a while: do it before the transaction, never in it. The name has 1 to 100 characters, the email address is
    /// one, and the password has at least 12 characters.
    pub async fn new_user(
        &self,
        name: &str,
        email: &str,
        password: String,
    ) -> Result<NewUser, CreateError> {
        self.0.people.new_user(name, email, password).await
    }

    /// Runs `work` on the one writer, in one transaction on the main database, which it shares with whatever core function
    /// it calls through the [`Change`].
    ///
    /// If `work` returns `Ok`, all of it is safely on disk when this returns `Ok`. If it returns an error or panics,
    /// nothing is changed. Once queued, it runs even if the caller goes away. Everything else that writes waits for it,
    /// so anything slow is done before or after.
    pub async fn write<T, E>(
        &self,
        work: impl FnOnce(&Change<'_>) -> Result<T, E> + Send + 'static,
    ) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<Error> + Send + 'static,
    {
        let (rules, now) = (self.0.rules, self.0.clock.now());
        let holds_many = self.0.extension.organisations().are_many();
        let can_email = self.can_email();
        let extension = self.0.extension.clone();
        let (projects, cron_monitors) = (self.0.projects.clone(), self.0.cron_monitors.clone());
        let in_transaction = move |transaction: &Transaction<'_>| {
            let change = Change {
                transaction,
                now,
                extension: extension.as_ref(),
                projects: &projects,
                cron_monitors: &cron_monitors,
                holds_many,
                can_email,
                after: AfterCommit::default(),
            };
            let value = {
                let _enforced = Enforced::start(Some(rules));
                work(&change)?
            };
            Ok::<_, E>((value, change.after))
        };
        let core = self.clone();
        let follow = move |(_, after): &(T, AfterCommit)| core.follow(after);
        let (value, ..) = self.0.storage.write_then(in_transaction, follow).await?;
        Ok(value)
    }

    /// Tells those in memory what a [`Change`] did, once it has committed.
    pub(crate) fn follow(&self, after: &AfterCommit) {
        for turned in after.turned.borrow().iter() {
            let inner = &self.0;
            inner
                .projects
                .follow_turn(turned, &inner.cron_monitors, &inner.channels);
        }
        if after.notified.get() {
            self.0.channels.nudge();
        }
        if after.people_changed.get() {
            self.0.people.may_have_changed();
        }
        if after.emailed.get() {
            self.0.mailer.kept();
        }
        for organisation in after.limits_changed.borrow().iter() {
            self.0.keeping.limits_changed(*organisation);
        }
    }

    /// Runs `work` on a read-only connection to the main database. All its queries see the database as it was at the
    /// first of them, whatever the writer does meanwhile.
    pub async fn read<T, E>(
        &self,
        work: impl FnOnce(&Reading<'_>) -> Result<T, E> + Send + 'static,
    ) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<Error> + Send + 'static,
    {
        let (rules, now) = (self.0.rules, self.0.clock.now());
        let in_transaction = move |transaction: &Transaction<'_>| {
            let _enforced = Enforced::start(Some(rules));
            work(&Reading { transaction, now })
        };
        self.0.storage.read(in_transaction).await
    }

    /// Whether email is on: whether the installation has a mail server, through which [`Core::send_email`] sends. An
    /// Operator can set one or turn email off while the server runs, so ask each time, and never keep the answer.
    pub fn can_email(&self) -> bool {
        self.0.mailer.is_on()
    }

    /// Sends the email that `writing` returns, if it returns one, through the installation's mail server, as the core
    /// sends its own that are not Notifications: one at a time, with 10 seconds for each, and an email that fails is
    /// logged and not sent again. It returns at once, before anything is sent, so a mail server that fails or hangs
    /// holds up no page; `writing` runs when it is the email's turn. So do there whatever must not show in how long a page
    /// takes, such as whether an address has a User. It must not wait for anything outside Warder.
    ///
    /// Say whom it is about with `of`: one of an Organisation is not sent if that is closed when it is its turn, and
    /// `writing` does not run then. Build its links with [`Core::email_link_in`] and [`Core::email_link_of_installation`],
    /// each on a line of its own, in plain text. Returns `false`, and sends nothing, while email is off. If an Operator
    /// turns it off before the email's turn, the email is dropped, and `writing` does not run.
    pub fn send_email(
        &self,
        of: Of,
        writing: impl Future<Output = Option<Email>> + Send + 'static,
    ) -> bool {
        match self.0.mailer.on() {
            Some(mailer) => {
                mailer.send(of, writing);
                true
            }
            None => false,
        }
    }

    /// A link for an email to `address` in `organisation`, such as `/projects`, which shows or changes that
    /// Organisation's data: with the scheme and the host in front, and, where there are many Organisations, its
    /// `/o/<id>` (ADR 0019). `address` starts with `/`.
    pub fn email_link_in(&self, organisation: &FoundOrganisation, address: &str) -> String {
        assert!(address.starts_with('/'), "an address starts with /");
        let links = &self.0.links;
        links.with_origin(&links.in_organisation_at(&organisation.public_id, address))
    }

    /// A link for an email to `address`, which is outside any Organisation, such as `/sign-in`: with the scheme and the
    /// host in front. `address` starts with `/`.
    pub fn email_link_of_installation(&self, address: &str) -> String {
        assert!(address.starts_with('/'), "an address starts with /");
        let links = &self.0.links;
        links.with_origin(&links.of_installation(address))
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
    /// Returns what to [`Core::follow`] once that commits.
    pub(crate) fn purge(
        &self,
        transaction: &Transaction<'_>,
        project: i64,
        now: Timestamp,
    ) -> Result<AfterCommit, Error> {
        let change = Change {
            transaction,
            now,
            extension: self.0.extension.as_ref(),
            projects: &self.0.projects,
            cron_monitors: &self.0.cron_monitors,
            holds_many: self.0.extension.organisations().are_many(),
            can_email: self.can_email(),
            after: AfterCommit::default(),
        };
        let _enforced = Enforced::start(Some(self.0.rules));
        self.0.extension.purge_project(&change, project)?;
        Ok(change.after)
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
    extension: &'a dyn Extension,
    projects: &'a Projects,
    cron_monitors: &'a CronMonitors,
    holds_many: bool,
    /// Whether email is on.
    can_email: bool,
    after: AfterCommit,
}

/// What a [`Change`] did that others have to be told of once it commits.
#[derive(Default)]
pub(crate) struct AfterCommit {
    /// The Organisations that were closed or opened, in that order.
    turned: RefCell<Vec<Turned>>,
    /// Whether a Notification was put into the queue.
    notified: Cell<bool>,
    /// Whether a Member, a session or someone's 2FA may have changed, for [`People::changes`].
    people_changed: Cell<bool>,
    /// Whether an email was kept to be sent.
    emailed: Cell<bool>,
    /// The Organisations whose limits the Extension now answers otherwise.
    limits_changed: RefCell<Vec<i64>>,
}

impl Change<'_> {
    own_sql!();

    core_reads!();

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
            self.after.notified.set(true);
        }
        Ok(queued)
    }

    /// Sends `email`, `of` someone, through the installation's mail server once this transaction commits, and only then.
    ///
    /// **Never put in it a link that lets someone in**, such as one to sign up or to set a password: it is stored on
    /// disk as it is, and in every backup taken while it waits. Send those with [`Core::send_email`], whose emails wait
    /// only in memory.
    ///
    /// It is kept on disk with the rest of this transaction until the mail server has taken it, so it is sent once, also
    /// over a restart or a crash, unless the crash came in the moment after the mail server took it.
    ///
    /// They go out one at a time, in the order in which they were kept, and each waits its turn behind every email of the
    /// core's own, such as a link to set a new password, so that however many an Extension sends, they hold those up by
    /// one email at most. Each has 10 seconds. One that the mail server does not take is tried again later, each time
    /// after twice as long, from a minute to an hour, and dropped after 30 tries, which take more than a day; after each
    /// such try, the next one waits a minute, so that a mail server that is down is not asked again and again. One `of`
    /// an Organisation that is closed when it is its turn is dropped unsent, and so is one whose recipient, or the email
    /// itself, the mail server refuses for good, without holding up the next.
    ///
    /// Returns `false`, and keeps nothing, while email is off. Those kept before it was turned off wait on disk, and go
    /// out once there is a mail server again, however old. Once an Operator changes the mail server, those that wait for
    /// their next try go at once.
    pub fn send_email(&self, of: Of, email: Email) -> Result<bool, Error> {
        if !self.can_email {
            return Ok(false);
        }
        as_the_core(|| crate::mailer::keep(self.transaction, of, &email, self.now))?;
        self.after.emailed.set(true);
        Ok(true)
    }

    /// Closes the Organisation with the id `organisation`, in this transaction, without losing its data (ADR 0018), as
    /// [`Core::close_organisation`] says. What the Extension writes of why in the same transaction is kept with it: if the
    /// transaction rolls back, the Organisation stays open, and nothing of the closing happens. Once it commits, ingest
    /// refuses its data, and the tests of its Channels and whatever its Members have open end.
    ///
    /// Returns whether it was open until now, in this transaction.
    pub fn close_organisation(&self, organisation: i64) -> Result<bool, Error> {
        let turned = as_the_core(|| {
            let projects = self.projects;
            projects.close_organisation_in(self.transaction, organisation, self.cron_monitors)
        })?;
        Ok(self.turned(turned))
    }

    /// Opens the Organisation with the id `organisation` again, in this transaction, as [`Core::open_organisation`] says.
    /// If the transaction rolls back, it stays closed. Returns whether it was closed until now, in this transaction.
    pub fn open_organisation(&self, organisation: i64) -> Result<bool, Error> {
        let turned =
            as_the_core(|| Projects::open_organisation_in(self.transaction, organisation))?;
        Ok(self.turned(turned))
    }

    /// Says that [`Extension::limits`] now answers otherwise for the Organisation with the id `organisation`, because of
    /// what this transaction changes, at a moment that no [`Limits::valid_until`](super::Limits::valid_until) of the last
    /// answer could say, such as when someone changes what it keeps. Once this transaction commits, and only then, expiry
    /// forgets the last answer and runs at once: it asks the Extension again, deletes what is older than the new
    /// periods, and runs again at the `valid_until` of the new answer, also on an installation that is idle. Invitations
    /// and the recipients of email Channels ask at each one anyway, so they need nothing.
    pub fn limits_changed(&self, organisation: i64) {
        self.after.limits_changed.borrow_mut().push(organisation);
    }

    /// Keeps `turned`, if anything was, to follow once this transaction commits. Returns whether anything was.
    fn turned(&self, turned: Option<Turned>) -> bool {
        let Some(turned) = turned else {
            return false;
        };
        self.after.turned.borrow_mut().push(turned);
        self.after.people_changed.set(true);
        true
    }

    /// Creates the User `new`, made with [`Core::new_user`], unless a User has that email address already. The core takes
    /// the address as the User's own from then on, with which they sign in, reset their password and are invited: so
    /// prove first that whoever gave it reads it, such as with a link that you email there.
    pub fn create_user(&self, new: NewUser) -> Result<CreatedUser<'_>, CreateError> {
        let created = people::told(|| {
            let id = core_people::create_user(self.transaction, &new, self.now)?;
            Ok::<_, CreateError>(CreatedUser::new(id))
        })?;
        tracing::info!(email = new.email(), "the Extension created a User");
        Ok(created)
    }

    /// Creates an Organisation called `name`, with the User with the id `owner` as its first Owner: one created in this
    /// transaction, or one who has other Organisations. Where the installation holds one Organisation, as
    /// [`super::Extension::organisations`] says, it is refused once there is one.
    pub fn create_organisation(&self, name: &str, owner: i64) -> Result<Created, CreateError> {
        let name = core_people::checked_name(name)?;
        let created = people::told(|| {
            core_people::create_organisation(
                self.transaction,
                &name,
                owner,
                self.now,
                self.holds_many,
            )
        })?;
        self.after.people_changed.set(true);
        tracing::info!(
            organisation = created.organisation_id,
            "the Extension created an Organisation"
        );
        Ok(created)
    }

    /// Signs `user`, whom this transaction created, in, in `browser`. It ends whatever session the browser had. Give the
    /// returned [`SignIn`] to [`super::Reply::signing_in`]; the session starts once this transaction commits.
    pub fn sign_in(&self, user: CreatedUser<'_>, browser: &Browser) -> Result<SignIn, Error> {
        let sign_in = people::told(|| {
            let token = core_people::start_session(self.transaction, user.id, &browser.0, self.now);
            Ok::<_, Error>(SignIn(token?))
        })?;
        self.after.people_changed.set(true);
        Ok(sign_in)
    }

    /// Accepts the Invitation with the id `invitation` for the User with the id `user`, whose email address it was made
    /// for: they become a Member with its Role, as if they had followed its link, signed in and joined. Anyone else is
    /// refused with [`AcceptError::OtherUser`], and nothing changes, as is an Invitation that was used, revoked or has
    /// expired. Returns where they joined.
    pub fn accept_invitation(&self, invitation: i64, user: i64) -> Result<Membership, AcceptError> {
        let which = core_people::Which::Id(invitation);
        let membership = people::told(|| {
            let accepted = core_people::accept(self.transaction, which, user, self.now);
            let (offer, joined) = accepted.map_err(|error| match error {
                JoinError::Storage(error) => AcceptError::Storage(error),
                JoinError::OtherUser => AcceptError::OtherUser,
                _ => AcceptError::Ended,
            })?;
            let organisation = people::organisation_with_id(self.transaction, joined.id)?;
            let organisation = organisation.ok_or(rusqlite::Error::QueryReturnedNoRows);
            let (email, role) = (offer.email, offer.role.stored());
            tracing::info!(
                email,
                role,
                "a User joined through an Invitation that the Extension accepted"
            );
            Ok::<_, AcceptError>(Membership {
                organisation: organisation.map_err(Error::from)?,
                role: offer.role,
            })
        })?;
        self.after.people_changed.set(true);
        Ok(membership)
    }

    /// The User with the id `user` as an Operator, if they are one now, as they would be at a request of theirs: as
    /// [`Extension::is_operator`] says of one of their Organisations, and with 2FA if
    /// [`Extension::operators_use_two_factor`] says so. `None` for anyone else, and for a User who is gone.
    ///
    /// It is for a job, which has no request, and may run after a restart: keep [`Operator::user_id`] with what the
    /// Operator asked, and find them here again when it is to be done, so that it is done only if they are an Operator
    /// still.
    pub fn operator(&self, user: i64) -> Result<Option<Operator>, Error> {
        let memberships = people::told(|| people::organisations_of(self.transaction, user))?;
        let two_factor = people::told(|| people::two_factor_of(self.transaction, user))?;
        let is_one = memberships.iter().any(|membership| {
            let member = super::Member {
                user_id: user,
                organisation_id: membership.organisation.id,
                role: membership.role,
            };
            core_people::is_operator(self.extension, &member, two_factor.is_some())
        });
        Ok(is_one.then_some(Operator { user_id: user }))
    }

    /// Turns off the 2FA of the User with the id `user`, who may have lost their device, as the Operator `by` asked for,
    /// and ends their recovery codes. Returns whether they used it.
    ///
    /// Only an Operator can, who runs the installation (ADR 0018), as `warder recover` can (ADR 0011), whom a page request
    /// gives with [`super::Request::operator`] and a job with [`Change::operator`]: an Owner or Admin
    /// of one Organisation turns off only the 2FA of a User who belongs to no other, on the core's page of Members
    /// (ADR 0017). Nothing else changes: the User still signs in with their password, as before, and their sessions
    /// stay.
    pub fn turn_off_two_factor(&self, user: i64, by: &Operator) -> Result<bool, Error> {
        let turned_off =
            people::told(|| Ok::<_, Error>(core_people::turn_off(self.transaction, user)?))?;
        if turned_off {
            self.after.people_changed.set(true);
            let found = people::told(|| people::user_with_id(self.transaction, user))?;
            let email = found.map(|it| it.email);
            tracing::info!(
                email,
                by = by.user_id,
                "an Operator turned off the 2FA of a User"
            );
        }
        Ok(turned_off)
    }
}

/// An Extension's reading, for [`Core::read`].
pub struct Reading<'a> {
    transaction: &'a Transaction<'a>,
    now: Timestamp,
}

impl Reading<'_> {
    own_sql!();

    core_reads!();
}

/// What an Extension says to the Channels of a Project, in the Notification's body as a webhook receives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    /// One line, such as "80% of this month's Events are taken".
    pub title: String,
    /// What to know or do about it.
    pub text: String,
}
