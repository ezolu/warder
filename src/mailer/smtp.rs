//! The installation's SMTP server: its settings, and how one email is handed to it.

use std::{
    error::Error as _,
    net::IpAddr,
    time::{Duration, SystemTime},
};

use jiff::Timestamp;
use lettre::{
    Message,
    message::{
        Mailbox,
        header::{ContentType, HeaderName, HeaderValue},
    },
    transport::smtp::{
        self,
        authentication::{Credentials, DEFAULT_MECHANISMS},
        client::{AsyncSmtpConnection, TlsParameters},
        commands::{Data, Mail, Rcpt},
        extension::{ClientId, Extension, MailBodyParameter, MailParameter},
        response::Severity,
    },
};
use serde::{Deserialize, Serialize};
use tokio::task::spawn_blocking;
use url::Host;

use super::Email;
use crate::{BaseUrl, people::hex};

const ADDRESS: &str = "SMTP_ADDRESS";
const PORT: &str = "SMTP_PORT";
const SECURITY: &str = "SMTP_SECURITY";
const USERNAME: &str = "SMTP_USERNAME";
const PASSWORD: &str = "SMTP_PASSWORD";
const FROM: &str = "MAILER_FROM_ADDRESS";

/// The mail server that Warder sends through, and the address it sends from.
// It holds a password, so it cannot be printed.
pub struct Smtp {
    host: String,
    port: u16,
    security: Security,
    credentials: Option<Credentials>,
    from: Mailbox,
}

#[derive(Clone, Copy, PartialEq)]
enum Security {
    /// Encrypted after the first commands, and never continued without.
    StartTls,
    /// Encrypted from the start.
    Tls,
    /// For a mail server on the same machine or network.
    None,
}

/// What is wrong with the settings. It never holds their values, as one is a password.
#[derive(Debug, thiserror::Error)]
pub enum InvalidSmtp {
    #[error("{0} is not set, but another setting for email needs it")]
    Missing(&'static str),
    #[error("{0} is not right: expected {1}")]
    Wrong(&'static str, &'static str),
    #[error("SMTP_PASSWORD would be sent unencrypted, because SMTP_SECURITY is none")]
    UnencryptedPassword,
    #[error("cannot prepare encrypted connections to the mail server")]
    Tls,
}

impl Smtp {
    /// Reads the settings, each by its name in the environment. An empty one counts as not set. Returns
    /// `None` if none is set: then Warder sends no email.
    pub fn from_settings(
        setting: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<Self>, InvalidSmtp> {
        let setting = |name| setting(name).filter(|value| !value.is_empty());
        let all = [ADDRESS, PORT, SECURITY, USERNAME, PASSWORD, FROM];
        if all.iter().all(|name| setting(name).is_none()) {
            return Ok(None);
        }
        let needed = |name| setting(name).ok_or(InvalidSmtp::Missing(name));

        let host = needed(ADDRESS)?;
        if host.parse::<IpAddr>().is_err() && Host::parse(&host).is_err() {
            let expected = "a host without a port, such as smtp.example.com";
            return Err(InvalidSmtp::Wrong(ADDRESS, expected));
        }
        let port = match setting(PORT) {
            None => 587,
            Some(port) => match port.parse() {
                Ok(port) if port > 0 => port,
                _ => return Err(InvalidSmtp::Wrong(PORT, "a port, such as 587")),
            },
        };
        let security = match setting(SECURITY).as_deref() {
            None if port == 465 => Security::Tls,
            None | Some("starttls") => Security::StartTls,
            Some("tls") => Security::Tls,
            Some("none") => Security::None,
            Some(_) => {
                return Err(InvalidSmtp::Wrong(SECURITY, "starttls, tls or none"));
            }
        };
        let credentials = if setting(USERNAME).is_some() || setting(PASSWORD).is_some() {
            Some(Credentials::new(needed(USERNAME)?, needed(PASSWORD)?))
        } else {
            None
        };
        if credentials.is_some() && security == Security::None {
            return Err(InvalidSmtp::UnencryptedPassword);
        }
        let from = needed(FROM)?.parse().map_err(|_| {
            let expected = "an email address, such as warder@example.com";
            InvalidSmtp::Wrong(FROM, expected)
        })?;
        Ok(Some(Self {
            host,
            port,
            security,
            credentials,
            from,
        }))
    }
}

/// Why an email was not sent, for the log. Mail servers may repeat what they were sent, and that can be
/// the password or a link that lets someone in. So this has only the codes of an answer, never its text.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("the mail server took longer than 10 seconds")]
    TimeIsUp,
    #[error("the email cannot be written: {0}")]
    Unwritable(String),
    #[error("the mail server refused {during}: {codes}")]
    Refused { during: &'static str, codes: String },
    #[error("the mail server's answer to {0} was not understood")]
    NotUnderstood(&'static str),
    #[error("{during} failed: {reason}")]
    Failed {
        during: &'static str,
        reason: String,
    },
}

impl Error {
    fn new(during: &'static str, error: &smtp::Error) -> Self {
        let text = error.source().map(ToString::to_string).unwrap_or_default();
        if let Some(code) = error.status() {
            let mut codes = code.to_string();
            // Such as 5.7.1, which says more than the first code (RFC 3463).
            let is_code = |word: &&str| {
                let mut parts = word.split('.');
                let is_number = |part: &str| {
                    (1..=3).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_digit())
                };
                matches!(parts.next(), Some("4" | "5"))
                    && parts.clone().count() == 2
                    && parts.all(is_number)
            };
            if let Some(more) = text.split_whitespace().next().filter(is_code) {
                codes = format!("{codes} {more}");
            }
            Self::Refused { during, codes }
        } else if error.is_response() {
            Self::NotUnderstood(during)
        } else {
            let reason = text;
            Self::Failed { during, reason }
        }
    }
}

/// Hands emails to the server, each through a connection of its own.
pub struct Sender {
    smtp: Smtp,
    /// What Warder calls itself.
    name: ClientId,
    /// Unless connections are not encrypted.
    tls: Option<TlsParameters>,
}

impl Sender {
    pub async fn new(smtp: Smtp, base_url: &BaseUrl) -> Result<Self, InvalidSmtp> {
        let name = match base_url.host() {
            Host::Domain(name) => ClientId::Domain(name),
            Host::Ipv4(address) => ClientId::Ipv4(address),
            Host::Ipv6(address) => ClientId::Ipv6(address),
        };
        let tls = if smtp.security == Security::None {
            None
        } else {
            let host = smtp.host.clone();
            // Reads the certificates that the system trusts, or those in `SSL_CERT_FILE`.
            let preparing = spawn_blocking(|| TlsParameters::new(host));
            let tls = preparing.await.expect("preparing TLS does not panic");
            Some(tls.map_err(|_| InvalidSmtp::Tls)?)
        };
        Ok(Self { smtp, name, tls })
    }

