//! Email Channels (ADR 0023). Each sends to a Member, whose address is looked up for each email, or to another address.
//! It sends through the installation's mail server, or through an SMTP server of its own, which is reached through the
//! [`Connector`] like every other receiver of a Channel.
//!
//! Through the installation's mail server, only a permanent refusal of the recipient is the Channel's failure. Whatever
//! else fails is the server's, and every email through it waits together, as `pausing` says.
//!
//! An email is plain text, so an Issue's title, which a stranger wrote, can only break its headers. It is put on one line
//! there, and lettre encodes what is not plain ASCII.

use std::{io, net::SocketAddr, str::FromStr};

use jiff::Timestamp;
use lettre::{
    message::Mailbox,
    transport::smtp::{
        authentication::{Credentials, DEFAULT_MECHANISMS},
        client::{AsyncSmtpConnection, AsyncTokioStream},
        extension::ClientId,
    },
};
use serde::{Deserialize, Serialize};
use url::{Host, Url};

use rusqlite::{OptionalExtension, Transaction};

use super::{
    Attempt, Channels, Connection, EmailsMember, Kind, Notification, Outcome, To,
    chat::{LONGEST_TEXT, happening, issues, one_line, one_line_of, read},
    destination_key, from_json,
    recipients::{self, Choosing, Refused, Request, StopToken},
    to_json,
};
use crate::{
    mailer::{self, Email, Failure, Step},
    outbound::{Connected, Problem, TIME_TO_SEND},
    people::{Member, Organisation, hex, normal_email},
    projects::Project,
    storage,
};

/// In bytes.
pub const LONGEST_SMTP: usize = 2048;

/// How many Issues an email names. It says how many more there were.
const MOST_NAMED: usize = 20;

/// How an email Channel sends. Who it sends to is not here, as it is no secret.
#[derive(Clone, Serialize, Deserialize)]
pub struct Mail {
    /// `None` to send through the installation's mail server.
    pub smtp: Option<OwnSmtp>,
    /// The address that the next email goes to, which is looked up before each.
    #[serde(skip)]
    pub to: Option<String>,
    /// The token of the link to stop the emails, for an address that had to confirm (ADR 0023).
    #[serde(skip)]
    stop: Option<StopToken>,
}

/// An SMTP server of a Channel's own, as `smtps://USER:PASSWORD@HOST:465/?from=SENDER`. A password is only sent over TLS,
/// from the start. `smtp://` sends without encryption, which only a host that the Operator lists may allow.
// It holds a password, so it cannot be printed.
#[derive(Clone, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct OwnSmtp {
    typed: String,
    host: Host,
    port: u16,
    is_encrypted: bool,
    credentials: Option<(String, String)>,
    from: Mailbox,
}

impl FromStr for OwnSmtp {
    /// What is wrong with it, in words for whoever typed it.
    type Err = &'static str;

    fn from_str(typed: &str) -> Result<Self, &'static str> {
        const EXAMPLE: &str = "Enter an address such as smtps://name:password@smtp.example.com:465/?from=warder@example.com.";
        let typed = typed.trim();
        if typed.len() > LONGEST_SMTP {
            return Err("Use at most 2,048 characters.");
        }
        let url = Url::parse(typed).map_err(|_| EXAMPLE)?;
        let is_encrypted = match url.scheme() {
            "smtps" => true,
            "smtp" => false,
            _ => return Err(EXAMPLE),
        };
        // Read again as the host of an `https` address would be, as this is no scheme that `url` knows.
        let host = url.host_str().and_then(|host| Host::parse(host).ok());
        let host = host.ok_or(EXAMPLE)?;
        let port = url.port().unwrap_or(if is_encrypted { 465 } else { 25 });
        let decoded = |text: &str| {
            let decoded = percent_encoding::percent_decode_str(text).decode_utf8();
            decoded.map(|it| it.into_owned()).map_err(|_| EXAMPLE)
        };
        let credentials = match (url.username(), url.password()) {
            ("", None) => None,
            (name, Some(password)) if !name.is_empty() => {
                Some((decoded(name)?, decoded(password)?))
            }
            _ => return Err("Enter both the user name and the password, or neither."),
        };
        if credentials.is_some() && !is_encrypted {
            return Err(
                "A password is only sent encrypted. Use an address that starts with smtps.",
            );
        }
        let mut from = url.query_pairs().filter(|(name, _)| name == "from");
        let from = from
            .next()
            .ok_or("Add the address that emails come from, as ?from=warder@example.com.")?;
        let from = from
            .1
            .parse()
            .map_err(|_| "The address after ?from= is not an email address.")?;
        Ok(Self {
            typed: typed.to_owned(),
            host,
            port,
            is_encrypted,
            credentials,
            from,
        })
    }
}

