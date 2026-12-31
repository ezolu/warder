//! The installation's SMTP server: its settings, and how one email is handed to it.

use std::{
    error::Error as _,
    fmt,
    net::IpAddr,
    sync::Mutex,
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
    pub(super) server: Server,
    /// It is there exactly if the server has a user name, and then connections are encrypted.
    pub(super) password: Option<String>,
}

/// All of an [`Smtp`] but its password, so that a page can show it.
#[derive(Clone)]
pub struct Server {
    pub host: String,
    pub port: u16,
    pub security: Security,
    /// Who to sign in as, if the server asks for it.
    pub username: Option<String>,
    pub from: Mailbox,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Security {
    /// Encrypted after the first commands, and never continued without.
    StartTls,
    /// Encrypted from the start.
    Tls,
    /// For a mail server on the same machine or network.
    None,
}

impl Security {
    pub const ALL: [Self; 3] = [Self::StartTls, Self::Tls, Self::None];

    /// As it is set in the environment, stored and sent by a form. Never rename one.
    pub fn name(self) -> &'static str {
        match self {
            Self::StartTls => "starttls",
            Self::Tls => "tls",
            Self::None => "none",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|it| it.name() == name)
    }
}

impl Server {
    /// Whether a password for `other` may be sent to this one too: only if nothing changed that decides who gets it,
    /// and as whom.
    pub(super) fn takes_the_password_of(&self, other: &Self) -> bool {
        let signs_in = |it: &Self| (it.host.clone(), it.port, it.security, it.username.clone());
        signs_in(self) == signs_in(other)
    }
}

/// Whether `host` can be that of a mail server: a name or an IP address, without a port.
pub(super) fn is_host(host: &str) -> bool {
    host.parse::<IpAddr>().is_ok() || Host::parse(host).is_ok()
}

