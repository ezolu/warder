//! The command line, shared by every binary built on the core.

use std::{io, net::SocketAddr, path::PathBuf, process::ExitCode};

use clap::Parser;
use tokio::signal::unix::{SignalKind, signal};

use crate::{BaseUrl, Clock, Config, Server};

/// Error tracking for applications that use Sentry's SDKs.
#[derive(Parser)]
#[command(name = "warder", version)]
struct Arguments {
    /// The directory that holds everything Warder stores. Created if it is missing.
    #[arg(long, env = "DATA_DIR")]
    data_dir: PathBuf,

    /// The address and port to take HTTP requests on.
    #[arg(long, env = "LISTEN_ADDR", default_value = "127.0.0.1:3000")]
    listen: SocketAddr,

    /// The address people open Warder at, such as https://example.com/warder. Set it when that is
    /// not the address above, as behind a proxy. It may have a path.
    #[arg(long, env = "BASE_URL")]
    base_url: Option<BaseUrl>,
}

/// Reads the arguments and the environment, and runs the server until it is told to stop.
pub fn run() -> ExitCode {
    let arguments = Arguments::parse();
    tracing_subscriber::fmt()
        .json()
        .with_writer(io::stdout)
        .init();

    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => return failed(&error),
    };
    let result = runtime.block_on(serve(Config {
        data_dir: arguments.data_dir,
        listen: arguments.listen,
        base_url: arguments.base_url,
    }));
    // A request that outlasted the time to stop must not keep the process alive.
    runtime.shutdown_background();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => failed(error.as_ref()),
    }
}

async fn serve(config: Config) -> Result<(), Box<dyn std::error::Error>> {
    // Listen for signals first, so that one sent during the start still stops it cleanly.
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;

    let server = Server::start(config, Clock::system()).await?;
    tracing::info!(address = %server.address(), "listening");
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
