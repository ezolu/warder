//! Links through which a User sets a new password, when they cannot sign in with the old one.
//!
//! A link works once and for an hour. Opening it changes nothing, because programs that check links
//! open them too. Setting the password uses it up.

use std::time::Duration;

use rusqlite::{OptionalExtension, Row, Transaction, types::Type};

use super::{
    Address, People, Role, Token, account::replace_password, normal_email, password_problem,
    two_factor::turn_off,
};
use crate::storage;

const LASTS: Duration = Duration::from_secs(60 * 60);

/// How many links that work a User can have from [`Purpose::Reset`]. Anyone can ask for one, so without a
/// limit anyone could fill a User's mailbox.
const MOST_RESETS: i64 = 5;

/// What a link was made for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    /// Someone who runs the server asked for it there (ADR 0011). It also turns off the User's 2FA, and makes
    /// them an Owner if their Organisation has none, unless there are many Organisations (ADR 0017).
    Recovery,
    /// Someone asked for it on the page to sign in, and it was emailed to the User. It changes the password
    /// and nothing else, so the User then signs in like anyone.
    Reset,
}

impl Purpose {
    const ALL: [Self; 2] = [Self::Recovery, Self::Reset];

    /// As the database and the log have it.
    pub(super) fn stored(self) -> &'static str {
        match self {
            Self::Recovery => "recovery",
            Self::Reset => "reset",
        }
    }
}

pub enum SetPasswordError {
    /// What is wrong with the password, in words for the person who typed it.
    Problem(&'static str),
    /// There is no such link, or not any more.
    LinkEnded,
    Storage(storage::Error),
}

impl From<storage::Error> for SetPasswordError {
    fn from(error: storage::Error) -> Self {
        Self::Storage(error)
    }
}

impl From<rusqlite::Error> for SetPasswordError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Storage(error.into())
    }
}

/// A link that still works, and whose it is.
pub struct PasswordLink {
    user: i64,
    pub email: String,
    pub purpose: Purpose,
    pub uses_2fa: bool,
}

