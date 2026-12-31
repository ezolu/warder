//! The command line, shared by every binary built on the core.

use std::{
    env, io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
};

use clap::{
    ArgAction, CommandFactory, FromArgMatches, Parser, builder::BoolishValueParser,
    error::ErrorKind,
};
use tokio::{
    signal::unix::{SignalKind, signal},
    task::spawn_blocking,
};

use crate::{
    AcmeDirectory, BackupSettings, BaseUrl, ChannelHosts, Clock, Config, Outbound, Server, Smtp,
    StartError, SystemDisk, Tls, TrustedProxies,
    commands::{self, Command},
    extension::{Extension, NoExtension},
    storage::{self, Turn},
};

/// These are never arguments, because others on the server can see those, and some are secrets.
const ENVIRONMENT_SETTINGS: &str = "\
Settings for email, only from the environment. Without any of them, an Operator can set the mail
server in Settings, and if one is set here, all are taken from here:
  SMTP_ADDRESS         The mail server's host, such as smtp.example.com
  SMTP_PORT            Its port [default: 587]
  SMTP_SECURITY        starttls, tls, or none for a mail server nearby without encryption
                       [default: tls on port 465, otherwise starttls]
  SMTP_USERNAME        Who to sign in as, if the mail server asks for it
  SMTP_PASSWORD        The password for that
  MAILER_FROM_ADDRESS  The address to send from, such as warder@example.com

The code that first-run setup asks for, also only from the environment:
  SETUP_CODE           At least 16 letters and digits [default: one made up at each start,
                       which `warder setup-code` shows]

The Installation key, also only from the environment. It encrypts the secrets that are entered on
Warder's pages, and all else works without it:
  SECRET_KEY_BASE      At least 32 characters, which stay the same. Keep them apart from the
                       backups";

/// Where plain HTTP requests are taken if nothing else is set.
const PLAIN: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 3000);

/// Error tracking for applications that use Sentry's SDKs. Without a command, it runs the server.
#[derive(Parser)]
#[command(name = "warder", version, after_help = ENVIRONMENT_SETTINGS)]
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

    /// The addresses of the proxies in front, or their networks, such as 127.0.0.1 or 10.0.0.0/8, with spaces in
    /// between. A request over plain HTTP from one of them is from the last address in its X-Forwarded-For that is
    /// not one of them. From any other address, the header counts for nothing.
    #[arg(
        long,
        env = "TRUSTED_PROXIES",
        default_value = "",
        hide_default_value = true,
        global = true
    )]
    trusted_proxies: TrustedProxies,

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

    /// If another server runs on the data directory, have it hand the data directory over, and go on in its place.
    /// The image for ONCE sets it, because ONCE starts a new version beside the old one and stops that only once the
    /// new one answers /up. A server that handed over takes the data directory back if the new one stops first.
    #[arg(
        long,
        env = "TAKE_OVER",
        hide = true,
        value_parser = BoolishValueParser::new(),
        global = true
    )]
    take_over: bool,
}

/// Reads the arguments and the environment, and does the command that they name. If there is none, it
/// runs the server until it is told to stop.
pub fn run() -> ExitCode {
    run_with(Arc::new(NoExtension))
}

/// The same, for a binary built on the core that passes `extension` (ADR 0017).
pub fn run_with(extension: Arc<dyn Extension>) -> ExitCode {
    let mut arguments = parse(&extension, env::args_os()).unwrap_or_else(|error| error.exit());
    let Some(data_dir) = arguments.data_dir.clone() else {
        missing_data_dir().exit();
    };
    let command = arguments.command.take();
    // A server that hands the data directory over and takes it back starts again, with the same settings.
    let config = || config(&arguments, &data_dir, &extension);
    match command {
        Some(command) => run_command(command, config()),
        None => run_server(config, arguments.take_over),
    }
}

