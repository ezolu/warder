//! Invitations: offers to one email address to join the Organisation with a Role (ADR 0010).
//!
//! The link of one works once and for 7 days. Opening it changes nothing, because programs that check links open them
//! too. Joining uses it up. An Invitation that has expired is as good as gone, and is deleted with the next one made.

use std::time::Duration;

use jiff::Timestamp;
use rusqlite::{OptionalExtension, Transaction};

use super::{
    Member, Organisation, People, Role, Token, User, email_problem, name_problem, normal_email,
    password_problem, role,
    sending::{BeingSent, Delivery},
};
use crate::{
    extension::{Limits, Unreadable},
    storage::{self, timestamp},
};

const LASTS: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// The time in which an Extension can limit how many Invitations an Organisation makes (ADR 0017).
const LIMITED_PER: Duration = Duration::from_secs(24 * 60 * 60);

/// An Invitation that can still be used.
pub struct Invitation {
    pub id: i64,
    pub email: String,
    pub role: Role,
    /// Who made it, by the name they have now, or had when they left.
    pub inviter: String,
    /// Whether they have left.
    pub is_inviter_former: bool,
    pub delivery: Delivery,
    pub expires_at: Timestamp,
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
    /// The Organisation has made as many Invitations and new links in 24 hours as an Extension allows it.
    OverLimit(u32),
    /// The Organisation's limits cannot be read now.
    TryAgain,
    Storage(storage::Error),
}

/// What someone sees who opens the link.
pub struct Offer {
    pub(crate) invitation: i64,
    pub(crate) organisation_id: i64,
    /// The id of the Organisation in the addresses of its pages.
    pub(crate) public_id: String,
    pub organisation: String,
    pub email: String,
    pub role: Role,
    pub inviter: String,
    pub expires_at: Timestamp,
    /// Whether a User has the address already, who joins by signing in, and not with a name and a password.
    pub has_user: bool,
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
    /// A User has the address, who has to sign in to join.
    HasUser,
    /// The User who is signed in has another address than the Invitation.
    OtherUser,
    Storage(storage::Error),
}

from_storage!(InviteError, JoinError);