pub(super) fn read_port(port: &str) -> Option<u16> {
    port.parse().ok().filter(|port| *port > 0)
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
        if !is_host(&host) {
            let expected = "a host without a port, such as smtp.example.com";
            return Err(InvalidSmtp::Wrong(ADDRESS, expected));
        }
        let port = match setting(PORT) {
            None => 587,
            Some(port) => {
                read_port(&port).ok_or(InvalidSmtp::Wrong(PORT, "a port, such as 587"))?
            }
        };
        let security = match setting(SECURITY).as_deref() {
            None if port == 465 => Security::Tls,
            None => Security::StartTls,
            Some(name) => Security::from_name(name)
                .ok_or(InvalidSmtp::Wrong(SECURITY, "starttls, tls or none"))?,
        };
        let (username, password) = if setting(USERNAME).is_some() || setting(PASSWORD).is_some() {
            (Some(needed(USERNAME)?), Some(needed(PASSWORD)?))
        } else {
            (None, None)
        };
        if password.is_some() && security == Security::None {
            return Err(InvalidSmtp::UnencryptedPassword);
        }
        let from = needed(FROM)?.parse().map_err(|_| {
            let expected = "an email address, such as warder@example.com";
            InvalidSmtp::Wrong(FROM, expected)
        })?;
        let server = Server {
            host,
            port,
            security,
            username,
            from,
        };
        Ok(Some(Self { server, password }))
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
            let codes = match EnhancedCode::at_the_start_of(&text) {
                Some(more) => format!("{code} {more}"),
                None => code.to_string(),
            };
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
        let tls = if smtp.server.security == Security::None {
            None
        } else {
            let host = smtp.server.host.clone();
            // Reads the certificates that the system trusts, or those in `SSL_CERT_FILE`.
            let preparing = spawn_blocking(|| TlsParameters::new(host));
            let tls = preparing.await.expect("preparing TLS does not panic");
            Some(tls.map_err(|_| InvalidSmtp::Tls)?)
        };
        Ok(Self { smtp, name, tls })
    }

    pub(super) fn smtp(&self) -> &Smtp {
        &self.smtp
    }

    /// Returns once the server has accepted the email, with the connection that is still open.
    pub async fn send(&self, email: &Email, now: Timestamp) -> Result<AsyncSmtpConnection, Error> {
        let message = self.write(email, now)?;
        let mut connection = self
            .connect(&Reached::default())
            .await
            .map_err(|(step, error)| Error::new(step.during(), &error))?;
        let sent = connection
            .send(message.envelope(), &message.formatted())
            .await;
        sent.map_err(|error| Error::new("the email", &error))?;
        Ok(connection)
    }

    /// Hands `email` to the server through a connection of its own, and says at which step that failed if it did. Returns
    /// the connection that is still open. `reached` follows it.
    pub async fn send_in_steps(
        &self,
        email: &Email,
        now: Timestamp,
        reached: &Reached,
    ) -> Result<AsyncSmtpConnection, Failure> {
        let message = message(&self.smtp.server.from, email, now);
        let message = message.map_err(|_| Failure::unusable(Step::Recipient))?;
        let mut connection = self
            .connect(reached)
            .await
            .map_err(|(step, error)| Failure::new(step, &error))?;
        hand_over(&mut connection, &message, reached).await?;
        Ok(connection)
    }

    /// Connects, encrypts and signs in.
    async fn connect(&self, reached: &Reached) -> Result<AsyncSmtpConnection, (Step, smtp::Error)> {
        let Smtp { server, password } = &self.smtp;
        let Server {
            host,
            port,
            security,
            username,
            ..
        } = server;
        let (at_start, later) = match security {
            Security::Tls => (self.tls.clone(), None),
            _ => (None, self.tls.clone()),
        };
        let server = (host.as_str(), *port);
        // No time limit of its own: whoever calls this has one.
        let connecting =
            AsyncSmtpConnection::connect_tokio1(server, None, &self.name, at_start, None);
        let mut connection =
            connecting
                .await
                .map_err(|error| match is_about_encryption(&error) {
                    true => (Step::Encryption, error),
                    false => (Step::Connection, error),
                })?;
        if let Some(tls) = later {
            reached.set(Step::Encryption);
            let encrypted = connection.starttls(tls, &self.name).await;
            encrypted.map_err(|error| (Step::Encryption, error))?;
        }
        if let (Some(username), Some(password)) = (username, password) {
            reached.set(Step::SignIn);
            let credentials = Credentials::new(username.clone(), password.clone());
            let signed_in = connection.auth(DEFAULT_MECHANISMS, &credentials).await;
            signed_in.map_err(|error| (Step::SignIn, error))?;
        }
        Ok(connection)
    }

    fn write(&self, email: &Email, now: Timestamp) -> Result<Message, Error> {
        message(&self.smtp.server.from, email, now).map_err(Error::Unwritable)
    }
}

/// Whether `error`, of a connection that is encrypted from the start, came once the server was reached, as of a
/// certificate that is not trusted. lettre says only by this which of the two failed: it wraps its own error once more.
fn is_about_encryption(error: &smtp::Error) -> bool {
    error.source().is_some_and(|it| it.is::<smtp::Error>())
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

    /// What a mail server was asked at this step, as in "refused {}".
    pub fn asked(self) -> &'static str {
        match self {
            Self::Connection => "the connection",
            Self::Encryption => "to encrypt the connection",
            Self::SignIn => "the sign-in",
            Self::Sender => "the sender",
            Self::Recipient => "the recipient",
            Self::Message => "the email",
        }
    }

    /// The step itself, as in "at {}".
    pub fn named(self) -> &'static str {
        match self {
            Self::Encryption => "the encryption of the connection",
            step => step.asked(),
        }
    }
}

/// The step that an attempt is at, for whoever ends one that takes too long.
pub struct Reached(Mutex<Step>);

impl Default for Reached {
    fn default() -> Self {
        Self(Mutex::new(Step::Connection))
    }
}

