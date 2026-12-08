//! Runs the whole server in the test's own process.

use std::{net::SocketAddr, path::Path};

use tempfile::TempDir;
use warder::{Config, ManualClock, Server};

use super::soon;

/// The real server over real HTTP, on a data directory of its own, with a clock the test moves.
pub struct TestServer {
    /// Time stands still until the test moves it. It goes on from there over a restart.
    pub clock: ManualClock,
    data_dir: TempDir,
    server: Server,
}

impl TestServer {
    /// Starts a server on an empty data directory, at 2030-01-01 00:00 UTC, a Tuesday.
    pub async fn start() -> Self {
        let clock = ManualClock::new("2030-01-01T00:00:00Z".parse().unwrap());
        let data_dir = tempfile::tempdir().unwrap();
        Self::start_on(data_dir, clock).await
    }

    async fn start_on(data_dir: TempDir, clock: ManualClock) -> Self {
        let config = Config {
            data_dir: data_dir.path().to_owned(),
            listen: "127.0.0.1:0".parse().unwrap(),
        };
        let server = Server::start(config, clock.clock()).await.unwrap();
        Self {
            clock,
            data_dir,
            server,
        }
    }

    pub fn address(&self) -> SocketAddr {
        self.server.address()
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.address())
    }

    pub fn data_dir(&self) -> &Path {
        self.data_dir.path()
    }

    pub async fn stop(self) -> Stopped {
        soon(self.server.stop()).await;
        Stopped {
            clock: self.clock,
            data_dir: self.data_dir,
        }
    }
}

/// A stopped server, whose clock can still be moved before it starts again.
pub struct Stopped {
    pub clock: ManualClock,
    data_dir: TempDir,
}

impl Stopped {
    /// Starts a server again on the same data directory and clock.
    pub async fn start(self) -> TestServer {
        TestServer::start_on(self.data_dir, self.clock).await
    }
}
