//! What a person who runs the server can tell Warder to do there, such as `warder recover`.
//!
//! A command is run by the running server, which is asked through [`socket`], so that only one process
//! ever writes to the databases (ADR 0011). When no server runs, the command opens the data directory and
//! runs itself. Either way it is [`Command::run`] that does it.

mod socket;

use std::{io, path::PathBuf};

use clap::Subcommand;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

pub use self::socket::Socket;
use crate::{
    BaseUrl, Clock, Config,
    backups::{self, Backups, Restore},
    extension::Core,
    health::Health,
    keeping::Keeping,
    links::Links,
    people::{People, Purpose},
    storage::{self, Storage},
};

/// Every command, as the command line takes it and as it goes through the socket.
#[derive(Debug, Deserialize, Serialize, Subcommand)]
#[serde(rename_all = "snake_case")]
pub enum Command {
    /// Say whether the server runs and is well, as /up does: whether processing gets on with what waits in the
    /// Backlog. It fails if not.
    Status,
    /// Print the code that first-run setup asks for, while the server waits to be set up.
    SetupCode,
    /// Print a link through which a User who cannot sign in sets a new password. It works once, for one
    /// hour.
    Recover {
        /// The User's email address.
        email: String,
    },
    /// Take a backup of everything in the data directory while the server goes on, and print where it is. Those
    /// that the server takes every day are in the directory `backups` there.
    Backup {
        /// The directory to put it in, as a new directory of its own. The server must be able to write there.
        /// [default: the directory backups in the data directory, where backups older than 30 days are deleted]
        directory: Option<PathBuf>,
    },
    /// Restore a backup into the data directory, in the place of what it holds, or into an empty one on another
    /// server. Stop the server first. It starts with all Notifications muted.
    Restore {
        /// The directory of the backup, as `warder backup` printed it.
        backup: PathBuf,
        /// Only for the installer's update, which goes back to the backup that it took when the new version failed:
        /// take over what arrived after it, and leave Notifications as they were.
        #[arg(long, hide = true)]
        after_update: bool,
    },
    /// Only for a server that takes the data directory over from the running one, as ONCE has a new version do: stop,
    /// and take it back if the new one stops first.
    #[command(hide = true)]
    HandOver,
    /// One that the binary's Extension adds, with its arguments in their order.
    #[command(skip)]
    Extension {
        name: String,
        arguments: Vec<String>,
    },
}

/// What commands work with.
#[derive(Clone)]
pub struct Context {
    pub people: People,
    pub links: Links,
    pub backups: Backups,
    /// Whether Warder is well, if this is the running server, and not the command by itself.
    pub health: Option<Health>,
    /// Asks the running server to hand the data directory over, if this is that server.
    pub hand_over: Option<watch::Sender<bool>>,
    /// What an Extension works with, if this is the running server.
    pub core: Option<Core>,
}

/// Why a command was not done, in words for the person who typed it.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no User has the email address {0}")]
    UnknownEmail(String),
    #[error(transparent)]
    Runtime(#[from] io::Error),
    #[error(transparent)]
    Storage(#[from] storage::Error),
    #[error("the backup failed: {0}")]
    Backup(backups::Error),
    #[error("the backup was not restored: {0}")]
    Restore(backups::Error),
    #[error("there is no data of Warder in {0}")]
    NoData(String),
    #[error(
        "{0}, but no server answers there. It may be starting or stopping: try again in a moment"
    )]
    Busy(storage::Error),
    #[error("cannot reach the running server through {path}: {source}")]
    Unreachable { path: String, source: io::Error },
    #[error("the server did not answer, so it may have stopped. Its log may say more")]
    NoAnswer,
    #[error("no server runs on {0}")]
    NotRunning(String),
    #[error(
        "processing is stuck: nothing has left the Backlog for a minute. Self-health says more"
    )]
    Stuck,
    #[error("Warder is already set up, so there is no setup code")]
    AlreadySetUp,
    /// The running server's own words.
    #[error("{0}")]
    Refused(String),
}

