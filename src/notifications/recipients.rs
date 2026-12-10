//! Addresses that are no Member's, where an installation holds many Organisations and they share its mail server (ADR
//! 0023). Through it, such an address gets nothing from an Organisation before its reader confirms, tests neither, and
//! its reader can stop every email of that Organisation without signing in. A Channel with an SMTP server of its own,
//! and an installation with one Organisation, are not concerned: their Channels have no `shared_sender`.
//!
//! The link to confirm works for 7 days, and confirming uses up every link of the address. Opening one changes nothing,
//! as mail scanners open links; only the button on its page does. The request names who asked by their email address,
//! which is proven, and nothing that the Organisation chooses.
//!
//! Every email to such an address has a link to stop, and it keeps working, so that its reader can allow the emails again
//! from the same link. It is not stored: it is a keyed hash of the address's row, with the key in `notifying`.

use aws_lc_rs::hmac;
use jiff::{SignedDuration, Timestamp};
use rusqlite::{OptionalExtension, Transaction};
use subtle::ConstantTimeEq;

use super::{Channels, HeldBack, from_json};
use crate::{
    extension::{Limits, Unreadable},
    links::Links,
    mailer::{Email, Of},
    people::{Member, Organisation, Role, Token, hex, note_made},
    projects::Project,
    storage::{self, timestamp},
};

/// How long a link to confirm works.
pub const LINK_LASTS: SignedDuration = SignedDuration::from_hours(7 * 24);

/// How often an Organisation may ask an address.
const ASKED_ONCE_IN: SignedDuration = SignedDuration::from_hours(24);

/// How often an Organisation may ask an address in all, until it confirms.
pub const MOST_REQUESTS: i64 = 3;

/// The token in a link to stop: the id of the address's row, and the keyed hash of it. 80 hexadecimal digits.
#[derive(Clone)]
pub struct StopToken(String);

impl StopToken {
    fn of(key: &[u8], recipient: i64, salt: &[u8]) -> Self {
        let id = recipient.to_be_bytes();
        Self(format!("{}{}", hex(&id), hex(&mac(key, &id, salt))))
    }

    /// Reads what came in an address, which could be anything.
    pub fn parse(text: &str) -> Option<Self> {
        let is_hex = |byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
        (text.len() == 80 && text.bytes().all(is_hex)).then(|| Self(text.to_owned()))
    }

    /// For the link, and for nothing else.
    pub fn secret(&self) -> &str {
        &self.0
    }

    fn recipient(&self) -> i64 {
        i64::from_str_radix(&self.0[..16], 16).unwrap_or(-1)
    }

    /// Whether it is the token of the row with this salt, under `key`.
    fn is_of(&self, key: &[u8], salt: &[u8]) -> bool {
        let expected = Self::of(key, self.recipient(), salt);
        expected.0.as_bytes().ct_eq(self.0.as_bytes()).into()
    }
}

fn mac(key: &[u8], id: &[u8], salt: &[u8]) -> Vec<u8> {
    let key = hmac::Key::new(hmac::HMAC_SHA256, key);
    let mut context = hmac::Context::with_key(&key);
    context.update(b"warder stop ");
    context.update(id);
    context.update(salt);
    context.sign().as_ref().to_vec()
}

/// The token to stop the emails to the address of the row `recipient`.
pub(super) fn stop_token(
    transaction: &Transaction<'_>,
    recipient: i64,
) -> rusqlite::Result<StopToken> {
    transaction
        .prepare_cached(
            "SELECT notifying.stop_key, email_recipients.stop_salt FROM notifying, email_recipients
            WHERE email_recipients.id = ?1",
        )?
        .query_row([recipient], |row| {
            let (key, salt): (Vec<u8>, Vec<u8>) = (row.get(0)?, row.get(1)?);
            Ok(StopToken::of(&key, recipient, &salt))
        })
}

/// A request to confirm, made in a write. Its email is sent after the commit.
pub struct Request {
    pub to: String,
    asked_by: String,
    confirm: Token,
    stop: StopToken,
}

