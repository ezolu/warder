//! Which mail server email goes through now (ADR 0033): the one in the server's environment if any setting for email is
//! there, or else the one that an Operator set in Settings, which can change while Warder runs. Its password is stored
//! encrypted with the Installation key (ADR 0034). If that does not open it, email is off, and what is stored stays, so
//! that putting the right key back brings email back.

use std::sync::Arc;

use jiff::Timestamp;
use rusqlite::{OptionalExtension, Transaction, types::Type};
use serde::Deserialize;

use super::smtp::{InvalidSmtp, Security, Sender, Server, Smtp, is_host, read_port};
use crate::{
    BaseUrl, InstallationKey,
    installation_key::Unopened,
    storage::{self, Storage},
};

/// What the password is encrypted for. It never changes, or no stored one could be opened.
const SETTING: &str = "smtp.password";

/// Where the mail server comes from, for Settings.
#[derive(Clone)]
pub enum Settings {
    /// There is none, so email is off.
    Off,
    /// The server's environment, so the pages cannot change it.
    Environment(Server),
    /// An Operator set it in Settings. With a `trouble`, email is off all the same.
    Saved {
        server: Server,
        trouble: Option<Trouble>,
    },
}

impl Settings {
    /// Why email is off although a mail server is set, if it is.
    pub fn trouble(&self) -> Option<Trouble> {
        match self {
            Self::Saved { trouble, .. } => *trouble,
            Self::Off | Self::Environment(_) => None,
        }
    }
}

/// Why email is off although a mail server is set in Settings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Trouble {
    /// There is no Installation key to open the password with.
    NoKey,
    /// The password was encrypted with another Installation key.
    AnotherKey,
    /// What is stored of the password cannot be opened with any key.
    Damaged,
    /// Encrypted connections cannot be prepared, such as without the system's certificates.
    Encryption,
}

impl Trouble {
    /// What is wrong, and what to do, for a page.
    pub fn explained(self) -> &'static str {
        match self {
            Self::NoKey => {
                "Email is off: the saved password of the mail server is encrypted, and this server has no \
                Installation key to open it with. Set SECRET_KEY_BASE in its environment to the key that it had, or \
                to a new one, and restart Warder. With a new one, enter the password again in Settings then."
            }
            Self::AnotherKey => {
                "Email is off: the saved password of the mail server was encrypted with another Installation key. \
                Put the right key back and restart Warder, or enter the password again in Settings."
            }
            Self::Damaged => {
                "Email is off: the saved password of the mail server is damaged. Enter it again in Settings."
            }
            Self::Encryption => {
                "Email is off: encrypted connections to the mail server cannot be prepared. The server’s log may \
                say why."
            }
        }
    }
}

/// What email goes through now. Cloning it is cheap.
#[derive(Clone)]
pub(super) struct Current {
    pub settings: Arc<Settings>,
    /// `None` while email is off.
    pub sender: Option<Arc<Sender>>,
    /// How often it has changed since the start.
    pub changes: u64,
}

impl Current {
    pub fn fixed(sender: Sender) -> Self {
        Self {
            settings: Arc::new(Settings::Environment(sender.smtp().server.clone())),
            sender: Some(Arc::new(sender)),
            changes: 0,
        }
    }

    /// The mail server that an Operator set, if one did. Nothing that is wrong with it keeps Warder from starting.
    pub async fn load(
        storage: &Storage,
        key: Option<&InstallationKey>,
        base_url: &BaseUrl,
    ) -> Result<Self, storage::Error> {
        let (settings, sender) = match storage.read(stored).await? {
            None => (Settings::Off, None),
            Some((server, sealed)) => match open(&server, sealed, key, base_url).await {
                Ok(sender) => {
                    let trouble = None;
                    (Settings::Saved { server, trouble }, Some(Arc::new(sender)))
                }
                Err(trouble) => {
                    let trouble = Some(trouble);
                    (Settings::Saved { server, trouble }, None)
                }
            },
        };
        Ok(Self {
            settings: Arc::new(settings),
            sender,
            changes: 0,
        })
    }

    /// The mail server that is set in Settings now, and its password if there is one that can be opened.
    pub fn saved(&self) -> Option<(&Server, Option<&str>)> {
        let Settings::Saved { server, .. } = &*self.settings else {
            return None;
        };
        let password = self.sender.as_ref();
        let password = password.and_then(|it| it.smtp().password.as_deref());
        Some((server, password))
    }
}

async fn open(
    server: &Server,
    sealed: Option<Vec<u8>>,
    key: Option<&InstallationKey>,
    base_url: &BaseUrl,
) -> Result<Sender, Trouble> {
    let password = match (sealed, key) {
        (None, _) => None,
        (Some(_), None) => {
            tracing::error!(
                "email is off: there is no Installation key to open the mail server's password with"
            );
            return Err(Trouble::NoKey);
        }
        (Some(sealed), Some(key)) => match key.open(SETTING, &sealed) {
            Ok(password) => Some(password),
            Err(error) => {
                tracing::error!(%error, "email is off: the mail server's password cannot be opened");
                return Err(match error {
                    Unopened::AnotherKey => Trouble::AnotherKey,
                    Unopened::Damaged => Trouble::Damaged,
                });
            }
        },
    };
    let server = server.clone();
    let sender = Sender::new(Smtp { server, password }, base_url).await;
    sender.map_err(|error| {
        tracing::error!(%error, "email is off");
        Trouble::Encryption
    })
}