impl Command {
    /// Does it, and returns what to print.
    async fn run(self, context: &Context) -> Result<String, Error> {
        match self {
            Self::Status => match &context.health {
                Some(health) if health.is_stuck() => Err(Error::Stuck),
                Some(_) => Ok("Warder runs, and processing gets on.".to_owned()),
                None => Err(Error::NotRunning("the data directory".to_owned())),
            },
            Self::SetupCode => {
                let code = context.people.setup_code().await?;
                let code = code.ok_or(Error::AlreadySetUp)?;
                let setup = context.links.of_installation("/setup");
                let setup = context.links.with_origin(&setup);
                // The installer prints this, and scripts take the code from the last line.
                Ok(format!(
                    "Open {setup} and enter this setup code to create your Organisation.\n{code}"
                ))
            }
            Self::Recover { email } => {
                let link = context
                    .people
                    .create_password_link(&email, Purpose::Recovery);
                let Some(token) = link.await? else {
                    return Err(Error::UnknownEmail(email));
                };
                let link = context.links.set_password(&token);
                let link = context.links.with_origin(&link);
                let first = if context.health.is_some() {
                    ""
                } else {
                    "No server is running, so start it first. If the link does not begin with the address \
                    people open Warder at, run this again with --base-url.\n"
                };
                Ok(format!(
                    "{first}Open this link within one hour to set a new password. It works once.\n{link}"
                ))
            }
            Self::Backup { directory } => {
                let taken = context.backups.take(directory).await;
                let taken = taken.map_err(Error::Backup)?;
                Ok(format!(
                    "Took a backup of {} files with {} MB to {}.",
                    taken.files,
                    taken.bytes.div_ceil(1_000_000),
                    taken.path.display()
                ))
            }
            Self::Restore { .. } => Err(Error::Restore(backups::Error::ServerRuns)),
            Self::HandOver => match &context.hand_over {
                Some(hand_over) => {
                    hand_over.send_replace(true);
                    Ok("The server stops, and hands the data directory over.".to_owned())
                }
                None => Err(Error::NotRunning("the data directory".to_owned())),
            },
            Self::Extension { name, arguments } => match &context.core {
                Some(core) => {
                    let core = core.clone();
                    let answer = core.extension().command(core.clone(), &name, arguments);
                    answer.await.map_err(Error::Refused)
                }
                None => Err(Error::NotRunning("the data directory".to_owned())),
            },
        }
    }
}

/// Has `command` done by the server that runs on the data directory, or does it here if none does.
/// Returns what to print.
pub async fn run(command: Command, config: Config) -> Result<String, Error> {
    let command = match command {
        Command::Restore {
            backup,
            after_update,
        } => return restore(&backup, after_update, &config).await,
        // The server's directory is another than the person's.
        Command::Backup {
            directory: Some(directory),
        } => Command::Backup {
            directory: Some(std::path::absolute(directory)?),
        },
        command => command,
    };
    match socket::ask(&config.data_dir, &command).await? {
        Some(answer) => answer.map_err(Error::Refused),
        None if matches!(
            command,
            Command::Status | Command::SetupCode | Command::HandOver | Command::Extension { .. }
        ) =>
        {
            Err(Error::NotRunning(config.data_dir.display().to_string()))
        }
        None => run_here(command, config).await,
    }
}

/// Asks the server that runs on `data_dir` to hand it over to this process. Returns whether one was there to ask.
pub async fn ask_to_hand_over(data_dir: &std::path::Path) -> Result<bool, Error> {
    match socket::ask(data_dir, &Command::HandOver).await? {
        Some(answer) => answer.map(|_| true).map_err(Error::Refused),
        None => Ok(false),
    }
}

async fn run_here(command: Command, config: Config) -> Result<String, Error> {
    // Opening would create it, in what may be a mistyped directory.
    if !Storage::exists(&config.data_dir)? {
        return Err(Error::NoData(config.data_dir.display().to_string()));
    }
    let clock = Clock::system();
    let storage = Storage::open(&config.data_dir, &clock).map_err(|error| match error {
        storage::Error::InUse(_) => Error::Busy(error),
        error => error.into(),
    })?;
    let base_url = config.base_url;
    let (disk, data_dir) = (config.disk.clone(), config.data_dir.clone());
    let loading = async {
        let keeping = Keeping::load(
            storage.clone(),
            clock.clone(),
            disk.clone(),
            data_dir,
            config.extension.clone(),
        )
        .await?;
        let backups = Backups::load(
            storage.clone(),
            clock.clone(),
            keeping,
            disk,
            config.backups,
        );
        backups.await
    };
    let backups = match loading.await {
        Ok(backups) => backups,
        Err(error) => {
            storage.close().await;
            return Err(error.into());
        }
    };
    let context = Context {
        people: People::new(storage.clone(), clock, config.extension.clone()),
        links: Links::new(
            base_url.unwrap_or_else(|| BaseUrl::of_listener(config.listen)),
            config.extension.organisations().are_many(),
        ),
        backups,
        health: None,
        hand_over: None,
        core: None,
    };
    let result = command.run(&context).await;
    storage.close().await;
    result
}

/// Restores a backup into the data directory, on which no server may run.
async fn restore(
    backup: &std::path::Path,
    after_update: bool,
    config: &Config,
) -> Result<String, Error> {
    let why = match after_update {
        true => Restore::AfterUpdate,
        false => Restore::Copy,
    };
    let restored = backups::restore(backup, &config.data_dir, &Clock::system(), why).await;
    let restored = restored.map_err(Error::Restore)?;
    let taken_at = restored.taken_at.strftime("%Y-%m-%d %H:%M UTC");
    if let Some(taken_over) = restored.taken_over {
        let taken_over = match taken_over {
            Ok(count) => format!("and took over the {count} envelopes that arrived after it"),
            Err(error) => format!("but could not take over what arrived after it: {error}"),
        };
        return Ok(format!(
            "Went back to the backup taken {taken_at} in {}, {taken_over}.",
            config.data_dir.display()
        ));
    }
    Ok(format!(
        "Restored the backup taken {} into {}. All Notifications are muted, so that this copy alerts nobody: \
        resume them in the Organisation's Settings once it is the one in use. Start the server now.",
        taken_at,
        config.data_dir.display()
    ))
}
