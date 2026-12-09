//! How a User comes to sign in with another email address (ADR 0010).
//!
//! They ask for it with their password, and a code if they use 2FA, and a link goes to the new address. It works once and for an hour, and only for
//! the User who asked, signed in: whoever reads the mail at an address that was mistyped must not be able to make it
//! theirs, and then reset the password. Opening the link changes nothing, because programs that check links open them too.
//!
//! Whoever asks is never told whether the address is another User's. Only the email says that, and it is sent either way.

use std::time::Duration;

use jiff::Timestamp;
use rusqlite::{OptionalExtension, Transaction};

use super::{
    AccountError, Member, People, Purpose, Token, Typed, email_problem, normal_email,
    sending::{BeingSent, Delivery},
};
use crate::storage::{self, timestamp};

const LASTS: Duration = Duration::from_secs(60 * 60);

/// How many a User can ask for in the time that one lasts. The emails can go to anyone, so without a limit a User could
/// fill a stranger's mailbox.
const MOST: i64 = 5;

/// A change that waits for its link to be opened.
pub struct AwaitedChange {
    pub email: String,
    pub delivery: Delivery,
    pub expires_at: Timestamp,
}

/// What a link that still works would do.
#[derive(Clone)]
pub struct AddressChange {
    user: i64,
    pub from: String,
    pub to: String,
    /// Whether another User has the new address, so that nothing can come of it.
    pub is_taken: bool,
}

pub enum MoveError {
    /// There is no such link, or not any more, or it is another User's.
    Ended,
    /// Another User has the address by now.
    Taken,
    Storage(storage::Error),
}
from_storage!(MoveError);