/// Does what [`run_with`] does for the command in `arguments`, which begin with the name of the program, and returns what
/// it prints: what the command answers, or `--help`, or as an `Err`, why it was not done. A binary built on the core can
/// test its commands with it.
pub async fn run_command_with(
    extension: Arc<dyn Extension>,
    arguments: impl IntoIterator<Item = impl Into<std::ffi::OsString> + Clone>,
) -> Result<String, String> {
    let mut arguments = match parse(&extension, arguments) {
        Ok(arguments) => arguments,
        Err(help)
            if matches!(
                help.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) =>
        {
            return Ok(help.to_string());
        }
        Err(error) => return Err(error.to_string()),
    };
    let data_dir = arguments.data_dir.clone();
    let data_dir = data_dir.ok_or_else(|| missing_data_dir().render().to_string())?;
    let Some(command) = arguments.command.take() else {
        return Err("name a command".to_owned());
    };
    let config = config(&arguments, &data_dir, &extension);
    commands::run(command, config)
        .await
        .map_err(|error| error.to_string())
}

fn missing_data_dir() -> clap::Error {
    let missing = "set the data directory with --data-dir or DATA_DIR";
    Arguments::command().error(ErrorKind::MissingRequiredArgument, missing)
}

/// Reads `arguments` with the commands that `extension` adds.
fn parse(
    extension: &Arc<dyn Extension>,
    arguments: impl IntoIterator<Item = impl Into<std::ffi::OsString> + Clone>,
) -> Result<Arguments, clap::Error> {
    let added = extension.commands();
    let mut command = Arguments::command();
    for info in added {
        assert!(
            command.find_subcommand(info.name).is_none(),
            "the Extension's command {} is one of the core's",
            info.name
        );
        let mut subcommand = clap::Command::new(info.name).about(info.about);
        for argument in info.arguments {
            let argument = clap::Arg::new(argument.name)
                .help(argument.help)
                .required(true);
            subcommand = subcommand.arg(argument);
        }
        command = command.subcommand(subcommand);
    }
    let mut matches = command.try_get_matches_from(arguments)?;
    let info = match matches.subcommand_name() {
        Some(name) => added.iter().find(|info| info.name == name),
        None => None,
    };
    // The core's own do not know it.
    let of_extension = info.and_then(|info| Some((info, matches.remove_subcommand()?.1)));
    let mut arguments = Arguments::from_arg_matches_mut(&mut matches)?;
    if let Some((info, mut matches)) = of_extension {
        let mut given = Vec::new();
        for argument in info.arguments {
            let value = matches.remove_one::<String>(argument.name);
            given.push(value.expect("clap requires each"));
        }
        arguments.command = Some(Command::Extension {
            name: info.name.to_owned(),
            arguments: given,
        });
    }
    Ok(arguments)
}

/// The settings of a server or a command, from `arguments`.
fn config(arguments: &Arguments, data_dir: &Path, extension: &Arc<dyn Extension>) -> Config {
    let is_https = arguments.base_url.as_ref().is_some_and(BaseUrl::is_https);
    let (listen, tls) = match arguments.listen {
        Some(listen) => (listen, None),
        None if is_https => {
            let tls = Tls {
                redirect_from: arguments.redirect_listen,
                directory: arguments.acme_directory.clone(),
                trusted: None,
            };
            (arguments.tls_listen, Some(tls))
        }
        None => (PLAIN, None),
    };
    Config {
        data_dir: data_dir.to_owned(),
        listen,
        tls,
        base_url: arguments.base_url.clone(),
        // Only the server sends email, is set up and encrypts, and reads the settings for these.
        smtp: None,
        setup_code: None,
        installation_key: None,
        outbound: Outbound {
            hosts: arguments.channel_hosts.clone(),
            only_listed: arguments.only_channel_hosts,
            ..Outbound::default()
        },
        trusted_proxies: arguments.trusted_proxies.clone(),
        disk: Arc::new(SystemDisk),
        backups: BackupSettings {
            daily: arguments.daily_backups,
            speed: (arguments.backup_speed > 0.0).then_some((arguments.backup_speed * 1e6) as u64),
        },
        extension: extension.clone(),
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

fn run_server(config: impl Fn() -> Config, take_over: bool) -> ExitCode {
    tracing_subscriber::fmt()
        .json()
        .with_writer(io::stdout)
        .init();

    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => return failed(&error),
    };
    let result = runtime.block_on(serve(config, take_over));
    // A request that outlasted the time to stop must not keep the process alive, nor a thread that waits for the
    // data directory.
    runtime.shutdown_background();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => failed(error.as_ref()),
    }
}