/// A mail server as it is stored, with its password still encrypted.
type Stored = (Server, Option<Vec<u8>>);

fn stored(main: &Transaction<'_>) -> Result<Option<Stored>, storage::Error> {
    let sql = "SELECT host, port, security, username, from_address, password FROM smtp";
    let unknown = |column, name: &str| {
        rusqlite::Error::InvalidColumnType(column, name.to_owned(), Type::Text)
    };
    let row = main.query_row(sql, [], |row| {
        let security: String = row.get(2)?;
        let from: String = row.get(4)?;
        let server = Server {
            host: row.get(0)?,
            port: row.get(1)?,
            security: Security::from_name(&security).ok_or_else(|| unknown(2, "security"))?,
            username: row.get(3)?,
            from: from.parse().map_err(|_| unknown(4, "from_address"))?,
        };
        Ok((server, row.get(5)?))
    });
    Ok(row.optional()?)
}

/// Stores `smtp` in place of what was there, with its password encrypted.
pub(super) fn store(
    smtp: &Smtp,
    key: &InstallationKey,
) -> impl FnOnce(&Transaction<'_>) -> rusqlite::Result<()> + Send + 'static {
    let server = smtp.server.clone();
    let password = smtp.password.as_ref();
    let sealed = password.map(|password| key.seal(SETTING, password));
    move |main| {
        main.execute(
            "INSERT OR REPLACE INTO smtp (id, host, port, security, username, password, from_address)
            VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6)",
            (
                server.host,
                server.port,
                server.security.name(),
                server.username,
                sealed,
                server.from.to_string(),
            ),
        )?;
        Ok(())
    }
}

/// Lets whatever waits because the mail server failed go at once, as there is another now.
pub(super) fn start_afresh(main: &Transaction<'_>, now: Timestamp) -> rusqlite::Result<()> {
    super::due::try_again(main, now)?;
    crate::notifications::mail_server_changed(main)
}

/// What an Operator types into the form.
// It holds a password, so it cannot be printed.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Typed {
    pub host: String,
    pub port: String,
    pub security: String,
    pub username: String,
    pub password: String,
    pub from: String,
}

/// What is wrong with each field of the form.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Problems {
    pub host: Option<&'static str>,
    pub port: Option<&'static str>,
    pub security: Option<&'static str>,
    pub username: Option<&'static str>,
    pub password: Option<&'static str>,
    pub from: Option<&'static str>,
}

/// Why a mail server was not saved, or email not turned off.
#[derive(Debug, thiserror::Error)]
pub enum ChangeError {
    /// The environment sets it, or there is no Installation key. Settings says so.
    #[error("the mail server cannot be changed in Settings")]
    Closed,
    #[error("something in the form is wrong")]
    Wrong(Problems),
    #[error(transparent)]
    Storage(#[from] storage::Error),
}

impl From<InvalidSmtp> for ChangeError {
    /// Of a mail server whose settings were all right.
    fn from(_: InvalidSmtp) -> Self {
        Self::Wrong(Problems {
            host: Some("This server cannot prepare encrypted connections to that host."),
            ..Problems::default()
        })
    }
}

impl Typed {
    /// Reads what was typed. `saved` is the mail server that is set now, with its password, which is kept only if it goes
    /// to the same server as the same user: otherwise whoever changes the host could have it sent to their own.
    pub(super) fn read(&self, saved: Option<(&Server, Option<&str>)>) -> Result<Smtp, Problems> {
        let mut problems = Problems::default();
        let host = self.host.trim();
        if !is_host(host) {
            problems.host = Some("Enter a host without a port, such as smtp.example.com.");
        }
        let port = read_port(self.port.trim());
        if port.is_none() {
            problems.port = Some("Enter a port from 1 to 65,535, such as 587.");
        }
        let security = Security::from_name(&self.security);
        if security.is_none() {
            problems.security = Some("Choose one of these.");
        }
        let from = self.from.trim().parse().ok();
        if from.is_none() {
            problems.from = Some("Enter an email address, such as warder@example.com.");
        }
        let username = Some(self.username.trim()).filter(|name| !name.is_empty());
        if username.is_none() && !self.password.is_empty() {
            problems.username = Some("Enter the user name for this password too.");
        }
        if username.is_some() && security == Some(Security::None) {
            problems.security = Some(
                "A password is only sent encrypted. Choose STARTTLS or TLS, or leave out the user name and the \
                password.",
            );
        }
        let (Some(port), Some(security), Some(from)) = (port, security, from) else {
            return Err(problems);
        };
        let server = Server {
            host: host.to_owned(),
            port,
            security,
            username: username.map(ToOwned::to_owned),
            from,
        };
        let kept = saved.filter(|(saved, _)| server.takes_the_password_of(saved));
        let password = match (username, &self.password[..], kept) {
            (None, ..) => None,
            (Some(_), "", Some((_, Some(kept)))) => Some(kept.to_owned()),
            (Some(_), "", _) => {
                let had_one = saved.is_some_and(|(saved, _)| saved.username.is_some());
                problems.password = Some(match (had_one, kept) {
                    (true, None) => {
                        "Enter the password again, as the host, the port, the security or the user name changed."
                    }
                    (true, Some(_)) => "Enter the password again.",
                    (false, _) => "Enter the password for this user name.",
                });
                None
            }
            (Some(_), typed, _) => Some(typed.to_owned()),
        };
        match problems == Problems::default() {
            true => Ok(Smtp { server, password }),
            false => Err(problems),
        }
    }
}