impl People {
    /// The Invitations to `organisation` that can still be used, the newest link last.
    pub async fn open_invitations(
        &self,
        organisation: &Organisation,
    ) -> Result<Vec<Invitation>, storage::Error> {
        let organisation = organisation.id;
        let now = self.clock.now().as_millisecond();
        // Before they are read: one that is settled meanwhile is stored by then, and never looks lost.
        let under_way = self.under_way.now();
        let list = move |transaction: &Transaction<'_>| {
            let mut query = transaction.prepare_cached(
                "SELECT invitations.id, invitations.email, invitations.role,
                    coalesce(users.name, invitations.inviter_name), invitations.delivery,
                    invitations.token_hash, invitations.expires_at, users.id IS NULL
                FROM invitations
                LEFT JOIN members ON members.id = invitations.inviter
                LEFT JOIN users ON users.id = members.user_id
                WHERE invitations.organisation_id = ?1 AND invitations.expires_at > ?2
                ORDER BY invitations.expires_at, invitations.id",
            )?;
            let invitations = query.query_map((organisation, now), |row| {
                Ok(Invitation {
                    id: row.get(0)?,
                    email: row.get(1)?,
                    role: role(row, 2)?,
                    inviter: row.get(3)?,
                    is_inviter_former: row.get(7)?,
                    delivery: under_way.delivery(&row.get::<_, String>(4)?, &row.get(5)?),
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
        if !inviter.role.may_manage(role) {
            return Err(InviteError::Forbidden);
        }
        let email = normal_email(email);
        if let Some(problem) = email_problem(&email) {
            return Err(InviteError::Problem(problem));
        }
        let limits = self.limits_of(inviter).await?;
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
                made(transaction, organisation, now, limits)?;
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
        let limits = self.limits_of(inviter).await?;
        let link = self.new_link(way);
        let find = self.find_open(inviter, invitation);
        let change = {
            let (token, delivery) = (link.token.stored_for_link(), link.delivery());
            let inviter = inviter.clone();
            let now = self.clock.now();
            let expires_at = (now + LASTS).as_millisecond();
            move |transaction: &Transaction<'_>| {
                let email = find(transaction)?;
                made(transaction, inviter.organisation.id, now, limits)?;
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
        let token = being_sent.token();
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
            if offer.has_user {
                return Err(JoinError::HasUser);
            }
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

    /// Uses up the Invitation with the token `link` for `user`, who has the address that it was made for and is signed in:
    /// they become a Member with its Role, and keep their sign-in as it is. Returns the Organisation that they joined.
    pub async fn join_as(&self, link: &Token, user: &User) -> Result<Organisation, JoinError> {
        let (link, user, now) = (link.stored_for_link(), user.id, self.clock.now());
        let join =
            move |transaction: &Transaction<'_>| accept(transaction, Which::Link(link), user, now);
        let (offer, organisation) = self.write(join).await?;
        let (email, role) = (&offer.email, offer.role.stored());
        tracing::info!(
            email,
            role,
            "a User joined through an Invitation, signed in"
        );
        Ok(organisation)
    }

    /// The limits of the Organisation of `member`, as an Extension says. Asked before the writer is, as answering may
    /// take a while, or read the Extension's own tables.
    async fn limits_of(&self, member: &Member) -> Result<Limits, InviteError> {
        let limits = self.limits(&member.organisation).await;
        limits.map_err(|_| InviteError::TryAgain)
    }

    /// The limits of `organisation`, as an Extension says them within [`crate::extension::LIMITS_WAIT`]. Ask before the
    /// writer is, as answering may take a while, or read the Extension's own tables.
    pub async fn limits(&self, organisation: &Organisation) -> Result<Limits, Unreadable> {
        let organisation = organisation.id;
        let answer = self.extension.limits(organisation);
        answer.within(&self.clock, organisation).await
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
            if !own_role.may_manage(role) {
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
        let now = self.clock.now();
        move |transaction| find_offer(transaction, Which::Link(token), now)
    }
}

/// How an Invitation is known.
#[derive(Clone, Copy)]
pub(crate) enum Which {
    /// By what is stored of the token in its link.
    Link([u8; 32]),
    /// By its id, for the User whose address it is.
    Id(i64),
}

/// The Invitation that `which` names, if it still works at `now`, as part of a read or a write.
fn find_offer(
    transaction: &Transaction<'_>,
    which: Which,
    now: Timestamp,
) -> rusqlite::Result<Option<Offer>> {
    let (condition, key): (_, &dyn rusqlite::ToSql) = match &which {
        Which::Link(token) => ("invitations.token_hash = ?1", token),
        Which::Id(id) => ("invitations.id = ?1", id),
    };
    let sql = format!("{OFFERS} WHERE {condition} AND invitations.expires_at > ?2");
    let found = transaction.query_row(&sql, (key, now.as_millisecond()), offer);
    found.optional()
}

/// The Invitations to the address of the User with the id `user` that still work at `now`, of Organisations of which they
/// are no Member, the one that expires first first, as part of a read.
pub(crate) fn offers_to(
    transaction: &Transaction<'_>,
    user: i64,
    now: Timestamp,
) -> rusqlite::Result<Vec<Offer>> {
    let sql = format!(
        "{OFFERS}
        JOIN users AS invited ON invited.email = invitations.email
        WHERE invited.id = ?1 AND invitations.expires_at > ?2
            AND NOT EXISTS (
                SELECT 1 FROM members AS joined
                WHERE joined.organisation_id = invitations.organisation_id AND joined.user_id = invited.id
            )
        ORDER BY invitations.expires_at, invitations.id"
    );
    let mut query = transaction.prepare(&sql)?;
    let offers = query.query_map((user, now.as_millisecond()), offer)?;
    offers.collect()
}

/// What finds Invitations, with what [`offer`] reads.
const OFFERS: &str =
    "SELECT invitations.id, organisations.id, organisations.name, invitations.email,
        invitations.role, coalesce(users.name, invitations.inviter_name),
        invitations.expires_at, organisations.public_id,
        EXISTS (SELECT 1 FROM users AS any_user WHERE any_user.email = invitations.email)
    FROM invitations
    JOIN organisations ON organisations.id = invitations.organisation_id
    LEFT JOIN members ON members.id = invitations.inviter
    LEFT JOIN users ON users.id = members.user_id";

fn offer(row: &rusqlite::Row<'_>) -> rusqlite::Result<Offer> {
    Ok(Offer {
        invitation: row.get(0)?,
        organisation_id: row.get(1)?,
        organisation: row.get(2)?,
        email: row.get(3)?,
        role: role(row, 4)?,
        inviter: row.get(5)?,
        expires_at: timestamp(6, row.get(6)?)?,
        public_id: row.get(7)?,
        has_user: row.get(8)?,
    })
}

/// Uses up the Invitation that `which` names for the User with the id `user`, as part of a write: they become a Member with
/// its Role, unless they are one already. Only the User whose email address it was made for can: anyone else gets
/// [`JoinError::OtherUser`], and nothing changes.
pub(crate) fn accept(
    transaction: &Transaction<'_>,
    which: Which,
    user: i64,
    now: Timestamp,
) -> Result<(Offer, Organisation), JoinError> {
    let offer = find_offer(transaction, which, now)?.ok_or(JoinError::Ended)?;
    // As it is now, in case it changed since the User was signed in.
    let sql = "SELECT email FROM users WHERE id = ?1";
    let email = transaction.query_row(sql, [user], |row| row.get::<_, String>(0));
    if email.optional()?.as_ref() != Some(&offer.email) {
        return Err(JoinError::OtherUser);
    }
    let sql = "DELETE FROM invitations WHERE id = ?1";
    transaction.execute(sql, [offer.invitation])?;
    // Unless they joined meanwhile.
    transaction.execute(
        "INSERT INTO members (organisation_id, user_id, role, created_at)
        SELECT ?1, ?2, ?3, ?4
        WHERE NOT EXISTS (SELECT 1 FROM members WHERE organisation_id = ?1 AND user_id = ?2)",
        (
            offer.organisation_id,
            user,
            offer.role.stored(),
            now.as_millisecond(),
        ),
    )?;
    let sql = "SELECT requires_2fa FROM organisations WHERE id = ?1";
    let requires_2fa = transaction.query_row(sql, [offer.organisation_id], |row| row.get(0))?;
    let organisation = Organisation {
        id: offer.organisation_id,
        public_id: offer.public_id.clone(),
        name: offer.organisation.clone(),
        requires_2fa,
    };
    Ok((offer, organisation))
}

/// Notes, as part of a write, that `organisation` makes an Invitation or a new link for one at `now`, unless it has made
/// as many in the 24 hours before as `limits` allow.
fn made(
    transaction: &Transaction<'_>,
    organisation: i64,
    now: Timestamp,
    limits: Limits,
) -> Result<(), InviteError> {
    let most = limits.invitations_a_day;
    match note_made(transaction, organisation, now, most)? {
        true => Ok(()),
        false => Err(InviteError::OverLimit(most.unwrap_or_default())),
    }
}

/// Notes, as part of a write, that `organisation` makes something that counts as an Invitation at `now`: an Invitation, a
/// new link for one, or a request to confirm an email address (ADR 0023). Returns `false`, and notes nothing, if it has
/// made `most` in the 24 hours before.
pub(crate) fn note_made(
    transaction: &Transaction<'_>,
    organisation: i64,
    now: Timestamp,
    most: Option<u32>,
) -> rusqlite::Result<bool> {
    let since = (now - LIMITED_PER).as_millisecond();
    transaction.execute(
        "DELETE FROM invitations_made WHERE organisation_id = ?1 AND made_at <= ?2",
        (organisation, since),
    )?;
    if let Some(most) = most {
        let sql = "SELECT count(*) FROM invitations_made WHERE organisation_id = ?1";
        let made: i64 = transaction.query_row(sql, [organisation], |row| row.get(0))?;
        if made >= i64::from(most) {
            return Ok(false);
        }
    }
    transaction.execute(
        "INSERT INTO invitations_made (organisation_id, made_at) VALUES (?1, ?2)",
        (organisation, now.as_millisecond()),
    )?;
    Ok(true)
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