    /// Returns once the server has accepted the email, with the connection that is still open.
    pub async fn send(&self, email: &Email, now: Timestamp) -> Result<AsyncSmtpConnection, Error> {
        let message = self.write(email, now)?;
        let mut connection = self
            .connect()
            .await
            .map_err(|(step, error)| Error::new(step.during(), &error))?;
        let sent = connection
            .send(message.envelope(), &message.formatted())
            .await;
        sent.map_err(|error| Error::new("the email", &error))?;
        Ok(connection)
    }

    /// Hands `email`, a Notification, to the server through a connection of its own, and says at which step that
    /// failed if it did. Returns the connection that is still open.
    pub async fn send_notification(
        &self,
        email: &Email,
        now: Timestamp,
    ) -> Result<AsyncSmtpConnection, Failure> {
        let message = message(&self.smtp.from, email, now);
        let message = message.map_err(|_| Failure::unusable(Step::Recipient))?;
        let mut connection = self
            .connect()
            .await
            .map_err(|(step, error)| Failure::new(step, &error))?;
        hand_over(&mut connection, &message).await?;
        Ok(connection)
    }

    /// Connects, encrypts and signs in.
    async fn connect(&self) -> Result<AsyncSmtpConnection, (Step, smtp::Error)> {
        let Smtp {
            host,
            port,
            security,
            credentials,
            ..
        } = &self.smtp;
        let (at_start, later) = match security {
            Security::Tls => (self.tls.clone(), None),
            _ => (None, self.tls.clone()),
        };
        let server = (host.as_str(), *port);
        // No time limit of its own: whoever calls this has one.
        let connecting =
            AsyncSmtpConnection::connect_tokio1(server, None, &self.name, at_start, None);
        let mut connection = connecting
            .await
            .map_err(|error| (Step::Connection, error))?;
        if let Some(tls) = later {
            let encrypted = connection.starttls(tls, &self.name).await;
            encrypted.map_err(|error| (Step::Encryption, error))?;
        }
        if let Some(credentials) = credentials {
            let signed_in = connection.auth(DEFAULT_MECHANISMS, credentials).await;
            signed_in.map_err(|error| (Step::SignIn, error))?;
        }
        Ok(connection)
    }

