//! What a User changes about themselves: their name and their password. Also how they prove with their password that
//! it is them, for whatever asks for that.

use rusqlite::Transaction;

use super::{
    LONGEST_PASSWORD, Member, People, Token,
    address_changes::end_address_changes,
    members::{Found, find},
    name_problem, password_problem,
};
use crate::storage;

/// Why something about oneself was not changed.
pub enum AccountError {
    /// What is wrong with the new name, password or address, in words for the person who typed it.
    Problem(&'static str),
    WrongPassword,
    /// Someone has just removed them.
    Gone,
    Storage(storage::Error),
}

/// Why someone has not proved that it is them.
pub(super) enum ProofError {
    WrongPassword,
    Gone,
    Storage(storage::Error),
}
from_storage!(AccountError, ProofError);

impl From<ProofError> for AccountError {
    fn from(error: ProofError) -> Self {
        match error {
            ProofError::WrongPassword => Self::WrongPassword,
            ProofError::Gone => Self::Gone,
            ProofError::Storage(error) => Self::Storage(error),
        }
    }
}

/// That a Member has just given their password. It counts only together with [`Proof::holder`], in the transaction
/// that makes the change: the password may have changed while it was being checked.
pub(super) struct Proof {
    member: Member,
    /// The hash that the password was checked against.
    checked: String,
}

impl Proof {
    /// The Member who gave it, as they are in this transaction.
    pub fn holder(&self, transaction: &Transaction<'_>) -> Result<Found, ProofError> {
        let found = find(transaction, &self.member.organisation, self.member.id)?;
        let found = found.ok_or(ProofError::Gone)?;
        if found.password_hash != self.checked {
            return Err(ProofError::WrongPassword);
        }
        Ok(found)
    }
}

impl People {
    /// Checks whether `password` is that of `member`.
    pub(super) async fn prove(
        &self,
        member: &Member,
        password: String,
    ) -> Result<Proof, ProofError> {
        if password.len() > LONGEST_PASSWORD {
            return Err(ProofError::WrongPassword);
        }
        let look_up = {
            let member = member.clone();
            move |transaction: &Transaction<'_>| {
                let found = find(transaction, &member.organisation, member.id)?;
                found.ok_or(ProofError::Gone)
            }
        };
        let checked = self.storage.read(look_up).await?.password_hash;
        let is_right = self.passwords.is_right(password, Some(checked.clone()));
        if !is_right.await {
            return Err(ProofError::WrongPassword);
        }
        let member = member.clone();
        Ok(Proof { member, checked })
    }

    /// Gives `member` the name `name`, from now on and on what they did before.
    pub async fn rename(&self, member: &Member, name: &str) -> Result<(), AccountError> {
        let name = name.trim().to_owned();
        if let Some(problem) = name_problem(&name) {
            return Err(AccountError::Problem(problem));
        }
        let member = member.clone();
        let change = move |transaction: &Transaction<'_>| {
            let found = find(transaction, &member.organisation, member.id)?;
            let found = found.ok_or(AccountError::Gone)?;
            let sql = "UPDATE users SET name = ?2 WHERE id = ?1";
            transaction.execute(sql, (found.user, name))?;
            Ok(())
        };
        self.storage.write(change).await
    }

    /// Gives `member` the password `new`, if `current` is theirs. It ends all their sessions and links, and signs them in
    /// again.
    ///
    /// `previous` is the browser's token until now, and the returned one takes its place.
    pub async fn change_password(
        &self,
        member: &Member,
        current: String,
        new: String,
        previous: &Token,
    ) -> Result<Token, AccountError> {
        if let Some(problem) = password_problem(&new) {
            return Err(AccountError::Problem(problem));
        }
        let proof = self.prove(member, current).await?;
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
