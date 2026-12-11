//! The Members of the Organisation: who they are, and how their Roles change and how they go (ADR 0010).
//!
//! Whoever changes something here is looked up again in the same transaction. The Organisation always keeps an Owner, and
//! two Owners who act at the same moment must not both go by what was true before.

use std::collections::HashSet;

use rusqlite::{OptionalExtension, Transaction};

use super::{
    Member, Organisation, People, Role, User,
    account::{ProofError, Typed, Unproved},
    role,
    two_factor::turn_off,
};
use crate::storage;

/// Why a Member was not changed.
pub enum ManageError {
    /// The Role of whoever asked does not allow it.
    Forbidden,
    /// There is no such Member, or not any more.
    Gone,
    /// The Organisation would have no Owner.
    LastOwner,
    /// Nobody removes themselves or turns off their own 2FA like this. They do it on their Account, which asks for their
    /// password.
    Oneself,
    /// The User belongs to another Organisation too, which this one may not weaken their sign-in for (ADR 0017).
    ElsewhereToo,
    Storage(storage::Error),
}

/// Why a Member could not leave.
pub enum LeaveError {
    Unproved(Unproved),
    /// Someone has just removed them.
    Gone,
    /// The Organisation would have no Owner.
    LastOwner,
    Storage(storage::Error),
}
from_storage!(ManageError, LeaveError);

impl From<ProofError> for LeaveError {
    fn from(error: ProofError) -> Self {
        match error {
            ProofError::Unproved(why) => Self::Unproved(why),
            ProofError::Gone => Self::Gone,
            ProofError::Storage(error) => Self::Storage(error),
        }
    }
}

impl Role {
    /// Whether a Member with this Role has a say about those with the Role `other`: may invite them, change such an
    /// Invitation, give that Role to a Member and take it away, turn off their 2FA, and remove them.
    pub fn may_manage(self, other: Self) -> bool {
        match self {
            Self::Owner => true,
            Self::Admin => other < Self::Owner,
            Self::Contributor | Self::Viewer => false,
        }
    }
}

