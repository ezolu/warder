//! What an Extension that holds many Organisations does with Users, Organisations, Invitations and 2FA (ADR 0017),
//! through [`super::Change`] and [`super::Reading`], so that it takes part in the transaction of its own SQL.
//!
//! Each function answers with the types here, which hold names, addresses, Roles and times, and never anything that
//! Projects were sent: [`Told`] is what each may return, and Issues, Events and Logs have no way to be one.

use std::marker::PhantomData;

use jiff::Timestamp;
use rusqlite::{OptionalExtension, Row, Transaction};

use super::{Role, User, tables::as_the_core};
use crate::{
    people::{self, Token},
    storage::{Error, timestamp},
};

/// How many Users or Organisations a search finds at most.
pub const FOUND_AT_MOST: usize = 50;

/// An Organisation, as an Extension finds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundOrganisation {
    pub id: i64,
    /// Its id in the addresses of its pages, as `/o/<public_id>/` (ADR 0019).
    pub public_id: String,
    pub name: String,
    /// Whether it is closed (ADR 0018).
    pub is_closed: bool,
    pub created_at: Timestamp,
}

/// A User's place in an Organisation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Membership {
    pub organisation: FoundOrganisation,
    pub role: Role,
}

/// A Project, by its name, as an Extension shows it beside what it sent (see [`crate::Usage::hours`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    pub id: i64,
    pub name: String,
    pub state: ProjectState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectState {
    Active,
    /// It takes no data, and can only be read (ADR 0012).
    Archived,
    /// It is deleted, and purged once its time comes, unless an Owner restores it (ADR 0013).
    PendingDeletion,
}

/// An Invitation to a User's email address that can still be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenInvitation {
    pub id: i64,
    pub organisation: FoundOrganisation,
    pub role: Role,
    /// Who made it, by the name they have now, or had when they left.
    pub inviter: String,
    pub expires_at: Timestamp,
}

/// A User's 2FA.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TwoFactorUse {
    /// When they turned it on.
    pub since: Timestamp,
    /// When they last signed in with a code of it, from their app or a recovery code; `None` if they have not yet.
    pub signed_in_at: Option<Timestamp>,
}

/// A User who was created in this transaction, by [`super::Change::create_user`]. It cannot leave the transaction, so
/// only a User who was just created can be signed in with [`super::Change::sign_in`].
#[derive(Debug)]
pub struct CreatedUser<'c> {
    pub id: i64,
    of_change: PhantomData<&'c ()>,
}

impl CreatedUser<'_> {
    pub(super) fn new(id: i64) -> Self {
        Self {
            id,
            of_change: PhantomData,
        }
    }
}

/// The browser that a request came from, as [`super::Request::browser`] gives it, to sign in with
/// [`super::Change::sign_in`].
#[derive(Clone)]
pub struct Browser(pub(crate) Token);

/// A session that was started for a browser. [`super::Reply::signing_in`] gives it to the browser; until then, it opens
/// nothing.
pub struct SignIn(pub(crate) Token);

/// That an Operator asked (ADR 0018), as only [`super::Request::operator`] tells it at a request, and
/// [`super::Change::operator`] later, of a User who is one still.
#[derive(Clone, Copy, Debug)]
pub struct Operator {
    pub(crate) user_id: i64,
}

impl Operator {
    /// The id of their User, to keep with what they asked, so that [`super::Change::operator`] can find them again.
    pub fn user_id(&self) -> i64 {
        self.user_id
    }
}