impl People {
    /// Makes a link for `member` to move to the address `email`, if what they `typed` is right. The one before stops working.
    pub async fn ask_to_move(
        &self,
        member: &Member,
        email: &str,
        typed: Typed,
    ) -> Result<(Token, BeingSent), AccountError> {
        let email = normal_email(email);
        if let Some(problem) = email_problem(&email) {
            return Err(AccountError::Problem(problem));
        }
        if email == member.user.email {
            return Err(AccountError::Problem("This is your address already."));
        }
        let proof = self.prove(member, typed).await?;
        let token = Token::random();
        // Before it is stored, so that nobody sees it as lost.
        let being_sent = self.under_way.add(&token);
        let now = self.clock.now();
        let create = {
            let token = token.stored_for_link();
            move |transaction: &Transaction<'_>| {
                let user = proof.holder(transaction)?.user;
                transaction.execute(
                    "DELETE FROM address_changes WHERE expires_at <= ?1",
                    [now.as_millisecond()],
                )?;
                let sql = "SELECT count(*) FROM address_changes WHERE user_id = ?1";
                let asked: i64 = transaction.query_row(sql, [user], |row| row.get(0))?;
                if asked >= MOST {
                    let problem = "You have asked for 5 links within an hour. Try again later.";
                    return Err(AccountError::Problem(problem));
                }
                end_address_changes(transaction, user)?;
                transaction.execute(
                    "INSERT INTO address_changes (token_hash, user_id, email, expires_at)
                    VALUES (?1, ?2, ?3, ?4)",
                    (token, user, email, (now + LASTS).as_millisecond()),
                )?;
                Ok(())
            }
        };
        self.storage.write(create).await?;
        let email = &member.user.email;
        tracing::info!(email, "made a link to change an email address");
        Ok((token, being_sent))
    }

    /// Notes that the mail server has taken the email with the link of `being_sent`.
    pub async fn address_change_was_sent(&self, being_sent: BeingSent) {
        let token = being_sent.token();
        let change = move |transaction: &Transaction<'_>| {
            let sql = "UPDATE address_changes SET delivery = 'sent' WHERE token_hash = ?1";
            Ok::<_, storage::Error>(transaction.execute(sql, [token]).map(drop)?)
        };
        if let Err(error) = self.storage.write(change).await {
            tracing::error!(%error, "a link to change an address was sent, but that was not stored");
        }
    }

    /// The change that `member` asked for, if its link still works.
    pub async fn awaited_address_change(
        &self,
        member: &Member,
    ) -> Result<Option<AwaitedChange>, storage::Error> {
        let member = member.id;
        let now = self.clock.now().as_millisecond();
        let under_way = self.under_way.now();
        let find = move |transaction: &Transaction<'_>| {
            let found = transaction.query_row(
                "SELECT email, delivery, token_hash, expires_at FROM address_changes
                WHERE user_id = (SELECT user_id FROM members WHERE id = ?1)
                    AND NOT has_ended AND expires_at > ?2",
                (member, now),
                |row| {
                    Ok(AwaitedChange {
                        email: row.get(0)?,
                        delivery: under_way.delivery(&row.get::<_, String>(1)?, &row.get(2)?),
                        expires_at: timestamp(3, row.get(3)?)?,
                    })
                },
            );
            Ok(found.optional()?)
        };
        self.storage.read(find).await
    }

    /// What the link with `token` would do, if it still works, and if it is that of `member` when one is given.
    pub async fn address_change(
        &self,
        token: &Token,
        member: Option<&Member>,
    ) -> Result<Option<AddressChange>, storage::Error> {
        let find = self.find_change(token, member);
        let find = move |transaction: &Transaction<'_>| Ok::<_, storage::Error>(find(transaction)?);
        self.storage.read(find).await
    }

    /// Uses up the link with `token`, which `member` asked for: from now on they sign in with the new address. An
    /// Invitation to it ends, and so do links to reset the password, which went to the old address.
    ///
    /// `tell` runs once that is stored, even if the one who asked has gone.
    pub async fn move_address(
        &self,
        token: &Token,
        member: &Member,
        tell: impl FnOnce(&AddressChange) + Send + 'static,
    ) -> Result<(), MoveError> {
        let find = self.find_change(token, Some(member));
        let change = move |transaction: &Transaction<'_>| {
            let change = find(transaction)?.ok_or(MoveError::Ended)?;
            if change.is_taken {
                return Err(MoveError::Taken);
            }
            let sql = "UPDATE users SET email = ?2 WHERE id = ?1";
            transaction.execute(sql, (change.user, &change.to))?;
            end_address_changes(transaction, change.user)?;
            transaction.execute(
                "DELETE FROM password_links WHERE user_id = ?1 AND purpose = ?2",
                (change.user, Purpose::Reset.stored()),
            )?;
            transaction.execute(
                "DELETE FROM invitations WHERE email = ?2 AND organisation_id IN (
                    SELECT organisation_id FROM members WHERE user_id = ?1
                )",
                (change.user, &change.to),
            )?;
            Ok(change)
        };
        let tell = |change: &AddressChange| {
            let AddressChange { from, to, .. } = change;
            tracing::info!(from, to, "a User changed their email address");
            tell(change);
        };
        self.storage.write_then(change, tell).await?;
        Ok(())
    }

    /// What finds the change with `token` as part of a read or a write, as [`People::address_change`] does.
    fn find_change(
        &self,
        token: &Token,
        member: Option<&Member>,
    ) -> impl FnOnce(&Transaction<'_>) -> rusqlite::Result<Option<AddressChange>> + Send + use<>
    {
        let token = token.stored_for_link();
        let now = self.clock.now().as_millisecond();
        let member = member.map(|member| member.id);
        move |transaction| {
            let found = transaction.query_row(
                "SELECT users.id, users.email, change.email,
                    EXISTS (SELECT 1 FROM users AS others WHERE others.email = change.email)
                FROM address_changes AS change
                JOIN users ON users.id = change.user_id
                WHERE change.token_hash = ?1 AND NOT change.has_ended AND change.expires_at > ?2
                    AND (?3 IS NULL
                        OR users.id = (SELECT user_id FROM members WHERE members.id = ?3))",
                (token, now, member),
                |row| {
                    Ok(AddressChange {
                        user: row.get(0)?,
                        from: row.get(1)?,
                        to: row.get(2)?,
                        is_taken: row.get(3)?,
                    })
                },
            );
            found.optional()
        }
    }
}

/// Ends whatever link a User has to change their address.
pub(super) fn end_address_changes(
    transaction: &Transaction<'_>,
    user: i64,
) -> rusqlite::Result<()> {
    let sql = "UPDATE address_changes SET has_ended = 1 WHERE user_id = ?1";
    transaction.execute(sql, [user]).map(drop)
}
