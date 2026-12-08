//! Invitations: offers to one email address to join the Organisation with a Role (ADR 0010).
//!
//! The link of one works once and for 7 days. Opening it changes nothing, because programs that check links open them
//! too. Joining uses it up. An Invitation that has expired is as good as gone, and is deleted with the next one made.

use std::{
    collections::HashSet,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use jiff::Timestamp;
use rusqlite::{OptionalExtension, Transaction};
use tokio::sync::oneshot;

use super::{
    Member, Organisation, People, Role, Token, User, email_problem, name_problem, normal_email,
    password_problem, role,
};
use crate::storage::{self, timestamp};

const LASTS: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// An Invitation that can still be used.
pub struct Invitation {
    pub id: i64,
    pub email: String,
    pub role: Role,
    /// Who made it, by the name they have now, or had when they left.
    pub inviter: String,
    pub delivery: Delivery,
    pub expires_at: Timestamp,
}

/// What became of the link of an Invitation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// Whoever made it was shown the link, to pass it on.
    Shown,
    /// Its email waits for its turn, or for the mail server.
    UnderWay,
    /// The mail server has taken the email.
    Sent,
    /// There was an email to send, and it was not sent. Nothing sends it again by itself.
    Failed,
}

/// How the link is to reach the person.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Way {
    /// Whoever makes the Invitation passes it on.
    ByHand,
    ByEmail,
}

/// An Invitation with a new link, which nobody has yet.
pub struct Invited {
    pub id: i64,
    pub email: String,
    pub token: Token,
    /// For [`Way::ByEmail`].
    pub being_sent: Option<BeingSent>,
}

pub enum InviteError {
    /// What is wrong with the address, in words for the person who typed it.
    Problem(&'static str),
    /// Only an Owner may do that.
    Forbidden,
    /// It was used or revoked, or has expired.
    Gone,
    Storage(storage::Error),
}

/// What someone sees who opens the link.
pub struct Offer {
    invitation: i64,
    organisation_id: i64,
    pub organisation: String,
    pub email: String,
    pub role: Role,
    pub inviter: String,
    pub expires_at: Timestamp,
}

/// What is wrong with what someone typed to join, in words for them.
#[derive(Clone, Copy, Default, PartialEq)]
pub struct JoinProblems {
    pub name: Option<&'static str>,
    pub password: Option<&'static str>,
}

pub enum JoinError {
    Problems(JoinProblems),
    /// There is no such Invitation, or not any more.
    Ended,
    Storage(storage::Error),
}

macro_rules! from_storage {
    ($($error:ident),*) => {$(
        impl From<storage::Error> for $error {
            fn from(error: storage::Error) -> Self {
                Self::Storage(error)
            }
        }

        impl From<rusqlite::Error> for $error {
            fn from(error: rusqlite::Error) -> Self {
                Self::Storage(error.into())
            }
        }
    )*};
}
from_storage!(InviteError, JoinError);

/// The links whose emails are under way, by what the server keeps of their tokens. This is only in memory, as those
/// emails are, so after a restart none is.
#[derive(Clone, Default)]
pub struct UnderWay(Arc<Mutex<HashSet<[u8; 32]>>>);

/// The email of one Invitation, for as long as this exists. Whoever sends it drops this when it is settled, so however
/// an email is lost, the Invitation does not stay [`Delivery::UnderWay`].
pub struct BeingSent {
    all: UnderWay,
    token: [u8; 32],
    /// Only dropped, which [`BeingSent::settled`] sees.
    settled: Option<oneshot::Sender<()>>,
}

impl UnderWay {
    fn add(&self, token: &Token) -> BeingSent {
        let token = token.stored_for_link();
        self.change(|all| all.insert(token));
        BeingSent {
            all: self.clone(),
            token,
            settled: None,
        }
    }

