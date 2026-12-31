//! Runs the whole server in the test's own process.

use std::{
    fs, io,
    net::SocketAddr,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use crate::{
    BackupSettings, Config, Disk, ManualClock, Outbound, Server, Smtp, StartError, Tls,
    TrustedProxies, Usage,
    extension::{Extension, NoExtension},
    storage::{Error, Storage},
};
use tempfile::TempDir;

use super::{SETUP_CODE, internet::Internet, mail::MailServer, soon};

/// The real server over real HTTP, on a data directory of its own, with a clock the test moves.
pub struct TestServer {
    /// Time stands still until the test moves it. It goes on from there over a restart.
    pub clock: ManualClock,
    /// Has as much room as the test says, and plenty until then. It stays the same over a restart.
    pub disk: Arc<TestDisk>,
    data_dir: TempDir,
    server: Server,
    origin: String,
    base_url: Option<&'static str>,
    smtp: Settings,
    tls: Option<Tls>,
    outbound: Outbound,
    daily_backups: bool,
    installation_key: Option<String>,
    extension: Arc<dyn Extension>,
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

    /// The same, built on the core with `extension`, and with the Installation key `key`.
    pub async fn start_with_key(key: &str, extension: Arc<dyn Extension>) -> Self {
        let clock = ManualClock::new("2030-01-01T00:00:00Z".parse().unwrap());
        let data_dir = tempfile::tempdir().unwrap();
        let host = Host {
            installation_key: Some(key.to_owned()),
            extension,
            ..Host::plain()
        };
        Self::start_on(data_dir, clock, None, Vec::new(), None, nowhere(), host).await
    }

    /// The same, on `data_dir`, which may hold what another left.
    pub async fn start_in(data_dir: TempDir) -> Self {
        let clock = ManualClock::new("2030-01-01T00:00:00Z".parse().unwrap());
        Self::start_on(
            data_dir,
            clock,
            None,
            Vec::new(),
            None,
            nowhere(),
            Host::plain(),
        )
        .await
    }

    /// The same as [`TestServer::start`], built on the core with `extension`.
    pub async fn start_with_extension(extension: Arc<dyn Extension>) -> Self {
        let clock = ManualClock::new("2030-01-01T00:00:00Z".parse().unwrap());
        let data_dir = tempfile::tempdir().unwrap();
        let host = Host {
            extension,
            ..Host::plain()
        };
        Self::start_on(data_dir, clock, None, Vec::new(), None, nowhere(), host).await
    }

    /// The same, for people who open it at `base_url`, through a proxy that the test stands for.
    pub async fn start_at_with_extension(
        base_url: &'static str,
        extension: Arc<dyn Extension>,
    ) -> Self {
        let clock = ManualClock::new("2030-01-01T00:00:00Z".parse().unwrap());
        let data_dir = tempfile::tempdir().unwrap();
        let host = Host {
            extension,
            ..Host::plain()
        };
        let smtp = Vec::new();
        Self::start_on(data_dir, clock, Some(base_url), smtp, None, nowhere(), host).await
    }

    /// The same, with `mail` to send email through.
    pub async fn start_with_mail_and_extension_at(
        mail: &MailServer,
        base_url: &'static str,
        extension: Arc<dyn Extension>,
    ) -> Self {
        let clock = ManualClock::new("2030-01-01T00:00:00Z".parse().unwrap());
        let data_dir = tempfile::tempdir().unwrap();
        let host = Host {
            extension,
            ..Host::plain()
        };
        let (base_url, smtp) = (Some(base_url), mail.settings());
        Self::start_on(data_dir, clock, base_url, smtp, None, nowhere(), host).await
    }

    /// The same, on `data_dir`, which may hold what another left, with a clock that starts at the time that it really is.
    pub async fn start_in_with_extension(data_dir: TempDir, extension: Arc<dyn Extension>) -> Self {
        #[expect(
            clippy::disallowed_methods,
            reason = "it starts at the time that it really is"
        )]
        let clock = ManualClock::new(jiff::Timestamp::now());
        let host = Host {
            extension,
            ..Host::plain()
        };
        Self::start_on(data_dir, clock, None, Vec::new(), None, nowhere(), host).await
    }

    /// The same as [`TestServer::start`], with a backup every day, as a standalone server takes them.
    pub async fn start_with_daily_backups() -> Self {
        let clock = ManualClock::new("2030-01-01T00:00:00Z".parse().unwrap());
        let data_dir = tempfile::tempdir().unwrap();
        let host = Host {
            daily_backups: true,
            ..Host::plain()
        };
        Self::start_on(data_dir, clock, None, Vec::new(), None, nowhere(), host).await
    }

    /// The same, at another time, in seconds since 1970.
    pub async fn start_when(now: f64) -> Self {
        let now = jiff::SignedDuration::from_secs_f64(now);
        let clock = ManualClock::new(jiff::Timestamp::from_duration(now).unwrap());
        let data_dir = tempfile::tempdir().unwrap();
        Self::start_on(
            data_dir,
            clock,
            None,
            Vec::new(),
            None,
            nowhere(),
            Host::plain(),
        )
        .await
    }

    /// The same, at the time that it really is, and with TLS that the server serves itself.
    pub async fn start_with_tls(base_url: &'static str, tls: Tls) -> Self {
        let data_dir = tempfile::tempdir().unwrap();
        #[expect(
            clippy::disallowed_methods,
            reason = "it starts at the time that it really is"
        )]
        let clock = ManualClock::new(jiff::Timestamp::now());
        let (base_url, tls) = (Some(base_url), Some(tls));
        Self::start_on(
            data_dir,
            clock,
            base_url,
            Vec::new(),
            tls,
            nowhere(),
            Host::plain(),
        )
        .await
    }

    /// The same as [`TestServer::start`], with Channels that reach what `outbound` has.
    pub async fn start_with_outbound(outbound: Outbound) -> Self {
        let clock = ManualClock::new("2030-01-01T00:00:00Z".parse().unwrap());
        let data_dir = tempfile::tempdir().unwrap();
        Self::start_on(
            data_dir,
            clock,
            None,
            Vec::new(),
            None,
            outbound,
            Host::plain(),
        )
        .await
    }

    /// The same, built on the core with `extension`.
    pub async fn start_with_outbound_and_extension(
        outbound: Outbound,
        extension: Arc<dyn Extension>,
    ) -> Self {
        let clock = ManualClock::new("2030-01-01T00:00:00Z".parse().unwrap());
        let data_dir = tempfile::tempdir().unwrap();
        let host = Host {
            extension,
            ..Host::plain()
        };
        Self::start_on(data_dir, clock, None, Vec::new(), None, outbound, host).await
    }

    /// The same, with `mail` to send email through.
    pub async fn start_with_outbound_and_mail(outbound: Outbound, mail: &MailServer) -> Self {
        let clock = ManualClock::new("2030-01-01T00:00:00Z".parse().unwrap());
        let data_dir = tempfile::tempdir().unwrap();
        Self::start_on(
            data_dir,
            clock,
            None,
            mail.settings(),
            None,
            outbound,
            Host::plain(),
        )
        .await
    }

    /// The same, built on the core with `extension`.
    pub async fn start_with_outbound_mail_and_extension(
        outbound: Outbound,
        mail: &MailServer,
        extension: Arc<dyn Extension>,
    ) -> Self {
        let clock = ManualClock::new("2030-01-01T00:00:00Z".parse().unwrap());
        let data_dir = tempfile::tempdir().unwrap();
        let host = Host {
            extension,
            ..Host::plain()
        };
        let smtp = mail.settings();
        Self::start_on(data_dir, clock, None, smtp, None, outbound, host).await
    }

    /// The same, in an empty network.
    pub async fn start_with_mail_and_extension(
        mail: &MailServer,
        extension: Arc<dyn Extension>,
    ) -> Self {
        Self::start_with_outbound_mail_and_extension(nowhere(), mail, extension).await
    }

    async fn start_new(base_url: Option<&'static str>, smtp: Settings) -> Self {
        let clock = ManualClock::new("2030-01-01T00:00:00Z".parse().unwrap());
        let data_dir = tempfile::tempdir().unwrap();
        Self::start_on(
            data_dir,
            clock,
            base_url,
            smtp,
            None,
            nowhere(),
            Host::plain(),
        )
        .await
    }

    async fn start_on(
        data_dir: TempDir,
        clock: ManualClock,
        base_url: Option<&'static str>,
        smtp: Settings,
        tls: Option<Tls>,
        outbound: Outbound,
        host: Host,
    ) -> Self {
        let started = Self::try_start_on(data_dir, clock, base_url, smtp, tls, outbound, host);
        started.await.unwrap()
    }

    async fn try_start_on(
        data_dir: TempDir,
        clock: ManualClock,
        base_url: Option<&'static str>,
        smtp: Settings,
        tls: Option<Tls>,
        outbound: Outbound,
        host: Host,
    ) -> Result<Self, StartError> {
        let Host {
            disk,
            daily_backups,
            installation_key,
            extension,
        } = host;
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
            setup_code: Some(SETUP_CODE.parse().unwrap()),
            installation_key: installation_key.as_ref().map(|key| key.parse().unwrap()),
            outbound: outbound.clone(),
            // Tests stand for clients behind a proxy on this computer by what they send in `X-Forwarded-For`.
            trusted_proxies: TrustedProxies::loopback(),
            disk: disk.clone(),
            // Time stands still, so a backup may write as fast as it can.
            backups: BackupSettings {
                daily: daily_backups,
                speed: None,
            },
            extension: extension.clone(),
        };
        let server = Server::start(config, clock.clock()).await?;
        let origin = match base_url {
            Some(url) => url.splitn(4, '/').take(3).collect::<Vec<_>>().join("/"),
            None => format!("http://{}", server.address()),
        };
        Ok(Self {
            clock,
            disk,
            data_dir,
            server,
            origin,
            base_url,
            smtp,
            tls,
            outbound,
            daily_backups,
            installation_key,
            extension,
        })
    }

    /// What was answered `200` for, as an Extension reads it.
    pub fn usage(&self) -> Usage {
        self.server.usage()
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

    /// Every address it answers, with its method in front.
    pub fn routes(&self) -> &[String] {
        self.server.routes()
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

    /// Returns once something in the server waits for `time`.
    pub async fn until_waiting_for(&self, time: jiff::Timestamp) {
        let waits = async {
            while !self.clock.deadlines().contains(&time) {
                #[expect(
                    clippy::disallowed_methods,
                    reason = "the test looks again in real time"
                )]
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        };
        soon(waits).await;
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

    /// Ends it as a power cut would: what is on disk now is all that the next one finds. Nothing may be under way.
    pub async fn crash(self) -> Stopped {
        let copy = tempfile::tempdir().unwrap();
        copy_files(self.data_dir.path(), copy.path());
        Stopped {
            data_dir: copy,
            ..self.stop().await
        }
    }

    pub async fn stop(self) -> Stopped {
        soon(self.server.stop()).await;
        Stopped {
            clock: self.clock,
            disk: self.disk,
            data_dir: self.data_dir,
            base_url: self.base_url,
            smtp: self.smtp,
            tls: self.tls,
            outbound: self.outbound,
            daily_backups: self.daily_backups,
            installation_key: self.installation_key,
            extension: self.extension,
        }
    }
}

/// No test reaches the real network, also if it adds a Channel by the way.
fn nowhere() -> Outbound {
    Internet::new().outbound("", false)
}

fn copy_files(from: &Path, to: &Path) {
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let (kind, to) = (entry.file_type().unwrap(), to.join(entry.file_name()));
        if kind.is_dir() {
            fs::create_dir(&to).unwrap();
            copy_files(&entry.path(), &to);
        } else if kind.is_file() {
            fs::copy(entry.path(), to).unwrap();
        }
    }
}