impl Reached {
    fn set(&self, step: Step) {
        *self.0.lock().expect("nothing panics while it is held") = step;
    }

    pub fn step(&self) -> Step {
        *self.0.lock().expect("nothing panics while it is held")
    }
}

/// Such as 5.7.1, which says more than the first code of an answer (RFC 3463).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EnhancedCode(u16, u16, u16);

impl EnhancedCode {
    /// The one that `text` of an answer starts with. Only numbers are ever taken from it, as servers repeat what they
    /// were sent.
    fn at_the_start_of(text: &str) -> Option<Self> {
        let mut parts = text.split_whitespace().next()?.split('.').map(|part| {
            let is_number = part.len() <= 3 && part.bytes().all(|byte| byte.is_ascii_digit());
            part.parse().ok().filter(|_| is_number)
        });
        let code = Self(parts.next()??, parts.next()??, parts.next()??);
        (matches!(code.0, 4 | 5) && parts.next().is_none()).then_some(code)
    }
}

impl fmt::Display for EnhancedCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// Why an email was not handed over: at which step, and the server's codes if it gave any. Nothing else of its answer,
/// as servers repeat what they were sent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Failure {
    pub step: Step,
    /// `None` if the server did not answer, gave no answer that could be read, or offers nothing that Warder can use.
    pub code: Option<u16>,
    /// What the server added to its code, if it did.
    pub enhanced: Option<EnhancedCode>,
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
        let text = error.source().map(ToString::to_string);
        let enhanced = text.filter(|_| code.is_some());
        Self {
            step,
            code,
            enhanced: enhanced.and_then(|text| EnhancedCode::at_the_start_of(&text)),
            refused,
        }
    }

    /// The server offers nothing that Warder can use at `step`.
    pub fn unusable(step: Step) -> Self {
        Self {
            step,
            code: None,
            enhanced: None,
            refused: true,
        }
    }

    /// The server's answer at `step` was missing, or could not be read.
    pub fn unanswered(step: Step) -> Self {
        Self {
            refused: false,
            ..Self::unusable(step)
        }
    }

    /// What happened, for a page or an email.
    pub fn explained(self) -> String {
        let Self {
            step,
            code,
            enhanced,
            refused,
        } = self;
        match (code, enhanced) {
            (Some(code), Some(more)) => {
                let asked = step.asked();
                format!("The mail server refused {asked} with the code {code} {more}.")
            }
            (Some(code), None) => {
                let asked = step.asked();
                format!("The mail server refused {asked} with the code {code}.")
            }
            (None, _) if refused => {
                let named = step.named();
                format!("The mail server offers nothing that Warder can use for {named}.")
            }
            (None, _) => match step {
                Step::Connection => "Warder could not connect to the mail server.".to_owned(),
                Step::Encryption => {
                    "The connection to the mail server could not be encrypted.".to_owned()
                }
                step => {
                    let named = step.named();
                    format!("The mail server gave no answer that Warder could read, at {named}.")
                }
            },
        }
    }
}

/// Hands `message` over through `connection`, step by step, so that a refusal of its recipient can be told apart from
/// any other. `reached` follows it.
pub async fn hand_over(
    connection: &mut AsyncSmtpConnection,
    message: &Message,
    reached: &Reached,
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
    reached.set(Step::Sender);
    let sender = Mail::new(envelope.from().cloned(), options);
    let said = connection.command(sender).await;
    said.map_err(|error| Failure::new(Step::Sender, &error))?;
    reached.set(Step::Recipient);
    for to in envelope.to() {
        let said = connection.command(Rcpt::new(to.clone(), Vec::new())).await;
        said.map_err(|error| Failure::new(Step::Recipient, &error))?;
    }
    reached.set(Step::Message);
    let said = connection.command(Data).await;
    let said = said.map_err(|error| Failure::new(Step::Message, &error))?;
    let unexpected = Failure::unanswered(Step::Message);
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