    fn change<T>(&self, change: impl FnOnce(&mut HashSet<[u8; 32]>) -> T) -> T {
        change(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl BeingSent {
    /// What returns once this is dropped.
    pub fn settled(&mut self) -> impl Future<Output = ()> + Send + use<> {
        let (settled, is_settled) = oneshot::channel();
        self.settled = Some(settled);
        async move {
            let _ = is_settled.await;
        }
    }
}

impl Drop for BeingSent {
    fn drop(&mut self) {
        self.all.change(|all| all.remove(&self.token));
    }
}

impl Role {
    /// Whether a Member with this Role may invite someone with the Role `other`, and change such an Invitation.
    pub fn may_invite(self, other: Self) -> bool {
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

    /// The Invitations to `organisation` that can still be used, the newest link last.
    pub async fn open_invitations(
        &self,
        organisation: &Organisation,
    ) -> Result<Vec<Invitation>, storage::Error> {
        let organisation = organisation.id;
        let now = self.clock.now().as_millisecond();
        // Before they are read: one that is settled meanwhile is stored by then, and never looks lost.
        let under_way = self.under_way.change(|all| all.clone());
        let list = move |transaction: &Transaction<'_>| {
            let mut query = transaction.prepare_cached(
                "SELECT invitations.id, invitations.email, invitations.role,
                    coalesce(users.name, invitations.inviter_name), invitations.delivery,
                    invitations.token_hash, invitations.expires_at
                FROM invitations
                LEFT JOIN members ON members.id = invitations.inviter
                LEFT JOIN users ON users.id = members.user_id
                WHERE invitations.organisation_id = ?1 AND invitations.expires_at > ?2
                ORDER BY invitations.expires_at, invitations.id",
            )?;
            let invitations = query.query_map((organisation, now), |row| {
                let delivery: String = row.get(4)?;
                Ok(Invitation {
                    id: row.get(0)?,
                    email: row.get(1)?,
                    role: role(row, 2)?,
                    inviter: row.get(3)?,
                    delivery: match delivery.as_str() {
                        "shown" => Delivery::Shown,
                        "sent" => Delivery::Sent,
                        _ if under_way.contains(&row.get::<_, [u8; 32]>(5)?) => Delivery::UnderWay,
                        _ => Delivery::Failed,
                    },
                    expires_at: timestamp(6, row.get(6)?)?,
                })
            })?;
            Ok(invitations.collect::<Result<_, _>>()?)
        };
        self.storage.read(list).await
    }

    /// Invites `email` to the Organisation of `inviter`.
    pub async fn invite(
        &self,
        inviter: &Member,
        email: &str,
        role: Role,
        way: Way,
    ) -> Result<Invited, InviteError> {
        if !inviter.role.may_invite(role) {
            return Err(InviteError::Forbidden);
        }
        let email = normal_email(email);
        if let Some(problem) = email_problem(&email) {
            return Err(InviteError::Problem(problem));
        }
        let link = self.new_link(way);
        let create = {
            let (email, inviter) = (email.clone(), inviter.clone());
            let (token, delivery) = (link.token.stored_for_link(), link.delivery());
            let now = self.clock.now();
            move |transaction: &Transaction<'_>| {
                let organisation = inviter.organisation.id;
                transaction.execute(
                    "DELETE FROM invitations WHERE expires_at <= ?1",
                    [now.as_millisecond()],
                )?;
                let exists = |sql: &str| {
                    transaction.query_row(sql, (organisation, &email), |row| row.get::<_, bool>(0))
                };
                if exists(
                    "SELECT EXISTS (
                        SELECT 1 FROM members JOIN users ON users.id = members.user_id
                        WHERE members.organisation_id = ?1 AND users.email = ?2
                    )",
                )? {
                    let problem = "Someone with this address is a Member already.";
                    return Err(InviteError::Problem(problem));
                }
                if exists(
                    "SELECT EXISTS (
                        SELECT 1 FROM invitations WHERE organisation_id = ?1 AND email = ?2
                    )",
                )? {
                    let problem = "This address has an open Invitation. You find it below.";
                    return Err(InviteError::Problem(problem));
                }
                transaction.execute(
                    "INSERT INTO invitations (organisation_id, email, role, inviter, inviter_name,
                        token_hash, delivery, expires_at)
                    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    (
                        organisation,
                        &email,
                        role.stored(),
                        inviter.id,
                        &inviter.user.name,
                        token,
                        delivery,
                        (now + LASTS).as_millisecond(),
                    ),
                )?;
                Ok(transaction.last_insert_rowid())
            }
        };
        let id = self.storage.write(create).await?;
        let by = &inviter.user.email;
        tracing::info!(email, role = role.stored(), by, "invited someone");
        Ok(link.of(id, email))
    }