impl TryFrom<String> for OwnSmtp {
    type Error = &'static str;

    fn try_from(stored: String) -> Result<Self, &'static str> {
        stored.parse()
    }
}

impl From<OwnSmtp> for String {
    fn from(smtp: OwnSmtp) -> Self {
        smtp.typed
    }
}

/// The key of a destination whose emails go through the installation's mail server. Its first part is what pauses them all
/// together, as `limited:email`.
pub(super) fn through_installation() -> String {
    destination_key(Kind::Email, "installation")
}

/// Whether a Channel with this destination sends through the installation's mail server.
pub(super) fn is_through_installation(destination: &str) -> bool {
    destination.starts_with("email:")
}

impl Mail {
    pub(super) fn destination(&self) -> String {
        match &self.smtp {
            None => through_installation(),
            Some(smtp) => {
                let hash =
                    aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, smtp.typed.as_bytes());
                format!("smtp:{}", hex(hash.as_ref()))
            }
        }
    }

    /// Sends `notification` in one attempt, to the address in `to`.
    pub(super) async fn send(
        &self,
        channels: &Channels,
        notification: &Notification,
        now: Timestamp,
    ) -> Attempt {
        let Some(to) = self.to.clone() else {
            return attempt(Outcome::MailRefused {
                step: Step::Recipient,
                code: None,
            });
        };
        let links = &channels.links;
        let stop = self.stop.as_ref();
        let stop = stop.map(|it| links.with_origin(&links.stop_emails(it.secret())));
        let email = write(notification, to, stop.as_deref());
        let clock = &channels.clock;
        let sending = async {
            match &self.smtp {
                None => match &channels.mailer {
                    Some(mailer) => mailer
                        .send_notification(&email, now)
                        .await
                        .map_or_else(failed, |()| Outcome::Mailed),
                    None => Outcome::NoMailServer,
                },
                Some(smtp) => smtp.send(channels, &email, now).await,
            }
        };
        let time_is_up = clock.sleep_until(now + TIME_TO_SEND);
        let outcome = tokio::select! {
            outcome = sending => outcome,
            () = time_is_up => Outcome::Failed(Problem::TimeIsUp),
        };
        attempt(outcome)
    }
}

impl OwnSmtp {
    async fn send(&self, channels: &Channels, email: &Email, now: Timestamp) -> Outcome {
        let connector = &channels.connector;
        let connected = connector.connect_to(self.host.clone(), self.port, self.is_encrypted);
        let connected = match connected.await {
            Ok(connected) => connected,
            Err(problem) => return Outcome::Failed(problem),
        };
        let name = match channels.links.base().host() {
            Host::Domain(name) => ClientId::Domain(name),
            Host::Ipv4(address) => ClientId::Ipv4(address),
            Host::Ipv6(address) => ClientId::Ipv6(address),
        };
        let connecting = AsyncSmtpConnection::connect_with_transport(Box::new(connected), &name);
        let mut connection = match connecting.await {
            Ok(connection) => connection,
            Err(error) => return failed(Failure::new(Step::Connection, &error)),
        };
        if let Some((name, password)) = &self.credentials {
            let credentials = Credentials::new(name.clone(), password.clone());
            if let Err(error) = connection.auth(DEFAULT_MECHANISMS, &credentials).await {
                return failed(Failure::new(Step::SignIn, &error));
            }
        }
        let message = match mailer::message(&self.from, email, now) {
            Ok(message) => message,
            Err(_) => return failed(Failure::unusable(Step::Recipient)),
        };
        if let Err(failure) = mailer::hand_over(&mut connection, &message).await {
            return failed(failure);
        }
        // Only to be polite; the time limit covers it.
        let _ = connection.quit().await;
        Outcome::Mailed
    }
}

