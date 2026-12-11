//! Takes connections and encrypts them.

use std::{io, net::SocketAddr, sync::Arc, time::Duration};

use axum::serve::Listener;
use tokio::{
    net::{TcpListener, TcpStream},
    task::JoinSet,
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{ServerConfig, crypto::aws_lc_rs, pki_types::UnixTime, time_provider::TimeProvider},
    server::TlsStream,
};

use super::Serving;
use crate::Clock;

/// How long a client may take to agree on the encryption.
const TIME_TO_AGREE: Duration = Duration::from_secs(10);

/// How many clients may do so at the same time. More wait until one is done.
const MOST_AT_ONCE: usize = 512;

pub struct TlsListener {
    tcp: TcpListener,
    tls: TlsAcceptor,
    clock: Clock,
    /// Each in a task of its own, so that a slow client holds up nobody.
    agreeing: JoinSet<Option<(TlsStream<TcpStream>, SocketAddr)>>,
}

impl TlsListener {
    pub fn new(tcp: TcpListener, serving: Serving, clock: Clock) -> Self {
        let provider = Arc::new(aws_lc_rs::default_provider());
        let time = Arc::new(Time(clock.clone()));
        let mut config = ServerConfig::builder_with_details(provider, time)
            .with_safe_default_protocol_versions()
            .expect("the provider has what TLS 1.2 and 1.3 need")
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(serving));
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Self {
            tcp,
            tls: TlsAcceptor::from(Arc::new(config)),
            clock,
            agreeing: JoinSet::new(),
        }
    }
}

impl Listener for TlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            tokio::select! {
                // It deals with errors itself.
                (stream, address) = Listener::accept(&mut self.tcp),
                    if self.agreeing.len() < MOST_AT_ONCE =>
                {
                    let agreeing = self.tls.accept(stream);
                    let clock = self.clock.clone();
                    self.agreeing.spawn(async move {
                        let give_up_at = clock.now() + TIME_TO_AGREE;
                        tokio::select! {
                            // Scanners fail here all the time, so it is not logged.
                            agreed = agreeing => Some((agreed.ok()?, address)),
                            () = clock.sleep_until(give_up_at) => None,
                        }
                    });
                }
                Some(agreed) = self.agreeing.join_next() => {
                    if let Ok(Some(connection)) = agreed {
                        return connection;
                    }
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.tcp.local_addr()
    }
}

/// The [`Clock`], for rustls.
#[derive(Debug)]
pub struct Time(pub Clock);

impl TimeProvider for Time {
    fn current_time(&self) -> Option<UnixTime> {
        let since_1970 = Duration::try_from(self.0.now().as_duration()).ok()?;
        Some(UnixTime::since_unix_epoch(since_1970))
    }
}
