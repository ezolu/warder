//! What a User changes about themselves: their name and their password. Also how they prove that it is them, for whatever
//! asks for that: with their password, and with a code if they use 2FA.

use rusqlite::{OptionalExtension, Transaction};

use super::{
    LONGEST_PASSWORD, Member, People, Token, User,
    address_changes::end_address_changes,
    members::{Found, find},
    name_problem, password_problem,
    two_factor::TypedCode,
};
use crate::storage;

/// What is wrong with what someone typed to prove that it is them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unproved {
    WrongPassword,
    /// Also if they typed none.
    WrongCode,
    /// It was right, but each code works once.
    UsedCode,
    /// There were so many wrong ones that this was not even looked at.
    TooManyCodes,
}

/// What someone typed to prove that it is them.
pub struct Typed {
    pub password: String,
    /// From their app, or a recovery code. It only matters if they use 2FA.
    pub code: String,
}

/// Why something about oneself was not changed.
pub enum AccountError {
    /// What is wrong with the new name, password or address, in words for the person who typed it.
    Problem(&'static str),
    Unproved(Unproved),
    /// Someone has just removed them.
    Gone,
    Storage(storage::Error),
}

/// Why someone has not proved that it is them.
pub enum ProofError {
    Unproved(Unproved),
    Gone,
    Storage(storage::Error),
}
from_storage!(AccountError, ProofError);

impl From<ProofError> for AccountError {
    fn from(error: ProofError) -> Self {
        match error {
            ProofError::Unproved(why) => Self::Unproved(why),
            ProofError::Gone => Self::Gone,
            ProofError::Storage(error) => Self::Storage(error),
        }
    }
}

/// That a User has just given their password. It counts only together with [`Proof::holder`], in the transaction that
/// makes the change: the password may have changed while it was being checked, and a code is used up there.
pub struct Proof {
    user: User,
    /// The hash that the password was checked against.
    checked: String,
    code: TypedCode,
}

/// The same, given as a Member, for what is about their place in an Organisation.
pub struct MemberProof {
    member: Member,
    proof: Proof,
}

/// The User who gave a [`Proof`], as they are in the transaction.
pub struct Holder {
    pub(super) user: i64,
    pub(super) email: String,
}

impl Proof {
    /// The User who gave it, as they are in this transaction. Call it once, because a code works once.
    pub fn holder(&self, transaction: &Transaction<'_>) -> Result<Holder, ProofError> {
        let sql = "SELECT email, password_hash FROM users WHERE id = ?1";
        let found = transaction.query_row(sql, [self.user.id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        });
        let (email, password_hash) = found.optional()?.ok_or(ProofError::Gone)?;
        if password_hash != self.checked {
            return Err(ProofError::Unproved(Unproved::WrongPassword));
        }
        self.code.check(transaction, self.user.id)?;
        Ok(Holder {
            user: self.user.id,
            email,
        })
    }
}

impl MemberProof {
    /// Who gave it, as they were when they signed in.
    pub fn member(&self) -> &Member {
        &self.member
    }

    /// The Member who gave it, as they are in this transaction. Call it once, because a code works once.
    pub fn holder(&self, transaction: &Transaction<'_>) -> Result<Found, ProofError> {
        self.proof.holder(transaction)?;
        let found = find(transaction, &self.member.organisation, self.member.id)?;
        found.ok_or(ProofError::Gone)
    }
}

impl People {
    /// Checks whether the password is that of `user`. [`Proof::holder`] checks the code.
    pub async fn prove(
        &self,
        user: &User,
        Typed { password, code }: Typed,
    ) -> Result<Proof, ProofError> {
        if password.len() > LONGEST_PASSWORD {
            return Err(ProofError::Unproved(Unproved::WrongPassword));
        }
        let look_up = {
            let user = user.id;
            move |transaction: &Transaction<'_>| {
                let sql = "SELECT password_hash FROM users WHERE id = ?1";
                let found = transaction.query_row(sql, [user], |row| row.get::<_, String>(0));
                found.optional()?.ok_or(ProofError::Gone)
            }
        };
        let checked = self.storage.read(look_up).await?;
        let is_right = self.passwords.is_right(password, Some(checked.clone()));
        if !is_right.await {
            return Err(ProofError::Unproved(Unproved::WrongPassword));
        }
        Ok(Proof {
            user: user.clone(),
            checked,
            code: self.typed_code(&code),
        })
    }

