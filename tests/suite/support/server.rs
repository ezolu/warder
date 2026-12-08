//! Runs the whole server in the test's own process.

use std::{net::SocketAddr, path::Path};

use tempfile::TempDir;
use warder::{
    Config, ManualClock, Server,
    storage::{Error, Storage},
};

use super::soon;

/// The real server over real HTTP, on a data directory of its own, with a clock the test moves.
pub struct TestServer {
    /// Time stands still until the test moves it. It goes on from there over a restart.
    pub clock: ManualClock,
    data_dir: TempDir,
    server: Server,
    origin: String,
    base_url: Option<&'static str>,
}

impl TestServer {
    /// Starts a server on an empty data directory, at 2030-01-01 00:00 UTC, a Tuesday.
    pub async fn start() -> Self {
        Self::start_new(None).await
    }

    /// The same, for people who open it at `base_url`, through a proxy that the test stands for.
    pub async fn start_at(base_url: &'static str) -> Self {
        Self::start_new(Some(base_url)).await
    }

    /// The same, at another time, in seconds since 1970.
    pub async fn start_when(now: f64) -> Self {
        let now = jiff::SignedDuration::from_secs_f64(now);
        let clock = ManualClock::new(jiff::Timestamp::from_duration(now).unwrap());
        Self::start_on(tempfile::tempdir().unwrap(), clock, None).await
    }

    async fn start_new(base_url: Option<&'static str>) -> Self {
        let clock = ManualClock::new("2030-01-01T00:00:00Z".parse().unwrap());
        let data_dir = tempfile::tempdir().unwrap();
        Self::start_on(data_dir, clock, base_url).await
    }

    async fn start_on(
        data_dir: TempDir,
        clock: ManualClock,
        base_url: Option<&'static str>,
    ) -> Self {
        let config = Config {
            data_dir: data_dir.path().to_owned(),
            listen: "127.0.0.1:0".parse().unwrap(),
            base_url: base_url.map(|url| url.parse().unwrap()),
        };
        let server = Server::start(config, clock.clock()).await.unwrap();
        let origin = match base_url {
            Some(url) => url.splitn(4, '/').take(3).collect::<Vec<_>>().join("/"),
            None => format!("http://{}", server.address()),
        };
        Self {
            clock,
            data_dir,
            server,
            origin,
            base_url,
        }
    }

    /// The scheme, host and port that people see.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    pub fn address(&self) -> SocketAddr {
        self.server.address()
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.address())
    }

    /// The path of the base URL, without a slash at its end.
    pub fn base_path(&self) -> &str {
        let url = self.base_url.unwrap_or_default();
        url.trim_end_matches('/')
            .strip_prefix(&self.origin)
            .unwrap_or_default()
    }

    pub fn data_dir(&self) -> &Path {
        self.data_dir.path()
    }

    pub async fn stop(self) -> Stopped {
        soon(self.server.stop()).await;
        Stopped {
            clock: self.clock,
            data_dir: self.data_dir,
            base_url: self.base_url,
        }
    }
}

/// A stopped server, whose clock can still be moved before it starts again.
pub struct Stopped {
    pub clock: ManualClock,
    data_dir: TempDir,
    base_url: Option<&'static str>,
}

impl Stopped {
    pub fn data_dir(&self) -> &Path {
        self.data_dir.path()
    }

    /// Gives every Member `role`. No page can do that yet.
    pub async fn with_role(self, role: &'static str) -> Self {
        let storage = Storage::open(self.data_dir.path(), &self.clock.clock()).unwrap();
        let change = storage.write(move |transaction| {
            let sql = "UPDATE members SET role = ?1";
            Ok::<_, Error>(transaction.execute(sql, [role]).map(drop)?)
        });
        change.await.unwrap();
        storage.close().await;
        self
    }

    /// Adds a Viewer who has the same password as the first User. No page can do that yet.
    pub async fn with_member(self, name: &'static str, email: &'static str) -> Self {
        let storage = Storage::open(self.data_dir.path(), &self.clock.clock()).unwrap();
        let add = storage.write(move |transaction| {
            transaction.execute(
                "INSERT INTO users (name, email, password_hash, created_at)
                SELECT ?1, ?2, password_hash, created_at FROM users WHERE id = 1",
                [name, email],
            )?;
            transaction.execute(
                "INSERT INTO members (organisation_id, user_id, role, created_at)
                SELECT organisation_id, last_insert_rowid(), 'viewer', created_at
                FROM members WHERE id = 1",
                [],
            )?;
            Ok::<_, Error>(())
        });
        add.await.unwrap();
        storage.close().await;
        self
    }

    /// Starts a server again on the same data directory and clock.
    pub async fn start(self) -> TestServer {
        TestServer::start_on(self.data_dir, self.clock, self.base_url).await
    }
}