impl Request {
    /// The email that asks. It names who asked by their address, and holds nothing that an Organisation chooses.
    pub fn email(&self, links: &Links) -> Email {
        let Self {
            to,
            asked_by,
            confirm,
            stop,
        } = self;
        let warder = links.with_origin(&links.of_installation("/"));
        let confirm = links.with_origin(&links.confirm_emails(confirm));
        let stop = links.with_origin(&links.stop_emails(stop.secret()));
        let text = format!(
            "{asked_by} asked Warder at {warder} to email {to} the Notifications of an Organisation there. They \
            tell of errors and failed jobs in its applications.\n\n\
            Nothing is sent to this address until you confirm. Open this link within 7 days to see who would send \
            them, and to confirm:\n\n\
            {confirm}\n\n\
            If you do not want them, ignore this email. To stop every email from that Organisation to this address, \
            further requests too, open:\n\n\
            {stop}\n"
        );
        Email {
            to: to.clone(),
            subject: "Confirm Notifications from Warder".to_owned(),
            text,
        }
    }
}

/// Why a recipient was not taken, or not asked again.
pub enum Refused {
    /// The Member who was chosen is no longer one.
    MemberGone,
    /// The Organisation has as many recipients as the Extension allows.
    TooManyRecipients(u32),
    /// The Organisation's limits cannot be read now.
    TryAgain,
    /// The address stopped the Organisation's emails.
    Stopped,
    /// The Organisation has made as many Invitations and requests in 24 hours as the Extension allows.
    OverInvitations(u32),
    /// There is no mail server to send a request through.
    NoMailServer,
    /// It may not be asked again now, or ever, or need not be.
    NotNow,
    Storage(storage::Error),
}

impl From<storage::Error> for Refused {
    fn from(error: storage::Error) -> Self {
        Self::Storage(error)
    }
}

impl From<rusqlite::Error> for Refused {
    fn from(error: rusqlite::Error) -> Self {
        Self::Storage(error.into())
    }
}

/// What is known when a recipient is chosen for a Channel through the installation's mail server, where there are many
/// Organisations.
pub struct Choosing {
    /// The email address of whoever chooses it.
    pub by: String,
    /// The Organisation's limits, asked before the write.
    pub limits: Result<Limits, Unreadable>,
    /// Whether the installation has a mail server.
    pub can_email: bool,
}

/// Decides, in the write that saves an email Channel of `organisation`, whether it may send to the Member `member` or to
/// `address`, which is no Member's, and asks the address to confirm if it has to. A recipient that one of its Channels
/// has already, also the Channel that is changed, is no new one.
pub(super) fn admit(
    transaction: &Transaction<'_>,
    organisation: i64,
    (member, address): (Option<i64>, Option<&str>),
    choosing: &Choosing,
    now: Timestamp,
) -> Result<Option<Request>, Refused> {
    let limits = || choosing.limits.map_err(|Unreadable| Refused::TryAgain);
    let is_new: bool = transaction.query_row(
        "SELECT NOT EXISTS (SELECT 1 FROM channels WHERE organisation_id = ?1 AND shared_sender
            AND (recipient_member = ?2 OR recipient_address = ?3))",
        (organisation, member, address),
        |row| row.get(0),
    )?;
    if is_new && let Some(most) = limits()?.email_recipients {
        // A Member or an address counts once, however many Channels send to it.
        let has: i64 = transaction.query_row(
            "SELECT count(*) FROM (SELECT DISTINCT recipient_member, recipient_address FROM channels
                WHERE organisation_id = ?1 AND shared_sender
                    AND (recipient_address IS NOT NULL OR recipient_member IN (SELECT id FROM members)))",
            [organisation],
            |row| row.get(0),
        )?;
        if has >= i64::from(most) {
            return Err(Refused::TooManyRecipients(most));
        }
    }
    let Some(address) = address else {
        return Ok(None);
    };
    let found = transaction
        .query_row(
            "SELECT id, confirmed_at IS NOT NULL, stopped_at IS NOT NULL, requests, asked_at FROM email_recipients
            WHERE organisation_id = ?1 AND address = ?2",
            (organisation, address),
            |row| {
                Ok(Found {
                    id: row.get(0)?,
                    is_confirmed: row.get(1)?,
                    is_stopped: row.get(2)?,
                    requests: row.get(3)?,
                    asked_at: row.get(4)?,
                })
            },
        )
        .optional()?;
    let recipient = match found {
        None => {
            let mut salt = [0; 16];
            getrandom::fill(&mut salt).expect("the system has random bytes");
            transaction.execute(
                "INSERT INTO email_recipients (organisation_id, address, stop_salt) VALUES (?1, ?2, ?3)",
                (organisation, address, &salt[..]),
            )?;
            transaction.last_insert_rowid()
        }
        Some(found) if found.is_stopped => return Err(Refused::Stopped),
        // It waits for what was asked already, or the page offers to ask again.
        Some(found) if found.is_confirmed || found.may_ask(now).is_err() || found.requests > 0 => {
            return Ok(None);
        }
        Some(found) => found.id,
    };
    ask(transaction, organisation, recipient, choosing, now).map(Some)
}

