//! The Members of the Organisation: who they are, and how their Roles change and how they go (ADR 0010).
//!
//! Whoever changes something here is looked up again in the same transaction. The Organisation always keeps an Owner, and
//! two Owners who act at the same moment must not both go by what was true before.

use rusqlite::{OptionalExtension, Transaction};

use super::{LONGEST_PASSWORD, Member, Organisation, People, Role, User, role};
use crate::storage;

/// Why a Member was not changed.
pub enum ManageError {
    /// The Role of whoever asked does not allow it.
    Forbidden,
    /// There is no such Member, or not any more.
    Gone,
    /// The Organisation would have no Owner.
    LastOwner,
    /// Nobody removes themselves. They leave, which asks for their password.
    Oneself,
    Storage(storage::Error),
}

/// Why a Member could not leave.
pub enum LeaveError {
    WrongPassword,
    /// The Organisation would have no Owner.
    LastOwner,
    Storage(storage::Error),
}
from_storage!(ManageError, LeaveError);

impl Role {
    /// Whether a Member with this Role has a say about those with the Role `other`: may invite them, change such an
    /// Invitation, give that Role to a Member and take it away, and remove them.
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
                "SELECT members.id, users.name, users.email, members.role
                FROM members JOIN users ON users.id = members.user_id
                WHERE members.organisation_id = ?1
                ORDER BY users.name COLLATE NOCASE, members.id",
            )?;
            let members = query.query_map([organisation.id], |row| {
                Ok(Member {
                    id: row.get(0)?,
                    user: User {
                        name: row.get(1)?,
                        email: row.get(2)?,
                    },
                    organisation: organisation.clone(),
                    role: role(row, 3)?,
                })
            })?;
            Ok(members.collect::<Result<_, _>>()?)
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
            found.delete(transaction)?;
            Ok(found)
        };
        let found = self.write(remove).await?;
        let (email, role) = (found.email, found.role.stored());
        tracing::info!(email, role, by = by.user.email, "removed a Member");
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

    /// Lets `member` leave, if `password` is theirs.
    pub async fn leave(&self, member: &Member, password: String) -> Result<(), LeaveError> {
        if password.len() > LONGEST_PASSWORD {
            return Err(LeaveError::WrongPassword);
        }
        let look_up = {
            let member = member.clone();
            move |transaction: &Transaction<'_>| {
                let found = find(transaction, &member.organisation, member.id)?;
                Ok::<_, storage::Error>(found.map(|found| found.password_hash))
            }
        };
        let Some(checked) = self.storage.read(look_up).await? else {
            // Someone has just removed them.
            return Ok(());
        };
        if !self
            .passwords
            .is_right(password, Some(checked.clone()))
            .await
        {
            return Err(LeaveError::WrongPassword);
        }
        let organisation = member.organisation.clone();
        let id = member.id;
        let leave = move |transaction: &Transaction<'_>| {
            let Some(found) = find(transaction, &organisation, id)? else {
                return Ok(None);
            };
            // It may have changed while it was being checked.
            if found.password_hash != checked {
                return Err(LeaveError::WrongPassword);
            }
            if found.is_last_owner(transaction, &organisation)? {
                return Err(LeaveError::LastOwner);
            }
            found.delete(transaction)?;
            Ok(Some(found))
        };
        if let Some(found) = self.write(leave).await? {
            let (email, role) = (found.email, found.role.stored());
            tracing::info!(email, role, "a Member left");
        }
        Ok(())
    }
}

/// A Member, as they are in this transaction.
struct Found {
    member: i64,
    user: i64,
    email: String,
    password_hash: String,
    role: Role,
}

fn find(
    transaction: &Transaction<'_>,
    organisation: &Organisation,
    member: i64,
) -> rusqlite::Result<Option<Found>> {
    let found = transaction.query_row(
        "SELECT members.id, users.id, users.email, users.password_hash, members.role
        FROM members JOIN users ON users.id = members.user_id
        WHERE members.id = ?1 AND members.organisation_id = ?2",
        (member, organisation.id),
        |row| {
            Ok(Found {
                member: row.get(0)?,
                user: row.get(1)?,
                email: row.get(2)?,
                password_hash: row.get(3)?,
                role: role(row, 4)?,
            })
        },
    );
    found.optional()
}

impl Found {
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

    /// Deletes the Member and their User, and with that their sessions and their links to set a password. What they did
    /// keeps their id and the name that they had, so it needs no change.
    fn delete(&self, transaction: &Transaction<'_>) -> rusqlite::Result<()> {
        transaction.execute("DELETE FROM members WHERE id = ?1", [self.member])?;
        transaction.execute("DELETE FROM users WHERE id = ?1", [self.user])?;
        Ok(())
    }
}