/// A stopped server, whose clock can still be moved before it starts again.
pub struct Stopped {
    pub clock: ManualClock,
    disk: Arc<TestDisk>,
    data_dir: TempDir,
    base_url: Option<&'static str>,
    smtp: Settings,
    tls: Option<Tls>,
    outbound: Outbound,
    daily_backups: bool,
    installation_key: Option<String>,
    extension: Arc<dyn Extension>,
}

impl Stopped {
    pub fn data_dir(&self) -> &Path {
        self.data_dir.path()
    }

    /// Gives every Member `role`. No page does that to the only Owner.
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

    /// What its Channels reach from the next start on.
    pub fn with_outbound(self, outbound: Outbound) -> Self {
        Self { outbound, ..self }
    }

    /// The Installation key in its environment from the next start on.
    pub fn with_key(self, key: Option<&str>) -> Self {
        let installation_key = key.map(ToOwned::to_owned);
        Self {
            installation_key,
            ..self
        }
    }

    /// The settings for email in its environment from the next start on, by their names there.
    pub fn with_smtp(self, smtp: Vec<(&'static str, String)>) -> Self {
        Self { smtp, ..self }
    }

    /// Starts a server again on the same data directory and clock, built on the core with `extension`, and returns why it
    /// does not start.
    pub async fn refused_with(self, extension: Arc<dyn Extension>) -> StartError {
        let host = Host {
            disk: self.disk,
            daily_backups: self.daily_backups,
            installation_key: self.installation_key,
            extension,
        };
        let (base_url, smtp, tls, outbound) = (self.base_url, self.smtp, self.tls, self.outbound);
        let started = TestServer::try_start_on(
            self.data_dir,
            self.clock,
            base_url,
            smtp,
            tls,
            outbound,
            host,
        );
        match started.await {
            Ok(_) => panic!("it started"),
            Err(error) => error,
        }
    }

    /// Starts a server again on the same data directory and clock.
    pub async fn start(self) -> TestServer {
        let Self {
            clock,
            data_dir,
            disk,
            ..
        } = self;
        let (base_url, smtp, tls) = (self.base_url, self.smtp, self.tls);
        let host = Host {
            disk,
            daily_backups: self.daily_backups,
            installation_key: self.installation_key,
            extension: self.extension,
        };
        TestServer::start_on(data_dir, clock, base_url, smtp, tls, self.outbound, host).await
    }
}

/// What a server has of the machine that it runs on, which stays the same over a restart.
struct Host {
    disk: Arc<TestDisk>,
    daily_backups: bool,
    installation_key: Option<String>,
    extension: Arc<dyn Extension>,
}

impl Host {
    fn plain() -> Self {
        Self {
            disk: TestDisk::plenty(),
            daily_backups: false,
            installation_key: None,
            extension: Arc::new(NoExtension),
        }
    }
}

/// A disk with as much room as a test says.
pub struct TestDisk(AtomicU64);

impl TestDisk {
    fn plenty() -> Arc<Self> {
        Arc::new(Self(AtomicU64::new(100 << 30)))
    }

    /// From now on, it has `bytes` of room. Warder asks once a second of its clock.
    pub fn set_available(&self, bytes: u64) {
        self.0.store(bytes, Ordering::Relaxed);
    }
}

impl Disk for TestDisk {
    fn available(&self, _: &Path) -> io::Result<u64> {
        Ok(self.0.load(Ordering::Relaxed))
    }
}