/// What is stored of an address.
struct Found {
    id: i64,
    is_confirmed: bool,
    is_stopped: bool,
    requests: i64,
    asked_at: Option<i64>,
}

impl Found {
    /// Whether the Organisation may ask it again now, and if not, when it may, if ever.
    fn may_ask(&self, now: Timestamp) -> Result<(), Option<Timestamp>> {
        if self.is_stopped || self.is_confirmed || self.requests >= MOST_REQUESTS {
            return Err(None);
        }
        let next = self
            .asked_at
            .map(|at| at + ASKED_ONCE_IN.as_millis() as i64);
        match next {
            Some(next) if next > now.as_millisecond() => {
                Err(Timestamp::from_millisecond(next).ok())
            }
            _ => Ok(()),
        }
    }
}

/// Asks the address of the row `recipient` to confirm, if the Organisation may make another Invitation today.
fn ask(
    transaction: &Transaction<'_>,
    organisation: i64,
    recipient: i64,
    choosing: &Choosing,
    now: Timestamp,
) -> Result<Request, Refused> {
    if !choosing.can_email {
        return Err(Refused::NoMailServer);
    }
    let limits = choosing.limits.map_err(|Unreadable| Refused::TryAgain)?;
    let most = limits.invitations_a_day;
    if !note_made(transaction, organisation, now, most)? {
        return Err(Refused::OverInvitations(most.unwrap_or_default()));
    }
    let now_ms = now.as_millisecond();
    let to: String = transaction.query_row(
        "UPDATE email_recipients SET asked_by = ?2, asked_at = ?3, requests = requests + 1 WHERE id = ?1
        RETURNING address",
        (recipient, &choosing.by, now_ms),
        |row| row.get(0),
    )?;
    transaction.execute(
        "DELETE FROM confirmation_links WHERE recipient_id = ?1 AND expires_at <= ?2",
        (recipient, now_ms),
    )?;
    let confirm = Token::random();
    transaction.execute(
        "INSERT INTO confirmation_links (token_hash, recipient_id, organisation_id, expires_at)
        VALUES (?1, ?2, ?3, ?4)",
        (
            confirm.stored_for_link(),
            recipient,
            organisation,
            (now + LINK_LASTS).as_millisecond(),
        ),
    )?;
    Ok(Request {
        to,
        asked_by: choosing.by.clone(),
        confirm,
        stop: stop_token(transaction, recipient)?,
    })
}