type Failure = Box<dyn std::error::Error>;

async fn serve(config: impl Fn() -> Config, take_over: bool) -> Result<(), Failure> {
    let with_environment = || -> Result<Config, Failure> {
        let setting = |name: &str| Some(env::var_os(name)?.to_string_lossy().into_owned());
        let mut config = config();
        config.smtp = Smtp::from_settings(setting)?;
        let secret = |name| setting(name).filter(|value| !value.is_empty());
        let code = secret("SETUP_CODE").map(|code| code.parse());
        config.setup_code = code.transpose()?;
        let key = secret("SECRET_KEY_BASE").map(|key| key.parse());
        config.installation_key = key.transpose()?;
        Ok(config)
    };
    with_environment()?;
    let data_dir = config().data_dir;

    // Listen for signals first, so that one sent during the start still stops it cleanly.
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;

    let mut server = match Server::start(with_environment()?, Clock::system()).await {
        Err(StartError::Storage(storage::Error::InUse(_))) if take_over => {
            tracing::info!("taking the data directory over from the server that runs on it");
            tokio::select! {
                taken = take_over_from_another(&data_dir, &with_environment) => taken?,
                _ = terminate.recv() => return Ok(()),
                _ = interrupt.recv() => return Ok(()),
            }
        }
        started => started?,
    };
    loop {
        let redirects_from = server.redirects_from().map(tracing::field::display);
        tracing::info!(address = %server.address(), redirects_from, "listening");
        let handing_over = tokio::select! {
            _ = terminate.recv() => false,
            _ = interrupt.recv() => false,
            () = server.asked_to_hand_over() => true,
        };
        if !handing_over {
            tracing::info!("stopping");
            server.stop().await;
            tracing::info!("stopped");
            return Ok(());
        }
        tracing::info!("handing over the data directory to another server");
        server.stop().await;
        tracing::info!("handed over");
        server = tokio::select! {
            taken = take_back(&data_dir, &with_environment) => taken?,
            _ = terminate.recv() => return Ok(()),
            _ = interrupt.recv() => return Ok(()),
        };
        tracing::info!("took the data directory back, because the server it was handed to stopped");
    }
}

/// Has the server that runs on the data directory hand it over, and starts on it.
async fn take_over_from_another(
    data_dir: &Path,
    config: &impl Fn() -> Result<Config, Failure>,
) -> Result<Server, Failure> {
    let turn = blocking(data_dir, Turn::take).await?;
    loop {
        // Something that is not a running server may have it, such as one that starts or a command: wait for it.
        commands::ask_to_hand_over(data_dir).await?;
        blocking(data_dir, storage::wait_until_free).await?;
        match Server::start(config()?, Clock::system()).await {
            // Another that was not handed over to was quicker: it is asked now.
            Err(StartError::Storage(storage::Error::InUse(_))) => {}
            started => {
                drop(turn);
                return Ok(started?);
            }
        }
    }
}

/// Waits until the server that the data directory was handed to has it, and starts on it again if that one stops.
async fn take_back(
    data_dir: &Path,
    config: &impl Fn() -> Result<Config, Failure>,
) -> Result<Server, Failure> {
    // The other server has the turn until it has started.
    let turn = blocking(data_dir, Turn::take).await?;
    loop {
        blocking(data_dir, storage::wait_until_free).await?;
        match Server::start(config()?, Clock::system()).await {
            // One that was started without being handed the data directory was quicker. That is not asked to hand it
            // back, or two servers would hand it to each other for ever.
            Err(StartError::Storage(storage::Error::InUse(_))) => {}
            started => {
                drop(turn);
                return Ok(started?);
            }
        }
    }
}

/// Runs `wait` on the data directory on a thread of its own, as it blocks.
async fn blocking<T: Send + 'static>(
    data_dir: &Path,
    wait: fn(&Path) -> Result<T, storage::Error>,
) -> Result<T, storage::Error> {
    let data_dir = data_dir.to_owned();
    let waiting = spawn_blocking(move || wait(&data_dir));
    waiting
        .await
        .expect("waiting for the data directory panicked")
}

fn failed(error: &dyn std::error::Error) -> ExitCode {
    tracing::error!(%error, "failed");
    ExitCode::FAILURE
}