impl AsyncTokioStream for Connected {
    fn peer_addr(&self) -> io::Result<SocketAddr> {
        Self::peer_addr(self)
    }
}

fn attempt(outcome: Outcome) -> Attempt {
    Attempt {
        outcome,
        wait: None,
    }
}

fn failed(failure: Failure) -> Outcome {
    let Failure {
        step,
        code,
        refused,
    } = failure;
    match refused {
        true => Outcome::MailRefused { step, code },
        false => Outcome::MailFailed { step },
    }
}

/// The email of `notification`, to `to`, with the link to stop the emails at its end if there is one.
pub(super) fn write(notification: &Notification, to: String, stop: Option<&str>) -> Email {
    let mut email = compose(notification, to);
    if let Some(stop) = stop {
        email.text.push_str(&format!(
            "\nTo stop every email from this Organisation to this address, open:\n{stop}\n"
        ));
    }
    email
}

fn compose(notification: &Notification, to: String) -> Email {
    let message = read(notification);
    let project = one_line(&message.project.name);
    let to_issues = format!("Open the Issues of {project}:\n{}\n", message.project.url);
    if message.kind == "test" {
        return Email {
            to,
            subject: format!("Test from Warder for {project}"),
            text: format!("Notifications of {project} arrive here.\n\n{to_issues}"),
        };
    }
    if message.kind == "message" {
        return Email {
            to,
            subject: format!("{} in {project}", one_line(&message.title)),
            text: format!(
                "{}\n\n{to_issues}",
                one_line_of(&message.text, LONGEST_TEXT)
            ),
        };
    }
    let headline = match message.kind.as_str() {
        "digest" => format!("Digest of {} in {project}", issues(message.count)),
        _ => format!("{} in {project}", issues(message.count)),
    };
    let subject = match (&message.issues[..], message.kind.as_str()) {
        ([only], "issues") if message.count == 1 => format!(
            "{} in {project}: {}",
            happening(&only.happening),
            one_line(&only.title)
        ),
        _ => headline.clone(),
    };
    let mut text = format!("{headline}\n");
    for issue in message.issues.iter().take(MOST_NAMED) {
        let title = one_line(&issue.title);
        let happening = happening(&issue.happening);
        text.push_str(&format!("\n{happening}: {title}\n{}\n", issue.url));
    }
    let named = message.issues.len().min(MOST_NAMED);
    let left = message.count.saturating_sub(named);
    if left > 0 {
        text.push_str(&format!("\nand {left} more.\n"));
    }
    text.push_str(&format!("\n{to_issues}"));
    Email { to, subject, text }
}

/// What is chosen for an email Channel.
pub struct EmailSettings {
    pub name: String,
    pub to: To,
    /// `None` to send through the installation's mail server, or to keep the Channel's own if it is changed.
    pub smtp: Option<OwnSmtp>,
}

/// A recipient as it is stored: the id and the name of a Member, or another address.
struct Stored {
    member: Option<i64>,
    name: Option<String>,
    address: Option<String>,
}

