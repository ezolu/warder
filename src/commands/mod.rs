//! What a person who runs the server can tell Warder to do there, such as `warder recover`.
//!
//! A command is run by the running server, which is asked through [`socket`], so that only one process
//! ever writes to the databases (ADR 0011). When no server runs, the command opens the data directory and
//! runs itself. Either way it is [`Command::run`] that does it.

mod socket;

use std::io;

use clap::Subcommand;
use serde::{Deserialize, Serialize};

pub use self::socket::Socket;
use crate::{
    BaseUrl, Clock, Config,
    links::Links,
    people::{People, Purpose},
    storage::{self, Storage},
};

/// Every command, as the command line takes it and as it goes through the socket.
#[derive(Debug, Deserialize, Serialize, Subcommand)]
#[serde(rename_all = "snake_case")]
pub enum Command {
    /// Print a link through which a User who cannot sign in sets a new password. It works once, for one
    /// hour.
    Recover {
        /// The User's email address.
        email: String,
    },
}

/// What commands work with.
#[derive(Clone)]
pub struct Context {
    pub people: People,
    pub links: Links,
    /// Whether this is the running server, and not the command by itself.
    pub server_runs: bool,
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
    /// The running server's own words.
    #[error("{0}")]
    Refused(String),
}

impl Command {
    /// Does it, and returns what to print.
    async fn run(self, context: &Context) -> Result<String, Error> {
        match self {
            Self::Recover { email } => {
                let link = context
                    .people
                    .create_password_link(&email, Purpose::Recovery);
                let Some(token) = link.await? else {
                    return Err(Error::UnknownEmail(email));
                };
                let link = context.links.set_password(&token);
                let link = context.links.with_origin(&link);
                let first = if context.server_runs {
                    ""
                } else {
                    "No server is running, so start it first. If the link does not begin with the address \
                    people open Warder at, run this again with --base-url.\n"
                };
                Ok(format!(
                    "{first}Open this link within one hour to set a new password. It works once.\n{link}"
                ))
            }
        }
    }
}

/// Has `command` done by the server that runs on the data directory, or does it here if none does.
/// Returns what to print.
pub async fn run(command: Command, config: Config) -> Result<String, Error> {
    match socket::ask(&config.data_dir, &command).await? {
        Some(answer) => answer.map_err(Error::Refused),
        None => run_here(command, config).await,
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
    let context = Context {
        people: People::new(storage.clone(), clock),
        links: Links::new(base_url.unwrap_or_else(|| BaseUrl::of_listener(config.listen))),
        server_runs: false,
    };
    let result = command.run(&context).await;
    storage.close().await;
    result
}