/// Why an email Channel through the installation's mail server to an address that is no Member's does not send, from
/// what [`state_of`] read. `None` if it may.
pub(super) fn held_back(
    state: Option<State>,
    now: Timestamp,
) -> rusqlite::Result<Option<HeldBack>> {
    let Some((asked_by, asked_at, requests, is_confirmed, stopped_at, link_until)) = state else {
        return Ok(Some(HeldBack::Unconfirmed(Unconfirmed {
            asked: None,
            link_until: None,
            next: NextRequest::Now,
        })));
    };
    if let Some(at) = stopped_at {
        return Ok(Some(HeldBack::StoppedByRecipient {
            at: timestamp(0, at)?,
        }));
    }
    if is_confirmed {
        return Ok(None);
    }
    let found = Found {
        id: 0,
        is_confirmed,
        is_stopped: false,
        requests,
        asked_at,
    };
    let next = match found.may_ask(now) {
        Ok(()) => NextRequest::Now,
        Err(Some(at)) => NextRequest::At(at),
        Err(None) => NextRequest::Never,
    };
    let asked = match (asked_by, asked_at) {
        (Some(by), Some(at)) if requests > 0 => Some((by, timestamp(0, at)?)),
        _ => None,
    };
    Ok(Some(HeldBack::Unconfirmed(Unconfirmed {
        asked,
        link_until: link_until.map(|at| timestamp(0, at)).transpose()?,
        next,
    })))
}

/// In SQL, what [`held_back`] reads of the address that the Channel `channels` sends to, as JSON, with the time now as
/// `?2`. NULL if no row is there.
pub(super) const STATE: &str = "(SELECT json_array(recipient.asked_by, recipient.asked_at, recipient.requests,
        CASE WHEN recipient.confirmed_at IS NOT NULL THEN json('true') ELSE json('false') END, recipient.stopped_at,
        (SELECT max(expires_at) FROM confirmation_links WHERE recipient_id = recipient.id AND expires_at > ?2))
    FROM email_recipients AS recipient
    WHERE recipient.organisation_id = channels.organisation_id AND recipient.address = channels.recipient_address)";

/// What [`STATE`] reads: who asked last and when, how often since it last confirmed, whether it did, when it stopped the
/// emails, and until when its last link works.
pub(super) type State = (
    Option<String>,
    Option<i64>,
    i64,
    bool,
    Option<i64>,
    Option<i64>,
);

/// Reads the state in the column `column`, as [`STATE`] gives it.
pub(super) fn state_of(row: &rusqlite::Row<'_>, column: usize) -> rusqlite::Result<Option<State>> {
    from_json(row, column)
}

/// An email Channel that waits until its address confirms.
pub struct Unconfirmed {
    /// Who asked last, and when, if anyone asked since it last confirmed.
    pub asked: Option<(String, Timestamp)>,
    /// Until when the last link works, if one still does.
    pub link_until: Option<Timestamp>,
    pub next: NextRequest,
}

/// When the Organisation may ask again.
pub enum NextRequest {
    Now,
    At(Timestamp),
    /// It asked as often as it may.
    Never,
}

/// What the reader of an address sees, who opens a link.
pub struct Reader {
    /// The name of the Organisation.
    pub organisation: String,
    pub address: String,
    /// Who asked last, if anyone did.
    pub asked_by: Option<String>,
    pub is_stopped: bool,
    pub stop: StopToken,
}

/// The reader's view of the row `recipient`.
fn reader(transaction: &Transaction<'_>, recipient: i64) -> rusqlite::Result<Reader> {
    let stop = stop_token(transaction, recipient)?;
    transaction.query_row(
        "SELECT organisations.name, address, asked_by, stopped_at IS NOT NULL
        FROM email_recipients JOIN organisations ON organisations.id = email_recipients.organisation_id
        WHERE email_recipients.id = ?1",
        [recipient],
        |row| {
            Ok(Reader {
                organisation: row.get(0)?,
                address: row.get(1)?,
                asked_by: row.get(2)?,
                is_stopped: row.get(3)?,
                stop,
            })
        },
    )
}