impl People {
    /// The Members of `organisation`, by their names.
    pub async fn members(
        &self,
        organisation: &Organisation,
    ) -> Result<Vec<Member>, storage::Error> {
        let organisation = organisation.clone();
        let list = move |transaction: &Transaction<'_>| {
            let mut query = transaction.prepare_cached(
                "SELECT members.id, users.name, users.email, members.role,
                    EXISTS (SELECT 1 FROM two_factor WHERE user_id = users.id), users.id
                FROM members JOIN users ON users.id = members.user_id
                WHERE members.organisation_id = ?1
                ORDER BY users.name COLLATE NOCASE, members.id",
            )?;
            let members = query.query_map([organisation.id], |row| {
                Ok(Member {
                    id: row.get(0)?,
                    user: User {
                        id: row.get(5)?,
                        name: row.get(1)?,
                        email: row.get(2)?,
                        uses_2fa: row.get(4)?,
                    },
                    organisation: organisation.clone(),
                    role: role(row, 3)?,
                })
            })?;
            Ok(members.collect::<Result<_, _>>()?)
        };
        self.storage.read(list).await
    }

    /// Those Members of `organisation`, by their ids, whose Users belong to another Organisation too, so that nobody there
    /// may turn off their 2FA.
    pub async fn elsewhere_too(
        &self,
        organisation: &Organisation,
    ) -> Result<HashSet<i64>, storage::Error> {
        let organisation = organisation.id;
        let list = move |transaction: &Transaction<'_>| {
            let mut query = transaction.prepare_cached(
                "SELECT members.id FROM members
                WHERE members.organisation_id = ?1 AND EXISTS (
                    SELECT 1 FROM members AS others
                    WHERE others.user_id = members.user_id AND others.organisation_id <> ?1
                )",
            )?;
            let ids = query.query_map([organisation], |row| row.get(0))?;
            Ok(ids.collect::<Result<_, _>>()?)
        };
        self.storage.read(list).await
    }

    /// Gives the Member with the id `member` another Role, also if it is `by`, who asked for it.
    pub async fn change_role(
        &self,
        by: &Member,
        member: i64,
        role: Role,
    ) -> Result<(), ManageError> {
        let asker = by.clone();
        let change = move |transaction: &Transaction<'_>| {
            let own = find(transaction, &asker.organisation, asker.id)?;
            let own = own.ok_or(ManageError::Forbidden)?.role;
            let found = find(transaction, &asker.organisation, member)?;
            let found = found.ok_or(ManageError::Gone)?;
            if !own.may_manage(found.role) || !own.may_manage(role) {
                return Err(ManageError::Forbidden);
            }
            if role != Role::Owner && found.is_last_owner(transaction, &asker.organisation)? {
                return Err(ManageError::LastOwner);
            }
            let sql = "UPDATE members SET role = ?2 WHERE id = ?1";
            transaction.execute(sql, (member, role.stored()))?;
            Ok(found)
        };
        let found = self.write(change).await?;
        let (email, from, to) = (found.email, found.role.stored(), role.stored());
        tracing::info!(email, from, to, by = by.user.email, "changed a Role");
        Ok(())
    }

    /// Removes the Member with the id `member`, as `by` asked for.
    pub async fn remove_member(&self, by: &Member, member: i64) -> Result<(), ManageError> {
        if member == by.id {
            return Err(ManageError::Oneself);
        }
        let keeps_users = self.holds_many();
        let asker = by.clone();
        let remove = move |transaction: &Transaction<'_>| {
            let own = find(transaction, &asker.organisation, asker.id)?;
            let own = own.ok_or(ManageError::Forbidden)?.role;
            let found = find(transaction, &asker.organisation, member)?;
            let found = found.ok_or(ManageError::Gone)?;
            if !own.may_manage(found.role) {
                return Err(ManageError::Forbidden);
            }
            if found.is_last_owner(transaction, &asker.organisation)? {
                return Err(ManageError::LastOwner);
            }
            found.delete(transaction, asker.organisation.id, keeps_users)?;
            Ok(found)
        };
        let found = self.write(remove).await?;
        let (email, role) = (found.email, found.role.stored());
        tracing::info!(email, role, by = by.user.email, "removed a Member");
        Ok(())
    }

    /// Turns off the 2FA of the Member with the id `member`, who may have lost their device, as `by` asked for. Where there
    /// are many Organisations, only if their User belongs to no other (ADR 0017): one Organisation must not weaken the
    /// sign-in that others rely on.
    pub async fn turn_off_2fa_of(&self, by: &Member, member: i64) -> Result<(), ManageError> {
        if member == by.id {
            return Err(ManageError::Oneself);
        }
        let asker = by.clone();
        let change = move |transaction: &Transaction<'_>| {
            let own = find(transaction, &asker.organisation, asker.id)?;
            let own = own.ok_or(ManageError::Forbidden)?.role;
            let found = find(transaction, &asker.organisation, member)?;
            let found = found.ok_or(ManageError::Gone)?;
            if !own.may_manage(found.role) {
                return Err(ManageError::Forbidden);
            }
            if found.is_elsewhere_too(transaction)? {
                return Err(ManageError::ElsewhereToo);
            }
            Ok(turn_off(transaction, found.user)?.then_some(found.email))
        };
        // It may have been off already.
        if let Some(email) = self.write(change).await? {
            tracing::info!(email, by = by.user.email, "turned off the 2FA of a Member");
        }
        Ok(())
    }

    /// Requires 2FA of every Member of the Organisation of `by`, an Owner, or no longer does.
    pub async fn require_2fa(&self, by: &Member, required: bool) -> Result<(), ManageError> {
        let asker = by.clone();
        let change = move |transaction: &Transaction<'_>| {
            let own = find(transaction, &asker.organisation, asker.id)?;
            if own.is_none_or(|own| own.role != Role::Owner) {
                return Err(ManageError::Forbidden);
            }
            let sql = "UPDATE organisations SET requires_2fa = ?2 WHERE id = ?1";
            transaction.execute(sql, (asker.organisation.id, required))?;
            Ok(())
        };
        self.write(change).await?;
        let by = &by.user.email;
        tracing::info!(by, required, "changed whether every Member needs 2FA");
        Ok(())
    }

    /// Whether `member` is the only Owner, who cannot leave.
    pub async fn is_last_owner(&self, member: &Member) -> Result<bool, storage::Error> {
        let member = member.clone();
        let ask = move |transaction: &Transaction<'_>| {
            let found = find(transaction, &member.organisation, member.id)?;
            Ok(match found {
                Some(found) => found.is_last_owner(transaction, &member.organisation)?,
                None => false,
            })
        };
        self.storage.read(ask).await
    }

    /// Lets `member` leave, if what they `typed` is right.
    pub async fn leave(&self, member: &Member, typed: Typed) -> Result<(), LeaveError> {
        let proof = self.prove_member(member, typed).await?;
        let organisation = member.organisation.clone();
        let keeps_users = self.holds_many();
        let leave = move |transaction: &Transaction<'_>| {
            let found = proof.holder(transaction)?;
            if found.is_last_owner(transaction, &organisation)? {
                return Err(LeaveError::LastOwner);
            }
            found.delete(transaction, organisation.id, keeps_users)?;
            Ok::<_, LeaveError>(found)
        };
        let found = self.write(leave).await?;
        let (email, role) = (found.email, found.role.stored());
        tracing::info!(email, role, "a Member left");
        Ok(())
    }
}

