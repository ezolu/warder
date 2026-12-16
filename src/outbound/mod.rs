//! The way out for Channels (ADR 0025). Whoever can add a Channel chooses where the server connects to, so this is what
//! keeps them out of the network that the server stands in.
//!
//! [`Connector`] makes every connection for a Channel. At each attempt it looks the name up once, checks every address in
//! the answer, and connects to one of those, so a name that leads elsewhere a moment later gains nothing. It uses no
//! proxy and follows no redirect, and reads no more of an answer than its caller asks for. [`hosts`] has what the Operator lists, and [`addresses`] which addresses are public.
//! [`http`] is the one HTTP client, which also asks the certificate authority.

mod addresses;
mod hosts;
pub mod http;

use std::{
    io,
    net::{IpAddr, SocketAddr},
    pin::Pin,
    sync::Arc,
    time::Duration,
};

use axum::{
    body::Bytes,
    http::{HeaderMap, Request, Response, StatusCode, header},
};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use std::task::{Context, Poll};

use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpStream, lookup_host},
};
use tokio_rustls::{
    client::TlsStream,
    rustls::{self, pki_types::ServerName},
};
use url::{Host, Url};

pub(crate) use self::addresses::is_public;
pub use self::hosts::{ChannelHosts, InvalidChannelHosts};
use crate::Clock;

/// How long one attempt may take, from looking the name up to the answer (ADR 0024).
pub const TIME_TO_SEND: Duration = Duration::from_secs(10);

/// To how many of the addresses of a name a connection is tried. A name can have hundreds.
const MOST_TRIED: usize = 4;

/// Where Channels may lead, and how they get there. The Operator decides it, and no page changes it.
#[derive(Clone)]
pub struct Outbound {
    /// What is allowed beside public addresses over TLS.
    pub hosts: ChannelHosts,
    /// Whether nothing else is allowed, public or not.
    pub only_listed: bool,
    /// The certificates, in PEM, that are trusted. If there are none, they are those that the system trusts.
    pub trusted: Option<String>,
    pub network: Arc<dyn Network>,
}

impl Default for Outbound {
    /// Every public address over TLS, in the system's own network.
    fn default() -> Self {
        Self {
            hosts: ChannelHosts::default(),
            only_listed: false,
            trusted: None,
            network: Arc::new(SystemNetwork),
        }
    }
}

/// Looks names up and connects. What may be connected to is not decided here, so that a test with a network of its own
/// still tries all of that.
pub trait Network: Send + Sync {
    /// The addresses of `name`.
    fn look_up(
        &self,
        name: String,
    ) -> Pin<Box<dyn Future<Output = io::Result<Vec<IpAddr>>> + Send>>;

    fn connect(
        &self,
        to: SocketAddr,
    ) -> Pin<Box<dyn Future<Output = io::Result<TcpStream>> + Send>>;
}

struct SystemNetwork;

impl Network for SystemNetwork {
    fn look_up(
        &self,
        name: String,
    ) -> Pin<Box<dyn Future<Output = io::Result<Vec<IpAddr>>> + Send>> {
        Box::pin(async move {
            let found = lookup_host((name, 0)).await?;
            Ok(found.map(|address| address.ip()).collect())
        })
    }

    fn connect(
        &self,
        to: SocketAddr,
    ) -> Pin<Box<dyn Future<Output = io::Result<TcpStream>> + Send>> {
        Box::pin(TcpStream::connect(to))
    }
}

/// Why there was no answer. It is stored and shown to whoever runs the Channel, so it holds nothing that came from the
/// other side and nothing of the Channel's settings. Never rename one.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Problem {
    /// One of the addresses is not public, and the Operator has not listed it.
    Blocked,
    /// The connection would not be encrypted, and the Operator has not allowed that.
    Unencrypted,
    /// The Operator allows only what is listed, and this is not.
    NotListed,
    /// The name has no address.
    NoAddress,
    NoConnection,
    /// The certificate is not one for this host that the server trusts.
    Certificate,
    /// There was a connection, but it could not be encrypted.
    NoEncryption,
    /// What came back is not an HTTP answer, or the connection ended before it.
    NoAnswer,
    TimeIsUp,
}