    /// The same for `member`, for what is about their place in their Organisation. [`MemberProof::holder`] checks the code
    /// and that they are still a Member.
    pub async fn prove_member(
        &self,
        member: &Member,
        typed: Typed,
    ) -> Result<MemberProof, ProofError> {
        let proof = self.prove(&member.user, typed).await?;
        Ok(MemberProof {
            member: member.clone(),
            proof,
        })
    }

    /// Gives `user` the name `name`, from now on and on what they did before.
    pub async fn rename(&self, user: &User, name: &str) -> Result<(), AccountError> {
        let name = name.trim().to_owned();
        if let Some(problem) = name_problem(&name) {
            return Err(AccountError::Problem(problem));
        }
        let user = user.id;
        let change = move |transaction: &Transaction<'_>| {
            let sql = "UPDATE users SET name = ?2 WHERE id = ?1";
            if transaction.execute(sql, (user, name))? == 0 {
                return Err(AccountError::Gone);
            }
            Ok(())
        };
        self.storage.write(change).await
    }

    /// Whether `member` wants their Organisation's Notifications by email.
    pub async fn wants_notification_emails(&self, member: &Member) -> Result<bool, storage::Error> {
        let member = member.id;
        let read = move |transaction: &Transaction<'_>| {
            let sql = "SELECT notification_emails FROM members WHERE id = ?1";
            let found = transaction.query_row(sql, [member], |row| row.get(0));
            Ok(found.optional()?.unwrap_or_default())
        };
        self.storage.read(read).await
    }

    /// Lets `member` choose whether they get their Organisation's Notifications by email (ADR 0023). What waits for the
    /// Channels that email them is dropped when they turn them off. Emails about security are not Notifications.
    pub async fn choose_notification_emails(
        &self,
        member: &Member,
        wanted: bool,
    ) -> Result<(), AccountError> {
        let asker = member.clone();
        let change = move |transaction: &Transaction<'_>| {
            let found = find(transaction, &asker.organisation, asker.id)?;
            found.ok_or(AccountError::Gone)?;
            let sql = "UPDATE members SET notification_emails = ?2 WHERE id = ?1";
            transaction.execute(sql, (asker.id, wanted))?;
            if !wanted {
                transaction.execute(
                    "DELETE FROM notifications
                    WHERE channel_id IN (SELECT id FROM channels WHERE recipient_member = ?1)",
                    [asker.id],
                )?;
            }
            Ok::<_, AccountError>(())
        };
        self.write(change).await?;
        let email = &member.user.email;
        tracing::info!(
            email,
            wanted,
            "a Member chose whether to get Notifications by email"
        );
        Ok(())
    }

    /// Gives `user` the password `new`, if `current` is right. It ends all their sessions and links, and signs them in
    /// again.
    ///
    /// `previous` is the browser's token until now, and the returned one takes its place.
    pub async fn change_password(
        &self,
        user: &User,
        current: Typed,
        new: String,
        previous: &Token,
    ) -> Result<Token, AccountError> {
        if let Some(problem) = password_problem(&new) {
            return Err(AccountError::Problem(problem));
        }
        let proof = self.prove(user, current).await?;
        let password_hash = self.passwords.hash(new).await;
        let sign_in = self.sign_in_to(previous);
        let change = move |transaction: &Transaction<'_>| {
            let found = proof.holder(transaction)?;
            replace_password(transaction, found.user, &password_hash)?;
            Ok::<_, AccountError>((sign_in(transaction, found.user)?, found.email))
        };
        let (token, email) = self.write(change).await?;
        tracing::info!(email, "a User changed their password");
        Ok(token)
    }
}

/// Stores a User's new password, and ends whatever someone could have who knew the old one, or asked for a link: all
/// their sessions and links. Only for [`People::write`], because of the sessions.
pub(super) fn replace_password(
    transaction: &Transaction<'_>,
    user: i64,
    password_hash: &str,
) -> rusqlite::Result<()> {
    transaction.execute("DELETE FROM password_links WHERE user_id = ?1", [user])?;
    transaction.execute("DELETE FROM sessions WHERE user_id = ?1", [user])?;
    end_address_changes(transaction, user)?;
    let sql = "UPDATE users SET password_hash = ?2 WHERE id = ?1";
    transaction.execute(sql, (user, password_hash))?;
    Ok(())
}
