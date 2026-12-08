//! Runs the whole server in the test's own process.

use std::{fs, net::SocketAddr, path::Path};

use tempfile::TempDir;
use warder::{
    Config, ManualClock, Server, Smtp, Tls,
    storage::{Error, Storage},
};

use super::{mail::MailServer, soon};

/// The real server over real HTTP, on a data directory of its own, with a clock the test moves.
pub struct TestServer {
    /// Time stands still until the test moves it. It goes on from there over a restart.
    pub clock: ManualClock,
    data_dir: TempDir,
    server: Server,
    origin: String,
    base_url: Option<&'static str>,
    smtp: Settings,
    tls: Option<Tls>,
}

/// Those for email, by their names in the environment.
type Settings = Vec<(&'static str, String)>;

impl TestServer {
    /// Starts a server on an empty data directory, at 2030-01-01 00:00 UTC, a Tuesday.
    pub async fn start() -> Self {
        Self::start_new(None, Vec::new()).await
    }

    /// The same, with `mail` to send email through.
    pub async fn start_with_mail(mail: &MailServer) -> Self {
        Self::start_new(None, mail.settings()).await
    }

    /// The same, for people who open it at `base_url`.
    pub async fn start_with_mail_at(mail: &MailServer, base_url: &'static str) -> Self {
        Self::start_new(Some(base_url), mail.settings()).await
    }

    /// The same, for people who open it at `base_url`, through a proxy that the test stands for.
    pub async fn start_at(base_url: &'static str) -> Self {
        Self::start_new(Some(base_url), Vec::new()).await
    }

    /// The same, at another time, in seconds since 1970.
    pub async fn start_when(now: f64) -> Self {
        let now = jiff::SignedDuration::from_secs_f64(now);
        let clock = ManualClock::new(jiff::Timestamp::from_duration(now).unwrap());
        Self::start_on(tempfile::tempdir().unwrap(), clock, None, Vec::new(), None).await
    }

    /// The same, at the time that it really is, and with TLS that the server serves itself.
    pub async fn start_with_tls(base_url: &'static str, tls: Tls) -> Self {
        let data_dir = tempfile::tempdir().unwrap();
        let clock = ManualClock::new(jiff::Timestamp::now());
        Self::start_on(data_dir, clock, Some(base_url), Vec::new(), Some(tls)).await
    }

    async fn start_new(base_url: Option<&'static str>, smtp: Settings) -> Self {
        let clock = ManualClock::new("2030-01-01T00:00:00Z".parse().unwrap());
        let data_dir = tempfile::tempdir().unwrap();
        Self::start_on(data_dir, clock, base_url, smtp, None).await
    }

    async fn start_on(
        data_dir: TempDir,
        clock: ManualClock,
        base_url: Option<&'static str>,
        smtp: Settings,
        tls: Option<Tls>,
    ) -> Self {
        let setting = |name: &str| {
            let mut settings = smtp.iter();
            settings.find_map(|(it, value)| (*it == name).then(|| value.clone()))
        };
        let config = Config {
            data_dir: data_dir.path().to_owned(),
            listen: "127.0.0.1:0".parse().unwrap(),
            tls: tls.clone(),
            base_url: base_url.map(|url| url.parse().unwrap()),
            smtp: Smtp::from_settings(setting).unwrap(),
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
            smtp,
            tls,
        }
    }

    /// The scheme, host and port that people see.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    pub fn address(&self) -> SocketAddr {
        self.server.address()
    }

    /// Where it takes plain HTTP requests when it serves TLS itself.
    pub fn plain_address(&self) -> SocketAddr {
        self.server.redirects_from().unwrap()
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

    /// Lets every Event fail to be stored, as a disk with a fault would: what is in the way of the directory
    /// for payloads gives the same kind of error. No Event may have been stored before.
    pub fn break_disk(&self) {
        fs::write(self.data_dir().join("events"), "").unwrap();
    }

    pub fn mend_disk(&self) {
        fs::remove_file(self.data_dir().join("events")).unwrap();
    }

    pub async fn stop(self) -> Stopped {
        soon(self.server.stop()).await;
        Stopped {
            clock: self.clock,
            data_dir: self.data_dir,
            base_url: self.base_url,
            smtp: self.smtp,
            tls: self.tls,
        }
    }
}

/// A stopped server, whose clock can still be moved before it starts again.
pub struct Stopped {
    pub clock: ManualClock,
    data_dir: TempDir,
    base_url: Option<&'static str>,
    smtp: Settings,
    tls: Option<Tls>,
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

    /// Gives the User with the address `email` another name. No page can do that yet.
    pub async fn with_name(self, email: &'static str, name: &'static str) -> Self {
        let storage = Storage::open(self.data_dir.path(), &self.clock.clock()).unwrap();
        let change = storage.write(move |transaction| {
            let sql = "UPDATE users SET name = ?2 WHERE email = ?1";
            Ok::<_, Error>(transaction.execute(sql, [email, name]).map(drop)?)
        });
        change.await.unwrap();
        storage.close().await;
        self
    }

    /// Removes the Member with the address `email`, and so their User. No page can do that yet.
    pub async fn without_member(self, email: &'static str) -> Self {
        let storage = Storage::open(self.data_dir.path(), &self.clock.clock()).unwrap();
        let remove = storage.write(move |transaction| {
            let sql = "DELETE FROM members WHERE user_id = (SELECT id FROM users WHERE email = ?1)";
            assert_eq!(transaction.execute(sql, [email])?, 1);
            transaction.execute("DELETE FROM users WHERE email = ?1", [email])?;
            Ok::<_, Error>(())
        });
        remove.await.unwrap();
        storage.close().await;
        self
    }

    /// Starts a server again on the same data directory and clock.
    pub async fn start(self) -> TestServer {
        let Self {
            clock, data_dir, ..
        } = self;
        TestServer::start_on(data_dir, clock, self.base_url, self.smtp, self.tls).await
    }
}