/// What is read of an answer.
#[derive(Clone, Debug)]
pub struct Answer {
    pub status: StatusCode,
    /// How long the receiver asks to be left alone with `Retry-After`, if it says, and if that is in the future.
    pub wait: Option<SignedDuration>,
    pub headers: HeaderMap,
    /// As much of the body as the caller asked to keep. `None` if there was more, or if it asked for none.
    pub body: Option<Bytes>,
}

/// What `Retry-After` asks for: a number of seconds, or a time as HTTP writes it (RFC 9110).
fn wait_asked(value: &[u8], now: Timestamp) -> Option<SignedDuration> {
    let value = std::str::from_utf8(value).ok()?.trim();
    let wait = match value.parse::<u32>() {
        Ok(seconds) => SignedDuration::from_secs(seconds.into()),
        Err(_) => {
            let until = jiff::fmt::rfc2822::parse(value).ok()?.timestamp();
            until.duration_since(now)
        }
    };
    wait.is_positive().then_some(wait)
}

/// Makes the connections for Channels. Cloning it is cheap.
#[derive(Clone)]
pub struct Connector {
    outbound: Arc<Outbound>,
    clock: Clock,
}

/// A connection that a Channel may use, encrypted or not.
pub enum Connected {
    Plain(TcpStream),
    Encrypted(Box<TlsStream<TcpStream>>),
}

impl Connected {
    /// The address that it leads to.
    pub fn peer_addr(&self) -> io::Result<SocketAddr> {
        match self {
            Self::Plain(stream) => stream.peer_addr(),
            Self::Encrypted(stream) => stream.get_ref().0.peer_addr(),
        }
    }
}

impl std::fmt::Debug for Connected {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Connected")
    }
}

impl AsyncRead for Connected {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_read(context, buffer),
            Self::Encrypted(stream) => Pin::new(stream).poll_read(context, buffer),
        }
    }
}

impl AsyncWrite for Connected {
    fn poll_write(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_write(context, buffer),
            Self::Encrypted(stream) => Pin::new(stream).poll_write(context, buffer),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_flush(context),
            Self::Encrypted(stream) => Pin::new(stream).poll_flush(context),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_shutdown(context),
            Self::Encrypted(stream) => Pin::new(stream).poll_shutdown(context),
        }
    }
}

impl Connector {
    pub fn new(outbound: Outbound, clock: Clock) -> Self {
        let outbound = Arc::new(outbound);
        Self { outbound, clock }
    }

    /// Sends `request` to `address` in one attempt, and returns the answer, with as many bytes of its body as `keep` says
    /// for its status. The rest of the body is not read, and none of it if that is 0.
    pub async fn send(
        &self,
        address: &Url,
        request: Request<Full<Bytes>>,
        keep: impl FnOnce(StatusCode) -> usize,
    ) -> Result<Answer, Problem> {
        let time_is_up = self.clock.sleep_until(self.clock.now() + TIME_TO_SEND);
        let sending = async {
            let stream = self.connect(address).await?;
            let read = async |answer: Response<Incoming>| {
                let wait = answer.headers().get(header::RETRY_AFTER);
                let wait = wait.and_then(|it| wait_asked(it.as_bytes(), self.clock.now()));
                let (head, mut incoming) = answer.into_parts();
                let keep = keep(head.status);
                let mut body = (keep > 0).then(Vec::new);
                while let Some(kept) = &mut body
                    && let Some(frame) = incoming.frame().await
                {
                    if let Ok(data) = frame?.into_data() {
                        match kept.len() + data.len() <= keep {
                            true => kept.extend_from_slice(&data),
                            false => body = None,
                        }
                    }
                }
                Ok(Answer {
                    status: head.status,
                    wait,
                    headers: head.headers,
                    body: body.map(Bytes::from),
                })
            };
            let sent = http::exchange(stream, request, read).await;
            sent.map_err(|_| Problem::NoAnswer)
        };
        tokio::select! {
            sent = sending => sent,
            () = time_is_up => Err(Problem::TimeIsUp),
        }
    }