/// Why an Invitation was not accepted.
#[derive(Debug, thiserror::Error)]
pub enum AcceptError {
    /// There is no such Invitation, or not any more: it was used, revoked or has expired.
    #[error("the Invitation was used, revoked or has expired")]
    Ended,
    /// It is to another email address than the User's.
    #[error("the Invitation is for another User")]
    OtherUser,
    #[error(transparent)]
    Storage(#[from] Error),
}

/// What the core's functions for an Extension about Users and Organisations may return. Only the types of this module
/// are one, with what holds them, so that none of these functions can return what Projects were sent, such as Issues,
/// Events or Logs. Nothing else can become one:
///
/// ```compile_fail
/// struct Event(String);
///
/// impl warder::extension::Told for Event {}
/// ```
pub trait Told: sealed::Sealed {}

mod sealed {
    pub trait Sealed {}
}

macro_rules! told {
    ($($told:ty),*) => {$(
        impl sealed::Sealed for $told {}
        impl Told for $told {}
    )*};
}

told!(
    bool,
    User,
    FoundOrganisation,
    Membership,
    Project,
    OpenInvitation,
    TwoFactorUse,
    SignIn,
    people::Created
);

impl sealed::Sealed for CreatedUser<'_> {}
impl Told for CreatedUser<'_> {}

impl<T: Told> sealed::Sealed for Option<T> {}
impl<T: Told> Told for Option<T> {}
impl<T: Told> sealed::Sealed for Vec<T> {}
impl<T: Told> Told for Vec<T> {}

/// Runs `work` as the core, in the middle of the Extension's transaction, for what it may be told.
pub(super) fn told<T: Told, E: From<Error>>(work: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
    as_the_core(work)
}

const USER: &str = "SELECT users.id, users.name, users.email FROM users";

fn user(row: &Row<'_>) -> rusqlite::Result<User> {
    Ok(User {
        id: row.get(0)?,
        name: row.get(1)?,
        email: row.get(2)?,
    })
}

/// What reads an Organisation with [`organisation`], from the column `at` on.
const ORGANISATION: &str = "organisations.id, organisations.public_id, organisations.name,
    organisations.closed_at IS NOT NULL, organisations.created_at";

fn organisation(row: &Row<'_>, at: usize) -> rusqlite::Result<FoundOrganisation> {
    Ok(FoundOrganisation {
        id: row.get(at)?,
        public_id: row.get(at + 1)?,
        name: row.get(at + 2)?,
        is_closed: row.get(at + 3)?,
        created_at: timestamp(at + 4, row.get(at + 4)?)?,
    })
}

/// `text` for `LIKE`, as a part of anything.
fn anywhere(text: &str) -> String {
    let escaped = text
        .trim()
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("%{escaped}%")
}

pub(super) fn user_with_id(transaction: &Transaction<'_>, id: i64) -> Result<Option<User>, Error> {
    let sql = format!("{USER} WHERE id = ?1");
    Ok(transaction.query_row(&sql, [id], user).optional()?)
}

pub(super) fn user_with_email(
    transaction: &Transaction<'_>,
    email: &str,
) -> Result<Option<User>, Error> {
    let sql = format!("{USER} WHERE email = ?1");
    let email = people::normal_email(email);
    Ok(transaction.query_row(&sql, [email], user).optional()?)
}

pub(super) fn find_users(transaction: &Transaction<'_>, text: &str) -> Result<Vec<User>, Error> {
    let sql = format!(
        "{USER} WHERE name LIKE ?1 ESCAPE '\\' OR email LIKE ?1 ESCAPE '\\' ORDER BY id LIMIT {FOUND_AT_MOST}"
    );
    let mut query = transaction.prepare(&sql)?;
    let found = query.query_map([anywhere(text)], user)?;
    Ok(found.collect::<Result<_, _>>()?)
}

pub(super) fn organisation_with_id(
    transaction: &Transaction<'_>,
    id: i64,
) -> Result<Option<FoundOrganisation>, Error> {
    let sql = format!("SELECT {ORGANISATION} FROM organisations WHERE id = ?1");
    let found = transaction.query_row(&sql, [id], |row| organisation(row, 0));
    Ok(found.optional()?)
}

pub(super) fn organisation_at(
    transaction: &Transaction<'_>,
    public_id: &str,
) -> Result<Option<FoundOrganisation>, Error> {
    let sql = format!("SELECT {ORGANISATION} FROM organisations WHERE public_id = ?1");
    let found = transaction.query_row(&sql, [public_id], |row| organisation(row, 0));
    Ok(found.optional()?)
}

pub(super) fn find_organisations(
    transaction: &Transaction<'_>,
    text: &str,
) -> Result<Vec<FoundOrganisation>, Error> {
    let sql = format!(
        "SELECT {ORGANISATION} FROM organisations WHERE name LIKE ?1 ESCAPE '\\' ORDER BY id LIMIT {FOUND_AT_MOST}"
    );
    let mut query = transaction.prepare(&sql)?;
    let found = query.query_map([anywhere(text)], |row| organisation(row, 0))?;
    Ok(found.collect::<Result<_, _>>()?)
}

pub(super) fn owners_of(
    transaction: &Transaction<'_>,
    organisation: i64,
) -> Result<Vec<User>, Error> {
    let sql = format!(
        "{USER} JOIN members ON members.user_id = users.id
        WHERE members.organisation_id = ?1 AND members.role = ?2
        ORDER BY members.id"
    );
    let mut query = transaction.prepare(&sql)?;
    let found = query.query_map((organisation, Role::Owner.stored()), user)?;
    Ok(found.collect::<Result<_, _>>()?)
}

pub(super) fn organisations_of(
    transaction: &Transaction<'_>,
    user: i64,
) -> Result<Vec<Membership>, Error> {
    let sql = format!(
        "SELECT members.role, {ORGANISATION} FROM members
        JOIN organisations ON organisations.id = members.organisation_id
        WHERE members.user_id = ?1
        ORDER BY members.id"
    );
    let mut query = transaction.prepare(&sql)?;
    let found = query.query_map([user], |row| {
        Ok(Membership {
            role: people::role(row, 0)?,
            organisation: organisation(row, 1)?,
        })
    })?;
    Ok(found.collect::<Result<_, _>>()?)
}

pub(super) fn projects_of(
    transaction: &Transaction<'_>,
    organisation: i64,
) -> Result<Vec<Project>, Error> {
    let mut query = transaction.prepare(
        "SELECT id, name, archived_at IS NOT NULL, deleted_at IS NOT NULL FROM projects
        WHERE organisation_id = ?1
        ORDER BY id",
    )?;
    let found = query.query_map([organisation], |row| {
        let state = match (row.get(2)?, row.get(3)?) {
            (_, true) => ProjectState::PendingDeletion,
            (true, false) => ProjectState::Archived,
            (false, false) => ProjectState::Active,
        };
        Ok(Project {
            id: row.get(0)?,
            name: row.get(1)?,
            state,
        })
    })?;
    Ok(found.collect::<Result<_, _>>()?)
}

pub(super) fn invitations_to(
    transaction: &Transaction<'_>,
    user: i64,
    now: Timestamp,
) -> Result<Vec<OpenInvitation>, Error> {
    let offers = people::offers_to(transaction, user, now)?;
    let invitations = offers.into_iter().map(|offer| {
        let organisation = organisation_with_id(transaction, offer.organisation_id)?;
        let organisation = organisation.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
        Ok(OpenInvitation {
            id: offer.invitation,
            organisation,
            role: offer.role,
            inviter: offer.inviter,
            expires_at: offer.expires_at,
        })
    });
    invitations.collect()
}

pub(super) fn two_factor_of(
    transaction: &Transaction<'_>,
    user: i64,
) -> Result<Option<TwoFactorUse>, Error> {
    let sql = "SELECT since, signed_in_at FROM two_factor WHERE user_id = ?1";
    let found = transaction.query_row(sql, [user], |row| {
        let signed_in_at: Option<i64> = row.get(1)?;
        Ok(TwoFactorUse {
            since: timestamp(0, row.get(0)?)?,
            signed_in_at: signed_in_at.map(|at| timestamp(1, at)).transpose()?,
        })
    });
    Ok(found.optional()?)
}

/// The functions that read, which [`super::Change`] and [`super::Reading`] both have.
macro_rules! core_reads {
    () => {
        /// The User with the id `id`, if there is one.
        pub fn user(&self, id: i64) -> Result<Option<User>, Error> {
            people::told(|| people::user_with_id(self.transaction, id))
        }

        /// The User who signs in with `email`, however it is written, if there is one. That is how to see whether an
        /// address has a User. Do not let anyone who asks learn it from a page, as Warder's own pages never do.
        pub fn user_with_email(&self, email: &str) -> Result<Option<User>, Error> {
            people::told(|| people::user_with_email(self.transaction, email))
        }

        /// The Users whose name or email address has `text` in it, ignoring the case of ASCII letters: the first
        /// [`people::FOUND_AT_MOST`] of them, the oldest first.
        pub fn find_users(&self, text: &str) -> Result<Vec<User>, Error> {
            people::told(|| people::find_users(self.transaction, text))
        }

        /// The Organisation with the id `id`, if there is one.
        pub fn organisation(&self, id: i64) -> Result<Option<people::FoundOrganisation>, Error> {
            people::told(|| people::organisation_with_id(self.transaction, id))
        }

        /// The Organisation whose pages are at `/o/<public_id>/`, if there is one.
        pub fn organisation_at(
            &self,
            public_id: &str,
        ) -> Result<Option<people::FoundOrganisation>, Error> {
            people::told(|| people::organisation_at(self.transaction, public_id))
        }

        /// The Organisations whose name has `text` in it, ignoring the case of ASCII letters: the first
        /// [`people::FOUND_AT_MOST`] of them, the oldest first.
        pub fn find_organisations(
            &self,
            text: &str,
        ) -> Result<Vec<people::FoundOrganisation>, Error> {
            people::told(|| people::find_organisations(self.transaction, text))
        }

        /// The Owners of the Organisation with the id `organisation`, in the order in which they joined.
        pub fn owners_of(&self, organisation: i64) -> Result<Vec<User>, Error> {
            people::told(|| people::owners_of(self.transaction, organisation))
        }

        /// The Organisations of the User with the id `user`, with their Role in each, in the order in which they joined.
        pub fn organisations_of(&self, user: i64) -> Result<Vec<people::Membership>, Error> {
            people::told(|| people::organisations_of(self.transaction, user))
        }

        /// The Projects of the Organisation with the id `organisation` that are not purged, by id and name, the oldest
        /// first: those that are archived or pending deletion too, as what they sent is counted all the same.
        pub fn projects_of(&self, organisation: i64) -> Result<Vec<people::Project>, Error> {
            people::told(|| people::projects_of(self.transaction, organisation))
        }

        /// The Invitations to the email address of the User with the id `user` that can still be used, to Organisations of
        /// which they are no Member, the one that expires first first. [`super::Change::accept_invitation`] accepts
        /// one for them.
        pub fn invitations_to(&self, user: i64) -> Result<Vec<people::OpenInvitation>, Error> {
            people::told(|| people::invitations_to(self.transaction, user, self.now))
        }

        /// The 2FA of the User with the id `user`, if they use it.
        pub fn two_factor_of(&self, user: i64) -> Result<Option<people::TwoFactorUse>, Error> {
            people::told(|| people::two_factor_of(self.transaction, user))
        }
    };
}

pub(super) use core_reads;