/// The row of the link to confirm with `token`, if it still works.
fn confirming(
    transaction: &Transaction<'_>,
    token: &Token,
    now: Timestamp,
) -> rusqlite::Result<Option<i64>> {
    let sql =
        "SELECT recipient_id FROM confirmation_links WHERE token_hash = ?1 AND expires_at > ?2";
    let found = transaction.query_row(
        sql,
        (token.stored_for_link(), now.as_millisecond()),
        |row| row.get(0),
    );
    found.optional()
}

/// The row whose link to stop has `token`, if there is one.
fn stopping(transaction: &Transaction<'_>, token: &StopToken) -> rusqlite::Result<Option<i64>> {
    let found = transaction
        .query_row(
            "SELECT notifying.stop_key, email_recipients.stop_salt FROM notifying, email_recipients
            WHERE email_recipients.id = ?1",
            [token.recipient()],
            |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?)),
        )
        .optional()?;
    let is_it = found.is_some_and(|(key, salt)| token.is_of(&key, &salt));
    Ok(is_it.then(|| token.recipient()))
}

/// What the Owners are told when an address that had confirmed stops the emails.
struct Told {
    owners: Vec<String>,
    address: String,
    organisation: Organisation,
    /// Its Channels that sent to the address, with the names and ids of their Projects.
    channels: Vec<(String, String, i64)>,
}

impl Told {
    fn emails(&self, links: &Links) -> Vec<Email> {
        let Self {
            address,
            organisation,
            channels,
            ..
        } = self;
        let name = &organisation.name;
        let mut text = format!(
            "{address} stopped every email of {name} to it, through the link in one of them. Only the reader of \
            {address} can allow them again, from the same link.\n"
        );
        if !channels.is_empty() {
            text.push_str("\nThese Channels send nothing to it from now on:\n");
            for (channel, project, id) in channels {
                let page = format!("/projects/{id}/notifications");
                let page = links.with_origin(&links.in_organisation(organisation, &page));
                text.push_str(&format!("\n{channel} of {project}\n{page}\n"));
            }
        }
        let subject = format!("{address} stopped the Notifications of {name}");
        let emails = self.owners.iter().map(|to| Email {
            to: to.clone(),
            subject: subject.clone(),
            text: text.clone(),
        });
        emails.collect()
    }
}

/// Deletes what waits for the Channels of `organisation` that send to `address` through the shared mail server, and
/// returns their ids, whose tests end after the commit.
fn drop_waiting(
    transaction: &Transaction<'_>,
    organisation: i64,
    address: &str,
) -> rusqlite::Result<Vec<i64>> {
    let mut query = transaction.prepare_cached(
        "SELECT id FROM channels WHERE organisation_id = ?1 AND shared_sender AND recipient_address = ?2",
    )?;
    let channels = query.query_map((organisation, address), |row| row.get(0))?;
    let channels: Vec<i64> = channels.collect::<Result<_, _>>()?;
    for channel in &channels {
        let sql = "DELETE FROM notifications WHERE channel_id = ?1";
        transaction.prepare_cached(sql)?.execute([channel])?;
    }
    Ok(channels)
}

/// Ends the confirmation of `address` in `organisation`, as part of the write that removes the Member with that address:
/// a Member's emails end with their membership (ADR 0023).
pub(crate) fn end_with_membership(
    transaction: &Transaction<'_>,
    organisation: i64,
    address: &str,
) -> rusqlite::Result<()> {
    let ended = transaction.execute(
        "UPDATE email_recipients SET confirmed_at = NULL, requests = 0
        WHERE organisation_id = ?1 AND address = ?2 AND confirmed_at IS NOT NULL",
        (organisation, address),
    )?;
    if ended > 0 {
        drop_waiting(transaction, organisation, address)?;
    }
    Ok(())
}

