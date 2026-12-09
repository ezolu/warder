//! The command line, shared by every binary built on the core.

use std::{
    env, io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::PathBuf,
    process::ExitCode,
    sync::Arc,
};

use clap::{ArgAction, CommandFactory, Parser, builder::BoolishValueParser, error::ErrorKind};
use tokio::signal::unix::{SignalKind, signal};

use crate::{
    AcmeDirectory, BackupSettings, BaseUrl, ChannelHosts, Clock, Config, Outbound, Server, Smtp,
    SystemDisk, Tls,
    commands::{self, Command},
};

/// These are never arguments, because others on the server can see those, and one is a password.
const EMAIL_SETTINGS: &str = "\
Settings for email, only from the environment. Without them, Warder sends none:
  SMTP_ADDRESS         The mail server's host, such as smtp.example.com
  SMTP_PORT            Its port [default: 587]
  SMTP_SECURITY        starttls, tls, or none for a mail server nearby without encryption
                       [default: tls on port 465, otherwise starttls]
  SMTP_USERNAME        Who to sign in as, if the mail server asks for it
  SMTP_PASSWORD        The password for that
  MAILER_FROM_ADDRESS  The address to send from, such as warder@example.com";

/// Where plain HTTP requests are taken if nothing else is set.
const PLAIN: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 3000);

/// Error tracking for applications that use Sentry's SDKs. Without a command, it runs the server.
#[derive(Parser)]
#[command(name = "warder", version, after_help = EMAIL_SETTINGS)]
struct Arguments {
    #[command(subcommand)]
    command: Option<Command>,

    /// The directory that holds everything Warder stores. The server creates it if it is
    /// missing.
    // It is always needed, but clap cannot say so of one that may also come after a command.
    #[arg(long, env = "DATA_DIR", global = true)]
    data_dir: Option<PathBuf>,

    /// The address and port to take plain HTTP requests on, also behind a proxy that serves TLS
    /// [default: 127.0.0.1:3000, unless Warder serves TLS itself]
    #[arg(long, env = "LISTEN_ADDR", global = true)]
    listen: Option<SocketAddr>,

    /// The address people open Warder at, such as https://example.com/warder. Set it when that is
    /// not the address above. It may have a path. If it begins with https and --listen is not set,
    /// Warder serves TLS itself: it gets a certificate and renews it. Ports 80 and 443 of the host
    /// must then lead to this server.
    #[arg(long, env = "BASE_URL", global = true)]
    base_url: Option<BaseUrl>,

    /// Where to take requests over TLS when Warder serves it itself.
    #[arg(
        long,
        env = "TLS_LISTEN_ADDR",
        default_value = "[::]:443",
        global = true
    )]
    tls_listen: SocketAddr,

    /// Where to take the plain HTTP requests that Warder then sends to https. Port 80 of the host
    /// must lead here, because the certificate authority asks there.
    #[arg(
        long,
        env = "REDIRECT_LISTEN_ADDR",
        default_value = "[::]:80",
        global = true
    )]
    redirect_listen: SocketAddr,

    /// The ACME directory of the certificate authority to use then, whose terms you agree to.
    #[arg(
        long,
        env = "ACME_DIRECTORY",
        default_value = AcmeDirectory::LETS_ENCRYPT,
        global = true
    )]
    acme_directory: AcmeDirectory,

    /// What Channels may reach beside public addresses over TLS, with spaces in between. Each is a
    /// host with its port and, after a =, its addresses that are not public, such as
    /// chat.internal:443=10.0.0.5,10.0.0.6. Add the word unencrypted to allow connections
    /// without TLS, as in chat.internal:80=10.0.0.5,unencrypted.
    #[arg(
        long,
        env = "CHANNEL_HOSTS",
        default_value = "",
        hide_default_value = true,
        global = true
    )]
    channel_hosts: ChannelHosts,

    /// Let Channels reach nothing but the hosts and ports in --channel-hosts.
    #[arg(
        long,
        env = "ONLY_CHANNEL_HOSTS",
        value_parser = BoolishValueParser::new(),
        global = true
    )]
    only_channel_hosts: bool,

    /// Whether to take a backup every day into the directory backups in the data directory, and keep those of
    /// the last 30 days. Set it to false where something else takes backups, as ONCE does.
    #[arg(
        long,
        env = "DAILY_BACKUPS",
        default_value_t = true,
        action = ArgAction::Set,
        value_parser = BoolishValueParser::new(),
        global = true
    )]
    daily_backups: bool,

    /// How many MB a second a backup may write at most, so that it leaves the disk to what SDKs send, such as 32
    /// or 0.5. 0 is no limit.
    #[arg(long, env = "BACKUP_SPEED", default_value_t = 32.0, global = true)]
    backup_speed: f64,
}