/// Who `to` is, in `organisation`. `None` if it is a Member who is gone.
fn stored(
    transaction: &Transaction<'_>,
    organisation: i64,
    to: &To,
) -> rusqlite::Result<Option<Stored>> {
    let (sql, key) = match to {
        To::Member(member) => (
            "SELECT members.id, users.name FROM members JOIN users ON users.id = members.user_id
            WHERE members.id = ?1 AND members.organisation_id = ?2",
            member.to_string(),
        ),
        To::Address(address) => (
            "SELECT members.id, users.name FROM members JOIN users ON users.id = members.user_id
            WHERE users.email = ?1 AND members.organisation_id = ?2",
            normal_email(address),
        ),
    };
    let found = transaction
        .prepare_cached(sql)?
        .query_row((&key, organisation), |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })
        .optional()?;
    Ok(match (found, to) {
        (Some((member, name)), _) => Some(Stored {
            member: Some(member),
            name: Some(name),
            address: None,
        }),
        (None, To::Member(_)) => None,
        (None, To::Address(address)) => Some(Stored {
            member: None,
            name: None,
            address: Some(normal_email(address)),
        }),
    })
}

impl Channels {
    /// Adds an email Channel as `settings` say: to its recipient, through its own SMTP server or the installation's mail server. Where there are many
    /// Organisations, the recipient of one through the installation's is admitted as `choosing` allows, and another
    /// address may be asked to confirm, by the email of the [`Request`] that this returns.
    pub async fn add_email(
        &self,
        by: &Member,
        project: &Project,
        settings: EmailSettings,
        choosing: Choosing,
    ) -> Result<Option<Request>, Refused> {
        let EmailSettings { name, to, smtp } = settings;
        let (organisation, project) = (project.organisation_id, project.id);
        let shared = self.links.holds_many() && smtp.is_none();
        let connection = Connection::Email(Mail {
            smtp,
            to: None,
            stop: None,
        });
        let now = self.clock.now();
        let add = move |transaction: &Transaction<'_>| {
            let to = stored(transaction, organisation, &to)?.ok_or(Refused::MemberGone)?;
            let request = match shared {
                true => {
                    let recipient = (to.member, to.address.as_deref());
                    recipients::admit(transaction, organisation, recipient, &choosing, now)?
                }
                false => None,
            };
            transaction.execute(
                "INSERT INTO channels (organisation_id, project_id, name, connection, destination, recipient_member,
                    recipient_name, recipient_address, shared_sender)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                (
                    organisation,
                    project,
                    name,
                    to_json(&connection),
                    connection.destination(),
                    to.member,
                    to.name,
                    to.address,
                    shared,
                ),
            )?;
            Ok::<_, Refused>((transaction.last_insert_rowid(), request))
        };
        let (channel, request) = self.storage.write(add).await?;
        let by = &by.user.email;
        tracing::info!(project, channel, by, "added an email Channel");
        Ok(request)
    }

    /// Changes the name of an email Channel, who it sends to, and its own SMTP server if `settings` have one, as
    /// [`Channels::add_email`] does. Returns `None` if there is no such Channel.
    pub async fn change_email(
        &self,
        by: &Member,
        project: &Project,
        channel: i64,
        settings: EmailSettings,
        choosing: Choosing,
    ) -> Result<Option<Option<Request>>, Refused> {
        let EmailSettings { name, to, smtp } = settings;
        let (organisation, project) = (project.organisation_id, project.id);
        let (holds_many, now) = (self.links.holds_many(), self.clock.now());
        let change = move |transaction: &Transaction<'_>| {
            let sql = "SELECT connection FROM channels WHERE id = ?1 AND project_id = ?2";
            let found = transaction.query_row(sql, (channel, project), |row| from_json(row, 0));
            let Some(Some(Connection::Email(mut mail))) = found.optional()? else {
                return Ok(None);
            };
            let to = stored(transaction, organisation, &to)?.ok_or(Refused::MemberGone)?;
            let reconnects = smtp.is_some();
            if let Some(smtp) = smtp {
                mail.smtp = Some(smtp);
            }
            let shared = holds_many && mail.smtp.is_none();
            let request = match shared {
                true => {
                    let recipient = (to.member, to.address.as_deref());
                    recipients::admit(transaction, organisation, recipient, &choosing, now)?
                }
                false => None,
            };
            let connection = Connection::Email(mail);
            transaction.execute(
                "UPDATE channels SET name = ?2, connection = ?3, destination = ?4, recipient_member = ?5,
                    recipient_name = ?6, recipient_address = ?7, shared_sender = ?8
                WHERE id = ?1",
                (
                    channel,
                    name,
                    to_json(&connection),
                    connection.destination(),
                    to.member,
                    to.name,
                    to.address,
                    shared,
                ),
            )?;
            if reconnects {
                let sql = "UPDATE channels SET test_id = NULL, tested_at = NULL, test_outcome = NULL WHERE id = ?1";
                transaction.execute(sql, [channel])?;
            }
            Ok::<_, Refused>(Some(request))
        };
        let changed = self.storage.write(change).await?;
        if changed.is_some() {
            self.tests.interrupt(channel);
            self.places.nudge();
            let by = &by.user.email;
            tracing::info!(project, channel, by, "changed an email Channel");
        }
        Ok(changed)
    }

    /// The Channels of `organisation` that email a Member, or one who was, by the names of their Projects and their own.
    /// Those of a Project that is pending deletion are left out, as nobody can open it.
    pub async fn emailing_members(
        &self,
        organisation: &Organisation,
    ) -> Result<Vec<EmailsMember>, storage::Error> {
        let organisation = organisation.id;
        let find = move |transaction: &Transaction<'_>| {
            let mut query = transaction.prepare_cached(
                "SELECT channels.recipient_member, channels.name, projects.id, projects.name
                FROM channels JOIN projects ON projects.id = channels.project_id
                WHERE channels.organisation_id = ?1 AND channels.recipient_member IS NOT NULL
                    AND projects.deleted_at IS NULL
                ORDER BY projects.name COLLATE NOCASE, channels.name COLLATE NOCASE, channels.id",
            )?;
            let found = query.query_map([organisation], |row| {
                Ok(EmailsMember {
                    member: row.get(0)?,
                    channel_name: row.get(1)?,
                    project: row.get(2)?,
                    project_name: row.get(3)?,
                })
            })?;
            Ok::<_, storage::Error>(found.collect::<Result<_, _>>()?)
        };
        self.storage.read(find).await
    }
}