    /// Gives an Invitation a new link, for 7 days from now. The one before stops working.
    pub async fn invite_again(
        &self,
        inviter: &Member,
        invitation: i64,
        way: Way,
    ) -> Result<Invited, InviteError> {
        let link = self.new_link(way);
        let find = self.find_open(inviter, invitation);
        let change = {
            let (token, delivery) = (link.token.stored_for_link(), link.delivery());
            let inviter = inviter.clone();
            let expires_at = (self.clock.now() + LASTS).as_millisecond();
            move |transaction: &Transaction<'_>| {
                let email = find(transaction)?;
                transaction.execute(
                    "UPDATE invitations SET token_hash = ?2, delivery = ?3, expires_at = ?4,
                        inviter = ?5, inviter_name = ?6
                    WHERE id = ?1",
                    (
                        invitation,
                        token,
                        delivery,
                        expires_at,
                        inviter.id,
                        inviter.user.name,
                    ),
                )?;
                Ok::<_, InviteError>(email)
            }
        };
        let email = self.storage.write(change).await?;
        let by = &inviter.user.email;
        tracing::info!(email, by, "made a new link for an Invitation");
        Ok(link.of(invitation, email))
    }

    /// Ends an Invitation, so that its link stops working.
    pub async fn revoke_invitation(
        &self,
        member: &Member,
        invitation: i64,
    ) -> Result<(), InviteError> {
        let find = self.find_open(member, invitation);
        let revoke = move |transaction: &Transaction<'_>| {
            let email = find(transaction)?;
            transaction.execute("DELETE FROM invitations WHERE id = ?1", [invitation])?;
            Ok::<_, InviteError>(email)
        };
        let email = self.storage.write(revoke).await?;
        tracing::info!(email, by = member.user.email, "revoked an Invitation");
        Ok(())
    }

    /// Notes that the mail server has taken the email with the link of `being_sent`.
    pub async fn invitation_was_sent(&self, being_sent: BeingSent) {
        let token = being_sent.token;
        let change = move |transaction: &Transaction<'_>| {
            // There is none any more if it was used, revoked or sent again meanwhile.
            let sql = "UPDATE invitations SET delivery = 'sent' WHERE token_hash = ?1";
            Ok::<_, storage::Error>(transaction.execute(sql, [token]).map(drop)?)
        };
        if let Err(error) = self.storage.write(change).await {
            tracing::error!(%error, "an Invitation was sent, but that was not stored");
        }
    }

    /// What the link with `token` offers, if it still works.
    pub async fn offer(&self, token: &Token) -> Result<Option<Offer>, storage::Error> {
        let find = self.find_offer(token);
        let find = move |transaction: &Transaction<'_>| Ok::<_, storage::Error>(find(transaction)?);
        self.storage.read(find).await
    }

    /// Uses up the Invitation with the token `link`: creates the User and their place in the Organisation, and signs
    /// them in.
    ///
    /// `previous` is the browser's token until now, and the returned one takes its place.
    pub async fn join(
        &self,
        link: &Token,
        name: &str,
        password: String,
        previous: &Token,
    ) -> Result<Token, JoinError> {
        // Asked again below, where nobody can come in between. This saves hashing for nothing.
        if self.offer(link).await?.is_none() {
            return Err(JoinError::Ended);
        }
        let name = name.trim().to_owned();
        let problems = JoinProblems {
            name: name_problem(&name),
            password: password_problem(&password),
        };
        if problems != JoinProblems::default() {
            return Err(JoinError::Problems(problems));
        }
        let password_hash = self.passwords.hash(password).await;
        let find = self.find_offer(link);
        let sign_in = self.sign_in_to(previous);
        let now = self.clock.now().as_millisecond();
        let create = move |transaction: &Transaction<'_>| {
            let offer = find(transaction)?.ok_or(JoinError::Ended)?;
            let sql = "DELETE FROM invitations WHERE id = ?1";
            transaction.execute(sql, [offer.invitation])?;
            transaction.execute(
                "INSERT INTO users (name, email, password_hash, created_at)
                VALUES (?1, ?2, ?3, ?4)",
                (name, &offer.email, password_hash, now),
            )?;
            let user = transaction.last_insert_rowid();
            transaction.execute(
                "INSERT INTO members (organisation_id, user_id, role, created_at)
                VALUES (?1, ?2, ?3, ?4)",
                (offer.organisation_id, user, offer.role.stored(), now),
            )?;
            Ok::<_, JoinError>((sign_in(transaction, user)?, offer))
        };
        let (token, offer) = self.write(create).await?;
        let (email, role) = (offer.email, offer.role.stored());
        tracing::info!(email, role, "someone joined through an Invitation");
        Ok(token)
    }

    fn new_link(&self, way: Way) -> NewLink {
        let token = Token::random();
        // Before it is stored, so that nobody sees it as lost.
        let being_sent = (way == Way::ByEmail).then(|| self.under_way.add(&token));
        NewLink { token, being_sent }
    }

    /// What finds the address of an open Invitation, and refuses one that `member` may not change, as part of a write.
    fn find_open(
        &self,
        member: &Member,
        invitation: i64,
    ) -> impl FnOnce(&Transaction<'_>) -> Result<String, InviteError> + Send + use<> {
        let (organisation, own_role) = (member.organisation.id, member.role);
        let now = self.clock.now().as_millisecond();
        move |transaction| {
            let found = transaction.query_row(
                "SELECT email, role FROM invitations
                WHERE id = ?1 AND organisation_id = ?2 AND expires_at > ?3",
                (invitation, organisation, now),
                |row| Ok((row.get(0)?, role(row, 1)?)),
            );
            let (email, role) = found.optional()?.ok_or(InviteError::Gone)?;
            if !own_role.may_invite(role) {
                return Err(InviteError::Forbidden);
            }
            Ok(email)
        }
    }

    /// What finds the Invitation with `token`, if it still works, as part of a read or a write.
    fn find_offer(
        &self,
        token: &Token,
    ) -> impl FnOnce(&Transaction<'_>) -> rusqlite::Result<Option<Offer>> + Send + use<> {
        let token = token.stored_for_link();
        let now = self.clock.now().as_millisecond();
        move |transaction| {
            let found = transaction.query_row(
                "SELECT invitations.id, organisations.id, organisations.name, invitations.email,
                    invitations.role, coalesce(users.name, invitations.inviter_name),
                    invitations.expires_at
                FROM invitations
                JOIN organisations ON organisations.id = invitations.organisation_id
                LEFT JOIN members ON members.id = invitations.inviter
                LEFT JOIN users ON users.id = members.user_id
                WHERE invitations.token_hash = ?1 AND invitations.expires_at > ?2",
                (token, now),
                |row| {
                    Ok(Offer {
                        invitation: row.get(0)?,
                        organisation_id: row.get(1)?,
                        organisation: row.get(2)?,
                        email: row.get(3)?,
                        role: role(row, 4)?,
                        inviter: row.get(5)?,
                        expires_at: timestamp(6, row.get(6)?)?,
                    })
                },
            );
            found.optional()
        }
    }
}

/// A link before it is stored.
struct NewLink {
    token: Token,
    being_sent: Option<BeingSent>,
}

impl NewLink {
    /// As the database has it at first.
    fn delivery(&self) -> &'static str {
        match self.being_sent {
            Some(_) => "unsent",
            None => "shown",
        }
    }

    fn of(self, id: i64, email: String) -> Invited {
        Invited {
            id,
            email,
            token: self.token,
            being_sent: self.being_sent,
        }
    }
}