    fn write(&self, email: &Email, now: Timestamp) -> Result<Message, Error> {
        message(&self.smtp.from, email, now).map_err(Error::Unwritable)
    }
}

/// `email`, from `from`, as it is sent. Why it cannot be written, if it cannot.
pub fn message(from: &Mailbox, email: &Email, now: Timestamp) -> Result<Message, String> {
    let to = email
        .to
        .parse()
        .map_err(|_| "its recipient is not an email address".to_owned())?;
    let mut id = [0; 16];
    getrandom::fill(&mut id).expect("the system has random bytes");
    let since_1970 = now.as_second().try_into().unwrap_or_default();
    let date = SystemTime::UNIX_EPOCH + Duration::from_secs(since_1970);
    let message = Message::builder()
        .from(from.clone())
        .to(Mailbox::new(None, to))
        .subject(&email.subject)
        .date(date)
        .message_id(Some(format!("<{}@{}>", hex(&id), from.email.domain())))
        // So that nobody's "I am away" comes back (RFC 3834).
        .raw_header(HeaderValue::new(
            HeaderName::new_from_ascii_str("Auto-Submitted"),
            "auto-generated".to_owned(),
        ))
        .header(ContentType::TEXT_PLAIN)
        .body(email.text.clone());
    message.map_err(|error| error.to_string())
}

/// The steps of handing an email to a mail server. They are stored, so never rename one.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    /// Up to the server's greeting and its answer to Warder's.
    Connection,
    Encryption,
    SignIn,
    Sender,
    Recipient,
    /// The email itself, up to the server's answer that it took it.
    Message,
}

impl Step {
    fn during(self) -> &'static str {
        match self {
            Self::Connection => "the connection",
            Self::Encryption => "encryption",
            Self::SignIn => "the sign-in",
            Self::Sender | Self::Recipient | Self::Message => "the email",
        }
    }
}

/// Why an email was not handed over: at which step, and the server's code if it gave one. Nothing else of its answer,
/// as servers repeat what they were sent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Failure {
    pub step: Step,
    /// `None` if the server did not answer, gave no answer that could be read, or offers nothing that Warder can use.
    pub code: Option<u16>,
    /// Whether the server refused, with a code or by offering nothing that Warder can use. Otherwise its answer was
    /// missing or could not be read.
    pub refused: bool,
}

impl Failure {
    pub fn new(step: Step, error: &smtp::Error) -> Self {
        let code = error
            .status()
            .and_then(|code| code.to_string().parse().ok());
        let refused = code.is_some() || error.is_client();
        Self {
            step,
            code,
            refused,
        }
    }

    /// The server offers nothing that Warder can use at `step`.
    pub fn unusable(step: Step) -> Self {
        Self {
            step,
            code: None,
            refused: true,
        }
    }
}

/// Hands `message` over through `connection`, step by step, so that a refusal of its recipient can be told apart from
/// any other.
pub async fn hand_over(
    connection: &mut AsyncSmtpConnection,
    message: &Message,
) -> Result<(), Failure> {
    let envelope = message.envelope();
    let formatted = message.formatted();
    let info = connection.server_info();
    let mut options = Vec::new();
    let addresses = envelope.from().into_iter().chain(envelope.to());
    if !addresses
        .into_iter()
        .all(|it| AsRef::<str>::as_ref(it).is_ascii())
    {
        if !info.supports_feature(Extension::SmtpUtfEight) {
            return Err(Failure::unusable(Step::Recipient));
        }
        options.push(MailParameter::SmtpUtfEight);
    }
    if !formatted.is_ascii() {
        if !info.supports_feature(Extension::EightBitMime) {
            return Err(Failure::unusable(Step::Message));
        }
        options.push(MailParameter::Body(MailBodyParameter::EightBitMime));
    }
    let sender = Mail::new(envelope.from().cloned(), options);
    let said = connection.command(sender).await;
    said.map_err(|error| Failure::new(Step::Sender, &error))?;
    for to in envelope.to() {
        let said = connection.command(Rcpt::new(to.clone(), Vec::new())).await;
        said.map_err(|error| Failure::new(Step::Recipient, &error))?;
    }
    let said = connection.command(Data).await;
    let said = said.map_err(|error| Failure::new(Step::Message, &error))?;
    let unexpected = Failure {
        step: Step::Message,
        code: None,
        refused: false,
    };
    if said.code().severity != Severity::PositiveIntermediate {
        return Err(unexpected);
    }
    let said = connection.message(&formatted).await;
    let said = said.map_err(|error| Failure::new(Step::Message, &error))?;
    if said.code().severity != Severity::PositiveCompletion {
        return Err(unexpected);
    }
    Ok(())
}