impl People {
    /// Makes a link for the User with the address `email`, and returns its token; `None` if there is no
    /// such User, or if it is for a reset and they have enough of those.
    pub async fn create_password_link(
        &self,
        email: &str,
        purpose: Purpose,
    ) -> Result<Option<Token>, storage::Error> {
        let email = normal_email(email);
        let now = self.clock.now();
        let create = {
            let email = email.clone();
            move |transaction: &Transaction<'_>| {
                let sql = "SELECT id FROM users WHERE email = ?1";
                let user = transaction.query_row(sql, [&email], |row| row.get::<_, i64>(0));
                let Some(user) = user.optional()? else {
                    return Ok(None);
                };
                transaction.execute(
                    "DELETE FROM password_links WHERE expires_at <= ?1",
                    [now.as_millisecond()],
                )?;
                if purpose == Purpose::Reset {
                    let links: i64 = transaction.query_row(
                        "SELECT count(*) FROM password_links WHERE user_id = ?1 AND purpose = ?2",
                        (user, purpose.stored()),
                        |row| row.get(0),
                    )?;
                    if links >= MOST_RESETS {
                        tracing::warn!(
                            email,
                            "made no link, because the User has enough that work"
                        );
                        return Ok(None);
                    }
                }
                let token = Token::random();
                transaction.execute(
                    "INSERT INTO password_links (token_hash, user_id, purpose, expires_at)
                    VALUES (?1, ?2, ?3, ?4)",
                    (
                        token.stored_for_link(),
                        user,
                        purpose.stored(),
                        (now + LASTS).as_millisecond(),
                    ),
                )?;
                Ok::<_, storage::Error>(Some(token))
            }
        };
        let token = self.storage.write(create).await?;
        if token.is_some() {
            let purpose = purpose.stored();
            tracing::info!(email, purpose, "made a link to set a new password");
        }
        Ok(token)
    }

    /// The link with `token`, if it still works.
    pub async fn password_link(
        &self,
        token: &Token,
    ) -> Result<Option<PasswordLink>, storage::Error> {
        let find = self.find_link(token);
        let find = move |transaction: &Transaction<'_>| Ok::<_, storage::Error>(find(transaction)?);
        self.storage.read(find).await
    }

    /// Uses up the link with the token `link`: sets the User's password, ends all their sessions and
    /// other links, and does what else its [`Purpose`] says. One for [`Purpose::Recovery`] signs them in.
    ///
    /// `previous` is the browser's token until now. If one is returned, it takes its place.
    pub async fn set_password(
        &self,
        link: &Token,
        password: String,
        previous: &Token,
    ) -> Result<Option<Token>, SetPasswordError> {
        // Asked again below, where nobody can come in between. This saves hashing for nothing.
        if self.password_link(link).await?.is_none() {
            return Err(SetPasswordError::LinkEnded);
        }
        if let Some(problem) = password_problem(&password) {
            return Err(SetPasswordError::Problem(problem));
        }
        let password_hash = self.passwords.hash(password).await;
        let find = self.find_link(link);
        let sign_in = self.sign_in_to(previous);
        // Where there are many, the server's recovery restores a sign-in and never grants a Role (ADR 0017): whoever runs
        // it does not decide who owns an Organisation.
        let may_make_owner = !self.holds_many();
        let change = move |transaction: &Transaction<'_>| {
            let found = find(transaction)?.ok_or(SetPasswordError::LinkEnded)?;
            let user = found.user;
            replace_password(transaction, user, &password_hash)?;
            let (became_owner, token) = match found.purpose {
                Purpose::Recovery => {
                    turn_off(transaction, user)?;
                    let became_owner = may_make_owner && become_missing_owner(transaction, user)?;
                    (became_owner, Some(sign_in(transaction, user)?))
                }
                Purpose::Reset => (false, None),
            };
            Ok::<_, SetPasswordError>((token, found, became_owner))
        };
        let (token, found, became_owner) = self.write(change).await?;
        // Whoever guessed the old one made the User wait for nothing.
        self.wrong_passwords.forget(&Address::of(&found.email));
        let (email, purpose) = (found.email, found.purpose.stored());
        tracing::info!(
            email,
            purpose,
            became_owner,
            "set a new password through a link"
        );
        Ok(token)
    }

    /// What finds the link with `token`, if it still works, as part of a read or a write.
    fn find_link(
        &self,
        token: &Token,
    ) -> impl FnOnce(&Transaction<'_>) -> rusqlite::Result<Option<PasswordLink>> + Send + use<>
    {
        let token = token.stored_for_link();
        let now = self.clock.now().as_millisecond();
        move |transaction| {
            let found = transaction.query_row(
                "SELECT users.id, users.email, password_links.purpose,
                    EXISTS (SELECT 1 FROM two_factor WHERE user_id = users.id)
                FROM password_links
                JOIN users ON users.id = password_links.user_id
                WHERE password_links.token_hash = ?1 AND password_links.expires_at > ?2",
                (token, now),
                |row| {
                    Ok(PasswordLink {
                        user: row.get(0)?,
                        email: row.get(1)?,
                        purpose: purpose(row, 2)?,
                        uses_2fa: row.get(3)?,
                    })
                },
            );
            found.optional()
        }
    }
}

/// Makes the User an Owner if their Organisation has none, and returns whether it did. Every User has a
/// password, so an Owner can sign in as far as Warder can tell.
fn become_missing_owner(transaction: &Transaction<'_>, user: i64) -> rusqlite::Result<bool> {
    let changed = transaction.execute(
        "UPDATE members SET role = ?2
        WHERE user_id = ?1 AND NOT EXISTS (
            SELECT 1 FROM members AS others
            WHERE others.organisation_id = members.organisation_id AND others.role = ?2
        )",
        (user, Role::Owner.stored()),
    )?;
    Ok(changed > 0)
}

fn purpose(row: &Row<'_>, column: usize) -> rusqlite::Result<Purpose> {
    let stored: String = row.get(column)?;
    let mut all = Purpose::ALL.into_iter();
    all.find(|purpose| purpose.stored() == stored)
        .ok_or_else(|| {
            let error = format!("unknown purpose {stored}").into();
            rusqlite::Error::FromSqlConversionFailure(column, Type::Text, error)
        })
}