/// Reads the arguments and the environment, and does the command that they name. If there is none, it
/// runs the server until it is told to stop.
pub fn run() -> ExitCode {
    let arguments = Arguments::parse();
    let Some(data_dir) = arguments.data_dir else {
        let missing = "set the data directory with --data-dir or DATA_DIR";
        let error = Arguments::command().error(ErrorKind::MissingRequiredArgument, missing);
        error.exit();
    };
    let is_https = arguments.base_url.as_ref().is_some_and(BaseUrl::is_https);
    let (listen, tls) = match arguments.listen {
        Some(listen) => (listen, None),
        None if is_https => {
            let tls = Tls {
                redirect_from: arguments.redirect_listen,
                directory: arguments.acme_directory,
                trusted: None,
            };
            (arguments.tls_listen, Some(tls))
        }
        None => (PLAIN, None),
    };
    let config = Config {
        data_dir,
        listen,
        tls,
        base_url: arguments.base_url,
        // Only the server sends email, and reads the settings for it.
        smtp: None,
        outbound: Outbound {
            hosts: arguments.channel_hosts,
            only_listed: arguments.only_channel_hosts,
            ..Outbound::default()
        },
        disk: Arc::new(SystemDisk),
        backups: BackupSettings {
            daily: arguments.daily_backups,
            speed: (arguments.backup_speed > 0.0).then_some((arguments.backup_speed * 1e6) as u64),
        },
    };
    match arguments.command {
        Some(command) => run_command(command, config),
        None => run_server(config),
    }
}

/// Prints for a person, and logs nothing: what matters later, the server logs.
fn run_command(command: Command, config: Config) -> ExitCode {
    let result = tokio::runtime::Runtime::new()
        .map_err(Into::into)
        .and_then(|runtime| runtime.block_on(commands::run(command, config)));
    match result {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run_server(config: Config) -> ExitCode {
    tracing_subscriber::fmt()
        .json()
        .with_writer(io::stdout)
        .init();

    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => return failed(&error),
    };
    let result = runtime.block_on(serve(config));
    // A request that outlasted the time to stop must not keep the process alive.
    runtime.shutdown_background();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => failed(error.as_ref()),
    }
}

async fn serve(mut config: Config) -> Result<(), Box<dyn std::error::Error>> {
    let setting = |name: &str| Some(env::var_os(name)?.to_string_lossy().into_owned());
    config.smtp = Smtp::from_settings(setting)?;

    // Listen for signals first, so that one sent during the start still stops it cleanly.
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;

    let server = Server::start(config, Clock::system()).await?;
    let redirects_from = server.redirects_from().map(tracing::field::display);
    tracing::info!(address = %server.address(), redirects_from, "listening");
    tokio::select! {
        _ = terminate.recv() => {}
        _ = interrupt.recv() => {}
    }
    tracing::info!("stopping");
    server.stop().await;
    tracing::info!("stopped");
    Ok(())
}

fn failed(error: &dyn std::error::Error) -> ExitCode {
    tracing::error!(%error, "failed");
    ExitCode::FAILURE
}
