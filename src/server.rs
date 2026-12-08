use std::{io, net::SocketAddr, path::PathBuf, time::Duration};

use axum::{
    extract::{Request, State},
    http::{HeaderValue, header},
    middleware::{self, Next},
    response::Response,
};
use jiff::fmt::rfc2822;
use tokio::{
    net::TcpListener,
    sync::oneshot,
    task::{JoinHandle, spawn_blocking},
};

use crate::{
    BaseUrl, Clock,
    commands::{self, Socket},
    events::Issues,
    ingest::Ingest,
    links::Links,
    logs::Logs,
    losses::{Losses, Saving},
    mailer::{InvalidSmtp, Mailer, Sending, Smtp},
    pages::{self, App},
    people::People,
    processing::Processing,
    projects::Projects,
    storage::{self, Storage},
};

/// How long requests under way may take to finish once the server is told to stop. Docker kills a
/// container 10 seconds after it asked.
const TIME_TO_FINISH: Duration = Duration::from_secs(5);

/// What a server needs to know before it starts.
pub struct Config {
    /// The directory that holds everything Warder stores. Created if it is missing.
    pub data_dir: PathBuf,
    /// The address to take HTTP requests on. Port 0 picks a free one.
    pub listen: SocketAddr,
    /// The address people open Warder at. If there is none, it is the one Warder listens on.
    pub base_url: Option<BaseUrl>,
    /// The mail server to send email through. Without one, Warder sends none.
    pub smtp: Option<Smtp>,
}

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error("cannot listen on {address}: {source}")]
    Listen {
        address: SocketAddr,
        source: io::Error,
    },
    #[error("cannot take commands through a socket in {}: {source}", data_dir.display())]
    Socket {
        data_dir: PathBuf,
        source: io::Error,
    },
    #[error(transparent)]
    Smtp(#[from] InvalidSmtp),
    #[error(transparent)]
    Storage(#[from] storage::Error),
}

/// A running Warder: the same one in the binary and in a test.
pub struct Server {
    address: SocketAddr,
    clock: Clock,
    storage: Storage,
    stop: oneshot::Sender<()>,
    http: JoinHandle<io::Result<()>>,
    commands: Socket,
    processing: Processing,
    saving_losses: Saving,
    sending: Option<Sending>,
}

impl Server {
    /// Starts the server. Once this returns, it takes requests.
    pub async fn start(config: Config, clock: Clock) -> Result<Self, StartError> {
        let listen_error = |source| StartError::Listen {
            address: config.listen,
            source,
        };
        let listener = TcpListener::bind(config.listen)
            .await
            .map_err(listen_error)?;
        let address = listener.local_addr().map_err(listen_error)?;

        let opening = {
            let (data_dir, clock) = (config.data_dir.clone(), clock.clone());
            spawn_blocking(move || Storage::open(&data_dir, &clock))
        };
        let storage = opening.await.expect("opening storage panicked")?;

        let base_url = config.base_url;
        let links = Links::new(base_url.unwrap_or_else(|| BaseUrl::of_listener(address)));
        let people = People::new(storage.clone(), clock.clone());
        let projects = Projects::load(storage.clone(), clock.clone()).await?;
        let losses = Losses::new(storage.clone(), clock.clone());
        let ingest = Ingest::new(
            projects.clone(),
            losses.clone(),
            storage.clone(),
            clock.clone(),
        );
        let context = commands::Context {
            people: people.clone(),
            links: links.clone(),
            server_runs: true,
        };
        let commands = Socket::open(&config.data_dir, context, clock.clone());
        let commands = commands.map_err(|source| StartError::Socket {
            data_dir: config.data_dir,
            source,
        })?;
        let (mailer, sending) = match config.smtp {
            Some(smtp) => {
                let started = Mailer::start(smtp, links.base(), clock.clone()).await?;
                (Some(started.0), Some(started.1))
            }
            None => (None, None),
        };
        let saving_losses = Saving::start(losses.clone());
        let app = App {
            links,
            people,
            issues: Issues::new(storage.clone()),
            logs: Logs::new(storage.clone(), clock.clone()),
            ingest,
            losses,
            projects,
            mailer,
        };
        let processing = Processing::start(storage.clone(), clock.clone());
        let router = pages::router(app).layer(middleware::from_fn_with_state(clock.clone(), date));
        let (stop, stopping) = oneshot::channel();
        let http = tokio::spawn(
            axum::serve(listener, router)
                .with_graceful_shutdown(async {
                    let _ = stopping.await;
                })
                .into_future(),
        );
        Ok(Self {
            address,
            clock,
            storage,
            stop,
            http,
            commands,
            processing,
            saving_losses,
            sending,
        })
    }

    /// The address it takes requests on, with the port it was given.
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// Takes no more requests and commands, lets those under way and the emails that wait finish for up to
    /// 5 seconds, and closes the data directory. What is not processed by then waits in the Backlog.
    pub async fn stop(mut self) {
        let give_up_at = self.clock.now() + TIME_TO_FINISH;
        let _ = self.stop.send(());
        let finish = async {
            let _ = tokio::join!(&mut self.http, self.commands.finish());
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
                self.commands.abort();
                if let Some(sending) = &self.sending {
                    sending.abort();
                }
            }
        }
        self.processing.stop().await;
        self.saving_losses.stop().await;
        self.storage.close().await;
    }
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