/// A Member, as they are in this transaction.
pub struct Found {
    member: i64,
    pub(super) user: i64,
    pub(super) email: String,
    role: Role,
}

pub(super) fn find(
    transaction: &Transaction<'_>,
    organisation: &Organisation,
    member: i64,
) -> rusqlite::Result<Option<Found>> {
    let found = transaction.query_row(
        "SELECT members.id, users.id, users.email, members.role
        FROM members JOIN users ON users.id = members.user_id
        WHERE members.id = ?1 AND members.organisation_id = ?2",
        (member, organisation.id),
        |row| {
            Ok(Found {
                member: row.get(0)?,
                user: row.get(1)?,
                email: row.get(2)?,
                role: role(row, 3)?,
            })
        },
    );
    found.optional()
}

impl Found {
    pub fn role(&self) -> Role {
        self.role
    }

    fn is_last_owner(
        &self,
        transaction: &Transaction<'_>,
        organisation: &Organisation,
    ) -> rusqlite::Result<bool> {
        if self.role != Role::Owner {
            return Ok(false);
        }
        let owners: i64 = transaction.query_row(
            "SELECT count(*) FROM members WHERE organisation_id = ?1 AND role = ?2",
            (organisation.id, Role::Owner.stored()),
            |row| row.get(0),
        )?;
        Ok(owners == 1)
    }

    /// Whether their User is a Member of another Organisation too.
    fn is_elsewhere_too(&self, transaction: &Transaction<'_>) -> rusqlite::Result<bool> {
        let sql = "SELECT EXISTS (SELECT 1 FROM members WHERE user_id = ?1 AND id <> ?2)";
        transaction.query_row(sql, (self.user, self.member), |row| row.get(0))
    }

    /// Deletes the Member. What they did keeps their id and the name that they had, so it needs no change. The Channels
    /// that email them send nothing from now on, what waits for them neither, and they say that they need a new recipient
    /// (ADR 0023). So does the confirmation of their address, if it was confirmed as another address of the Organisation.
    ///
    /// Unless `keeps_user`, their User goes too, and with that their sessions and their links to set a password. Where
    /// there are many Organisations it stays, even if it was their last one (ADR 0017): it is the sign-in for the others,
    /// and none may delete it.
    fn delete(
        &self,
        transaction: &Transaction<'_>,
        organisation: i64,
        keeps_user: bool,
    ) -> rusqlite::Result<()> {
        transaction.execute(
            "DELETE FROM notifications WHERE channel_id IN (SELECT id FROM channels WHERE recipient_member = ?1)",
            [self.member],
        )?;
        crate::notifications::recipients::end_with_membership(
            transaction,
            organisation,
            &self.email,
        )?;
        transaction.execute("DELETE FROM members WHERE id = ?1", [self.member])?;
        if !keeps_user {
            transaction.execute("DELETE FROM users WHERE id = ?1", [self.user])?;
        }
        Ok(())
    }
}