/// Looks up the address that the email Channel `channel` sends to now, into `connection`. Returns `false` if it has none:
/// if its Member is gone, or turned the emails off. Then what waits for it is deleted.
pub(super) fn address(
    main: &Transaction<'_>,
    channel: i64,
    connection: &mut Connection,
) -> rusqlite::Result<bool> {
    let Connection::Email(mail) = connection else {
        return Ok(true);
    };
    let (mut found, confirming): (Option<String>, Option<(i64, bool)>) = main.query_row(
        "SELECT CASE WHEN recipient_member IS NULL THEN recipient_address ELSE (
            SELECT users.email FROM members JOIN users ON users.id = members.user_id
            WHERE members.id = recipient_member AND members.notification_emails
        ) END,
        shared_sender AND recipient_address IS NOT NULL,
        (SELECT id FROM email_recipients WHERE organisation_id = channels.organisation_id
            AND address = channels.recipient_address AND confirmed_at IS NOT NULL AND stopped_at IS NULL)
        FROM channels WHERE id = ?1",
        [channel],
        |row| {
            let confirms: bool = row.get(1)?;
            let confirmed: Option<i64> = row.get(2)?;
            Ok((row.get(0)?, confirms.then_some((confirmed.unwrap_or(0), confirmed.is_some()))))
        },
    )?;
    mail.stop = None;
    match confirming {
        // An address that has to confirm gets nothing until it did, and nothing once it stopped the emails.
        Some((_, false)) => found = None,
        Some((recipient, true)) => mail.stop = Some(recipients::stop_token(main, recipient)?),
        None => {}
    }
    if found.is_none() {
        let sql = "DELETE FROM notifications WHERE channel_id = ?1";
        main.prepare_cached(sql)?.execute([channel])?;
    }
    mail.to.clone_from(&found);
    Ok(found.is_some())
}