impl Channels {
    /// What the link to confirm with `token` shows, if it still works.
    pub async fn confirmation(&self, token: &Token) -> Result<Option<Reader>, storage::Error> {
        let (token, now) = (token.clone(), self.clock.now());
        let find = move |transaction: &Transaction<'_>| {
            let found = confirming(transaction, &token, now)?;
            Ok::<_, storage::Error>(found.map(|it| reader(transaction, it)).transpose()?)
        };
        self.storage.read(find).await
    }

    /// Confirms the address of the link with `token`, if it still works, and allows its emails again if they were
    /// stopped. It uses up every link of the address. Returns what the reader sees then.
    pub async fn confirm(&self, token: &Token) -> Result<Option<Reader>, storage::Error> {
        let (token, now) = (token.clone(), self.clock.now());
        let confirm = move |transaction: &Transaction<'_>| {
            let Some(recipient) = confirming(transaction, &token, now)? else {
                return Ok(None);
            };
            allow(transaction, recipient, now)?;
            Ok::<_, storage::Error>(Some(reader(transaction, recipient)?))
        };
        let confirmed = self.storage.write(confirm).await?;
        if let Some(reader) = &confirmed {
            tracing::info!(
                address = reader.address,
                "an address confirmed Notifications"
            );
        }
        Ok(confirmed)
    }

    /// What the link to stop with `token` shows, if there is such a link.
    pub async fn stopping(&self, token: &StopToken) -> Result<Option<Reader>, storage::Error> {
        let token = token.clone();
        let find = move |transaction: &Transaction<'_>| {
            let found = stopping(transaction, &token)?;
            Ok::<_, storage::Error>(found.map(|it| reader(transaction, it)).transpose()?)
        };
        self.storage.read(find).await
    }

    /// Stops every email of the Organisation to the address of the link with `token`, and its requests too. If it had
    /// confirmed, the Owners are told. Returns what the reader sees then.
    pub async fn stop_emails(&self, token: &StopToken) -> Result<Option<Reader>, storage::Error> {
        let (token, now) = (token.clone(), self.clock.now());
        let stop = move |transaction: &Transaction<'_>| {
            let Some(recipient) = stopping(transaction, &token)? else {
                return Ok(None);
            };
            let (organisation, address, was_confirmed, was_stopped) = transaction.query_row(
                "SELECT organisation_id, address, confirmed_at IS NOT NULL, stopped_at IS NOT NULL
                FROM email_recipients WHERE id = ?1",
                [recipient],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, bool>(2)?,
                        row.get::<_, bool>(3)?,
                    ))
                },
            )?;
            let (mut stopped, mut told) = (Vec::new(), None);
            if !was_stopped {
                transaction.execute(
                    "UPDATE email_recipients SET stopped_at = ?2, confirmed_at = NULL WHERE id = ?1",
                    (recipient, now.as_millisecond()),
                )?;
                let sql = "DELETE FROM confirmation_links WHERE recipient_id = ?1";
                transaction.execute(sql, [recipient])?;
                stopped = drop_waiting(transaction, organisation, &address)?;
                if was_confirmed {
                    told = Some(tell(transaction, organisation, address)?);
                }
            }
            let reader = reader(transaction, recipient)?;
            Ok::<_, storage::Error>(Some((reader, stopped, told)))
        };
        let Some((reader, stopped, told)) = self.storage.write(stop).await? else {
            return Ok(None);
        };
        self.interrupt_tests(&stopped);
        if let Some(told) = told {
            tracing::info!(address = reader.address, "an address stopped Notifications");
            if let Some(mailer) = &self.mailer {
                let of = Of::Organisation(told.organisation.id);
                for email in told.emails(&self.links) {
                    mailer.send(of, async { Some(email) });
                }
            }
        }
        Ok(Some(reader))
    }

    /// Allows the emails to the address of the link with `token` again, which confirms it. Returns what the reader sees
    /// then.
    pub async fn allow_emails(&self, token: &StopToken) -> Result<Option<Reader>, storage::Error> {
        let (token, now) = (token.clone(), self.clock.now());
        let allow = move |transaction: &Transaction<'_>| {
            let Some(recipient) = stopping(transaction, &token)? else {
                return Ok(None);
            };
            self::allow(transaction, recipient, now)?;
            Ok::<_, storage::Error>(Some(reader(transaction, recipient)?))
        };
        let allowed = self.storage.write(allow).await?;
        if let Some(reader) = &allowed {
            tracing::info!(
                address = reader.address,
                "an address allowed Notifications again"
            );
        }
        Ok(allowed)
    }

    /// Asks the address of the email Channel `channel` to confirm again, if the Organisation may ask it now.
    pub async fn ask_again(
        &self,
        by: &Member,
        project: &Project,
        channel: i64,
        choosing: Choosing,
    ) -> Result<Request, Refused> {
        let (organisation, project, now) = (project.organisation_id, project.id, self.clock.now());
        let ask_again = move |transaction: &Transaction<'_>| {
            let found = transaction
                .query_row(
                    "SELECT email_recipients.id, email_recipients.confirmed_at IS NOT NULL,
                        email_recipients.stopped_at IS NOT NULL, email_recipients.requests, email_recipients.asked_at
                    FROM channels JOIN email_recipients ON email_recipients.organisation_id = channels.organisation_id
                        AND email_recipients.address = channels.recipient_address
                    WHERE channels.id = ?1 AND channels.project_id = ?2 AND channels.shared_sender",
                    (channel, project),
                    |row| {
                        Ok(Found {
                            id: row.get(0)?,
                            is_confirmed: row.get(1)?,
                            is_stopped: row.get(2)?,
                            requests: row.get(3)?,
                            asked_at: row.get(4)?,
                        })
                    },
                )
                .optional()?;
            let found = found.ok_or(Refused::NotNow)?;
            if found.may_ask(now).is_err() {
                return Err(Refused::NotNow);
            }
            ask(transaction, organisation, found.id, &choosing, now)
        };
        let request = self.storage.write(ask_again).await?;
        let by = &by.user.email;
        tracing::info!(project, channel, by, "asked an address again to confirm");
        Ok(request)
    }
}