    /// Connects to the host and port of `address`, encrypted if it is `https`.
    async fn connect(&self, address: &Url) -> Result<Connected, Problem> {
        let (Some(host), Some(port)) = (address.host(), address.port_or_known_default()) else {
            return Err(Problem::NoAddress);
        };
        self.connect_to(host.to_owned(), port, address.scheme() == "https")
            .await
    }

    /// Connects to `port` of `host`, and encrypts the connection with TLS from the start if `is_encrypted`, checking
    /// that the certificate is for `host`. This has no time limit, so the caller needs one, such as [`TIME_TO_SEND`].
    pub async fn connect_to(
        &self,
        host: Host,
        port: u16,
        is_encrypted: bool,
    ) -> Result<Connected, Problem> {
        let found = self.allowed(&host, port, is_encrypted).await?;

        let mut connected = Err(Problem::NoConnection);
        for address in found.into_iter().take(MOST_TRIED) {
            let connecting = self.outbound.network.connect((address, port).into());
            if let Ok(stream) = connecting.await {
                connected = Ok(stream);
                break;
            }
        }
        let stream = connected?;
        if !is_encrypted {
            return Ok(Connected::Plain(stream));
        }

        let name = match host {
            Host::Domain(name) => ServerName::try_from(name).map_err(|_| Problem::Certificate)?,
            Host::Ipv4(address) => IpAddr::from(address).into(),
            Host::Ipv6(address) => IpAddr::from(address).into(),
        };
        let trusted = self.outbound.trusted.clone();
        let tls = http::tls(trusted, self.clock.clone()).await;
        let tls = tls.map_err(|error| {
            tracing::error!(%error, "no Channel can connect");
            Problem::NoEncryption
        })?;
        match tls.connect(name, stream).await {
            Ok(stream) => Ok(Connected::Encrypted(Box::new(stream))),
            Err(error) if is_about_certificate(&error) => Err(Problem::Certificate),
            Err(_) => Err(Problem::NoEncryption),
        }
    }

    /// The addresses of `host`, if a Channel may connect to every one of them.
    async fn allowed(
        &self,
        host: &Host,
        port: u16,
        is_encrypted: bool,
    ) -> Result<Vec<IpAddr>, Problem> {
        let Outbound {
            hosts,
            only_listed,
            network,
            ..
        } = &*self.outbound;
        let listed = hosts.find(host, port);
        if *only_listed && listed.is_none() {
            return Err(Problem::NotListed);
        }
        if !is_encrypted && !listed.is_some_and(|it| it.allows_unencrypted) {
            return Err(Problem::Unencrypted);
        }
        let found = match host {
            Host::Ipv4(address) => vec![IpAddr::from(*address)],
            Host::Ipv6(address) => vec![IpAddr::from(*address)],
            Host::Domain(name) => {
                let found = network.look_up(name.clone()).await;
                found.map_err(|_| Problem::NoAddress)?
            }
        };
        if found.is_empty() {
            return Err(Problem::NoAddress);
        }
        // An IPv4 address that is written as an IPv6 one is the same address.
        let found: Vec<_> = found.iter().map(IpAddr::to_canonical).collect();
        let is_allowed = |address: &IpAddr| {
            addresses::is_public(*address)
                || listed.is_some_and(|listed| listed.addresses.contains(address))
        };
        match found.iter().all(is_allowed) {
            true => Ok(found),
            false => Err(Problem::Blocked),
        }
    }
}

fn is_about_certificate(error: &io::Error) -> bool {
    let inner = error.get_ref().and_then(|it| it.downcast_ref());
    matches!(inner, Some(rustls::Error::InvalidCertificate(_)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_receiver_asks_to_wait_in_seconds_or_until_a_time() {
        let now: Timestamp = "2030-01-01T00:00:00Z".parse().unwrap();
        let asked = |value: &str| wait_asked(value.as_bytes(), now).map(|it| it.as_secs());
        assert_eq!(asked("120"), Some(120));
        assert_eq!(asked(" 7 "), Some(7));
        assert_eq!(asked("Tue, 01 Jan 2030 00:10:00 GMT"), Some(600));
        for nothing in [
            "0",
            "-5",
            "soon",
            "",
            "Mon, 31 Dec 2029 23:00:00 GMT",
            "99999999999999",
        ] {
            assert_eq!(asked(nothing), None, "{nothing}");
        }
    }
}
