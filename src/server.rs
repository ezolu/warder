use std::{
    fmt::Debug,
    io::{self, ErrorKind},
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use axum::{
    Router,
    extract::connect_info::Connected,
    extract::{Request, State},
    http::{HeaderValue, header},
    middleware::{self, Next},
    response::Response,
    serve::{IncomingStream, Listener},
};
use jiff::fmt::rfc2822;
use tokio::{
    net::TcpListener,
    sync::watch,
    task::{JoinHandle, spawn_blocking},
};

use crate::{
    BaseUrl, Clock, InstallationKey,
    backups::{self, Backups, Daily},
    client::{self, Proxies, TrustedProxies},
    commands::{self, Socket},
    cron_monitors::{CronMonitors, Judging},
    events::{EndingMutes, Issues},
    extension::{self, Core, Extension, Jobs, Organisations, PagesError, TablesError},
    health::{Health, Taken},
    ingest::{Extended, Ingest},
    keeping::{Disk, Expiring, Keeping},
    links::Links,
    logs::{Live, Logs},
    losses::{Losses, Saving},
    mailer::{InvalidSmtp, Mailer, Sending, Smtp},
    notifications::{Channels, Notifying},
    outbound::Outbound,
    pages::{self, App},
    people::{People, SetupCode},
    processing::Processing,
    projects::{Projects, Purging},
    storage::{self, Storage},
    tls::{self, Challenge, Renewal, Serving, Tls, TlsListener},
    usage::Usage,
};

/// How long requests under way may take to finish once the server is told to stop. Docker kills a
/// container 10 seconds after it asked.
const TIME_TO_FINISH: Duration = Duration::from_secs(5);

/// What a server needs to know before it starts.
pub struct Config {
    /// The directory that holds everything Warder stores. Created if it is missing.
    pub data_dir: PathBuf,
    /// The address to take requests on. Port 0 picks a free one.
    pub listen: SocketAddr,
    /// With this, requests there come over TLS, and the base URL must say so. Without it, they are plain
    /// HTTP, also if a proxy in front serves TLS.
    pub tls: Option<Tls>,
    /// The address people open Warder at. If there is none, it is the one Warder listens on.
    pub base_url: Option<BaseUrl>,
    /// The mail server to send email through. Without one, Warder sends none.
    pub smtp: Option<Smtp>,
    /// The code that first-run setup asks for. Without one, the server makes one up at each start, which
    /// `warder setup-code` shows (ADR 0032).
    pub setup_code: Option<SetupCode>,
    /// What encrypts the secrets that an Operator enters on the pages. Without one, Warder does all but that (ADR 0034).
    pub installation_key: Option<InstallationKey>,
    /// Where Channels may lead.
    pub outbound: Outbound,
    /// The proxies in front whose `X-Forwarded-For` names the client, where requests are plain HTTP.
    pub trusted_proxies: TrustedProxies,
    /// What says how much room is left on the disk of the data directory.
    pub disk: Arc<dyn Disk>,
    /// Whether the server takes a backup every day, and how fast backups may write.
    pub backups: backups::Settings,
    /// What a binary built on the core changes (ADR 0017). Warder's own passes [`crate::extension::NoExtension`].
    pub extension: Arc<dyn Extension>,
}

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error("cannot listen on {address}: {source}")]
    Listen {
        address: SocketAddr,
        source: io::Error,
    },
    #[error(
        "cannot listen on {address}: {source}. Warder serves TLS itself, because the base URL is https. To \
        have a proxy do that, set the address for plain HTTP with --listen or LISTEN_ADDR"
    )]
    ListenWithTls {
        address: SocketAddr,
        source: io::Error,
    },
    #[error(
        "Warder can only serve TLS itself for an https base URL with a public domain name. To have a proxy \
        do that, set the address for plain HTTP with --listen or LISTEN_ADDR"
    )]
    NoPublicHost,
    #[error("cannot take commands through a socket in {}: {source}", data_dir.display())]
    Socket {
        data_dir: PathBuf,
        source: io::Error,
    },
    #[error(transparent)]
    Smtp(#[from] InvalidSmtp),
    #[error(transparent)]
    Storage(#[from] storage::Error),
    #[error(transparent)]
    Tables(#[from] TablesError),
    #[error(transparent)]
    Pages(#[from] PagesError),
    #[error(
        "the Extension sends a User without an Organisation to {0}, which is no address within Warder"
    )]
    WithoutAny(&'static str),
}

/// A running Warder: the same one in the binary and in a test.
pub struct Server {
    address: SocketAddr,
    redirects_from: Option<SocketAddr>,
    routes: Vec<String>,
    clock: Clock,
    storage: Storage,
    stop: watch::Sender<()>,
    http: JoinHandle<io::Result<()>>,
    redirects: Option<JoinHandle<io::Result<()>>>,
    renewal: Option<Renewal>,
    commands: Socket,
    live: Live,
    processing: Processing,
    judging: Judging,
    ending_mutes: EndingMutes,
    purging: Purging,
    expiring: Expiring,
    saving_losses: Saving,
    sending: Option<Sending>,
    channels: Channels,
    notifying: Notifying,
    backups: Backups,
    daily_backups: Option<Daily>,
    handing_over: watch::Receiver<bool>,
    /// The Extension's.
    jobs: Jobs,
    /// Waits until the Extension is ready, and then opens ingest.
    opening: Option<JoinHandle<()>>,
}

impl Server {
    /// Starts the server. Once this returns, it takes requests.
    pub async fn start(config: Config, clock: Clock) -> Result<Self, StartError> {
        let added = config.extension.pages();
        let trusted_proxies = config.trusted_proxies.clone();
        let sites = extension::pages::check(&added, &pages::addresses_of_the_core())?;
        let with_tls = config.tls.is_some();
        let listen_error = |address, source| {
            if with_tls {
                StartError::ListenWithTls { address, source }
            } else {
                StartError::Listen { address, source }
            }
        };
        let bind = async |address| {
            let bound = bind(address).await;
            bound.map_err(|source| listen_error(address, source))
        };
        let (listener, address) = bind(config.listen).await?;
        let tls = match config.tls {
            Some(tls) => {
                let host = config.base_url.as_ref().and_then(tls::host);
                let host = host.ok_or(StartError::NoPublicHost)?;
                let plain = bind(tls.redirect_from).await?;
                Some((tls, host, plain))
            }
            None => None,
        };

        let organisations = config.extension.organisations();
        let opening = {
            let (data_dir, clock) = (config.data_dir.clone(), clock.clone());
            let sharing = organisations.sharing();
            spawn_blocking(move || Storage::open_shared(&data_dir, &clock, sharing))
        };
        let storage = opening.await.expect("opening storage panicked")?;
        if let Some(tables) = config.extension.tables() {
            extension::tables::migrate(&storage, tables, &clock).await?;
        }

        let base_url = config.base_url;
        let base_url = base_url.unwrap_or_else(|| BaseUrl::of_listener(address));
        let links = Links::new(base_url.clone(), organisations.are_many());
        if let Organisations::Many { without_any } = organisations
            && !links.stays_here(without_any)
        {
            return Err(StartError::WithoutAny(without_any));
        }
        let people = People::new(storage.clone(), clock.clone(), config.extension.clone());
        let people = match config.setup_code {
            Some(code) => people.with_setup_code(code),
            None => people,
        };
        let projects = Projects::load(storage.clone(), clock.clone()).await?;
        let data_dir = config.data_dir.clone();
        let disk = config.disk.clone();
        let keeping = Keeping::load(
            storage.clone(),
            clock.clone(),
            config.disk,
            data_dir,
            config.extension.clone(),
        )
        .await?;
        let backups = Backups::load(
            storage.clone(),
            clock.clone(),
            keeping.clone(),
            disk,
            config.backups,
        )
        .await?;
        let extension = config.extension.clone();
        let losses = Losses::new(
            storage.clone(),
            clock.clone(),
            keeping.clone(),
            extension.reasons(),
        );
        let taken = Taken::default();
        let (open, opened) = watch::channel(false);
        let opening = match extension.ready().into_future() {
            None => {
                open.send_replace(true);
                None
            }
            Some(ready) => Some(tokio::spawn(async move {
                ready.await;
                tracing::info!("the Extension is ready, and ingest is open");
                open.send_replace(true);
            })),
        };
        let ingest = Ingest::new(
            projects.clone(),
            losses.clone(),
            storage.clone(),
            keeping.clone(),
            clock.clone(),
            taken.clone(),
            Extended {
                extension,
                open: opened,
            },
        );
        let closed = projects.closed_organisations().clone();
        let (mailer, sending) = match config.smtp {
            Some(smtp) => {
                let (clock, storage) = (clock.clone(), storage.clone());
                let started = Mailer::start(smtp, links.base(), (clock, storage), closed.clone());
                let started = started.await?;
                (Some(started.0), Some(started.1))
            }
            None => (None, None),
        };
        let saving_losses = Saving::start(losses.clone());
        let live = Live::new(organisations.sharing());
        let issues = Issues::new(storage.clone(), clock.clone());
        let cron_monitors = CronMonitors::new(storage.clone(), clock.clone());
        cron_monitors.start_listening().await?;
        let channels = Channels::new(
            storage.clone(),
            clock.clone(),
            links.clone(),
            config.outbound,
            mailer.clone(),
            organisations.sharing(),
        );
        let notifying = Notifying::start(channels.clone()).await?;
        let jobs = config.extension.jobs();
        let core = Core::new(
            storage.clone(),
            clock.clone(),
            people.clone(),
            (projects.clone(), cron_monitors.clone(), keeping.clone()),
            (channels.clone(), links.clone(), mailer.clone()),
            config.extension.clone(),
            &jobs,
        );
        config.extension.start(&core);
        let purging = Purging::start(projects.clone(), core.clone());
        let expiring = Expiring::start(keeping.clone());
        let health = Health::new(
            storage.clone(),
            clock.clone(),
            keeping.clone(),
            losses.clone(),
            channels.clone(),
            backups.clone(),
            taken,
        );
        let (hand_over, handing_over) = watch::channel(false);
        let context = commands::Context {
            people: people.clone(),
            links: links.clone(),
            backups: backups.clone(),
            health: Some(health.clone()),
            hand_over: Some(hand_over),
            core: Some(core.clone()),
        };
        let commands = Socket::open(&config.data_dir, context, clock.clone());
        let commands = commands.map_err(|source| StartError::Socket {
            data_dir: config.data_dir,
            source,
        })?;
        let app = App {
            links: links.clone(),
            channels: channels.clone(),
            clock: clock.clone(),
            people,
            issues: issues.clone(),
            logs: Logs::new(storage.clone(), live.clone(), clock.clone()),
            cron_monitors: cron_monitors.clone(),
            ingest,
            losses,
            projects,
            keeping: keeping.clone(),
            health,
            mailer,
            added: Arc::new(pages::Added::new(
                added,
                sites,
                core.clone(),
                config.extension.clone(),
                &links,
            )),
        };
        let processing = Processing::start(
            storage.clone(),
            cron_monitors.clone(),
            live.clone(),
            keeping,
            clock.clone(),
        );
        let judging = Judging::start(cron_monitors);
        let ending_mutes = EndingMutes::start(issues);
        let daily_backups = backups.start_daily();
        let jobs = Jobs::start(&core, jobs);
        let (router, routes) = pages::router(app);
        let (stop, stopping) = watch::channel(());
        let (http, redirects, redirects_from, renewal) = match tls {
            None => (
                serve(listener, router, &clock, Proxies(trusted_proxies), stopping),
                None,
                None,
                None,
            ),
            Some((tls, host, (plain, redirects_from))) => {
                let (serving, challenge) = (Serving::default(), Challenge::default());
                let redirects = challenge.clone().or_redirect(&base_url);
                let redirects = serve(plain, redirects, &clock, Proxies::none(), stopping.clone());
                let (storage, clock) = (storage.clone(), clock.clone());
                let listener = TlsListener::new(listener, serving.clone(), clock.clone());
                let renewal =
                    Renewal::start(tls, host, serving, challenge, storage, clock.clone()).await?;
                let http = serve(listener, router, &clock, Proxies::none(), stopping);
                (http, Some(redirects), Some(redirects_from), Some(renewal))
            }
        };
        Ok(Self {
            address,
            redirects_from,
            routes,
            clock,
            storage,
            stop,
            http,
            redirects,
            renewal,
            commands,
            live,
            processing,
            judging,
            ending_mutes,
            purging,
            expiring,
            saving_losses,
            sending,
            channels,
            notifying,
            backups,
            daily_backups,
            handing_over,
            jobs,
            opening,
        })
    }

    /// What was answered `200` for, for an Extension (ADR 0017).
    pub fn usage(&self) -> Usage {
        Usage::new(self.storage.clone())
    }

    /// Returns once another server has asked this one to hand the data directory over (see `warder::cli`). It still
    /// runs then: stop it.
    pub fn asked_to_hand_over(&self) -> impl Future<Output = ()> + use<> {
        let mut handing_over = self.handing_over.clone();
        async move {
            // The sender is in the socket's task, which ends only once the server stops.
            if handing_over.wait_for(|asked| *asked).await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }

    /// The address it takes requests on, with the port it was given.
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// The address from which it sends plain HTTP requests to `https`, if it serves TLS.
    pub fn redirects_from(&self) -> Option<SocketAddr> {
        self.redirects_from
    }

    /// Every address it answers, with the method in front or `ANY`: `GET /projects/{project}/settings`. A test needs
    /// them to find one for which nobody has said who may open it.
    pub fn routes(&self) -> &[String] {
        &self.routes
    }

    /// Takes no more requests and commands, lets those under way, the runs of the Extension's jobs and the emails that
    /// wait finish for up to 5 seconds, and closes the data directory. What is not processed by then waits in the Backlog.
    pub async fn stop(mut self) {
        let give_up_at = self.clock.now() + TIME_TO_FINISH;
        if let Some(opening) = self.opening.take() {
            opening.abort();
        }
        // A backup under way ends at once and leaves nothing behind. Another can be taken after the start.
        self.backups.stop().await;
        if let Some(daily) = self.daily_backups.take() {
            daily.stopped().await;
        }
        // Before it takes no more Check-ins, so that nothing is missed because of that.
        self.storage.listening().stop();
        self.judging.stop().await;
        if let Some(renewal) = self.renewal {
            renewal.stop().await;
        }
        let _ = self.stop.send(());
        // These requests would never finish by themselves.
        self.live.close();
        let finish = async {
            let redirects = async {
                if let Some(redirects) = &mut self.redirects {
                    let _ = redirects.await;
                }
            };
            let _ = tokio::join!(
                &mut self.http,
                redirects,
                self.commands.finish(),
                self.jobs.finish()
            );
            // Last, because a request can still have asked for an email.
            if let Some(sending) = &mut self.sending {
                sending.finish().await;
            }
        };
        tokio::select! {
            () = finish => {}
            () = self.clock.sleep_until(give_up_at) => {
                tracing::warn!("stopping with requests or emails unfinished");
                self.http.abort();
                if let Some(redirects) = &self.redirects {
                    redirects.abort();
                }
                self.commands.abort();
                self.jobs.abort();
                if let Some(sending) = &self.sending {
                    sending.abort();
                }
            }
        }
        self.channels.stop();
        self.notifying.stop().await;
        // Before processing, for which it may wait.
        self.purging.stop().await;
        self.expiring.stop().await;
        self.processing.stop().await;
        self.ending_mutes.stop().await;
        self.saving_losses.stop().await;
        self.storage.close().await;
    }
}

async fn bind(address: SocketAddr) -> io::Result<(TcpListener, SocketAddr)> {
    let listener = match TcpListener::bind(address).await {
        // `[::]` takes IPv4 too, but cannot be used where the system has no IPv6.
        Err(error)
            if address.ip() == Ipv6Addr::UNSPECIFIED
                && !matches!(
                    error.kind(),
                    ErrorKind::AddrInUse | ErrorKind::PermissionDenied
                ) =>
        {
            TcpListener::bind((Ipv4Addr::UNSPECIFIED, address.port())).await
        }
        bound => bound,
    }?;
    let address = listener.local_addr()?;
    Ok((listener, address))
}

/// Answers requests from `listener` until told to stop, and then those under way. `proxies` are those that may stand
/// in front, which they may only where Warder takes plain HTTP.
fn serve<L>(
    listener: L,
    router: Router,
    clock: &Clock,
    proxies: Proxies,
    mut stopping: watch::Receiver<()>,
) -> JoinHandle<io::Result<()>>
where
    L: Listener<Addr = SocketAddr>,
    for<'a> client::Connection: Connected<IncomingStream<'a, L>>,
{
    let router = router
        .layer(middleware::from_fn_with_state(clock.clone(), date))
        .layer(middleware::from_fn_with_state(proxies, client::add));
    let router = router.into_make_service_with_connect_info::<client::Connection>();
    let serving = axum::serve(listener, router).with_graceful_shutdown(async move {
        let _ = stopping.changed().await;
    });
    tokio::spawn(serving.into_future())
}

/// Dates every answer by the server's own clock. The HTTP library would read the system's.
async fn date(State(clock): State<Clock>, request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let date = rfc2822::DateTimePrinter::new()
        .timestamp_to_rfc9110_string(&clock.now())
        .ok()
        .and_then(|date| HeaderValue::try_from(date).ok());
    if let Some(date) = date {
        response.headers_mut().insert(header::DATE, date);
    }
    response
}