/// Confirms the address of the row `recipient`, also if it had stopped the emails, and uses up its links.
fn allow(transaction: &Transaction<'_>, recipient: i64, now: Timestamp) -> rusqlite::Result<()> {
    transaction.execute(
        "UPDATE email_recipients SET confirmed_at = coalesce(confirmed_at, ?2), stopped_at = NULL, requests = 0
        WHERE id = ?1",
        (recipient, now.as_millisecond()),
    )?;
    let sql = "DELETE FROM confirmation_links WHERE recipient_id = ?1";
    transaction.execute(sql, [recipient])?;
    Ok(())
}

/// What the Owners of `organisation` are told about `address`, which stopped its emails.
fn tell(
    transaction: &Transaction<'_>,
    organisation: i64,
    address: String,
) -> rusqlite::Result<Told> {
    let organisation = transaction.query_row(
        "SELECT id, public_id, name, requires_2fa FROM organisations WHERE id = ?1",
        [organisation],
        |row| {
            Ok(Organisation {
                id: row.get(0)?,
                public_id: row.get(1)?,
                name: row.get(2)?,
                requires_2fa: row.get(3)?,
            })
        },
    )?;
    let mut query = transaction.prepare_cached(
        "SELECT users.email FROM members JOIN users ON users.id = members.user_id
        WHERE members.organisation_id = ?1 AND members.role = ?2 ORDER BY members.id",
    )?;
    let owners = query.query_map((organisation.id, Role::Owner.stored()), |row| row.get(0))?;
    let owners = owners.collect::<Result<_, _>>()?;
    let mut query = transaction.prepare_cached(
        "SELECT channels.name, projects.name, projects.id FROM channels
        JOIN projects ON projects.id = channels.project_id
        WHERE channels.organisation_id = ?1 AND channels.shared_sender AND channels.recipient_address = ?2
            AND projects.deleted_at IS NULL
        ORDER BY projects.name COLLATE NOCASE, channels.name COLLATE NOCASE, channels.id",
    )?;
    let channels = query.query_map((organisation.id, &address), |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
    })?;
    let channels = channels.collect::<Result<_, _>>()?;
    Ok(Told {
        owners,
        address,
        organisation,
        channels,
    })
}
