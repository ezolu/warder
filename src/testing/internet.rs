//! A network made up for one test, with receivers in it that keep what they are sent. They are on this computer, whatever
//! addresses they have there, and nothing leads to the real one.

use std::{
    collections::HashMap,
    io,
    net::{IpAddr, SocketAddr},
    pin::Pin,
    sync::{Arc, Mutex},
};

use crate::{Network, Outbound};
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::mpsc,
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{ServerConfig, crypto::aws_lc_rs, pki_types::PrivatePkcs8KeyDer},
};

use super::soon;

/// Names, the addresses they lead to, and who is there. A clone is the same one.
#[derive(Clone)]
pub struct Internet(Arc<Inside>);

struct Inside {
    /// Signs the certificates of every receiver.
    authority: Issuer<'static, KeyPair>,
    /// In PEM.
    trusted: String,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// What each lookup of a name finds. The last one stays.
    names: HashMap<String, Vec<Vec<IpAddr>>>,
    /// Where those on this computer listen.
    there: HashMap<SocketAddr, SocketAddr>,
    hangs: Option<Step>,
    /// Takes connections, and never says anything.
    silent: Option<std::net::TcpListener>,
    looked_up: Vec<String>,
    connected_to: Vec<SocketAddr>,
}

/// Where an attempt can hang.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    LookUp,
    Connect,
    Encrypt,
}

impl Default for Internet {
    fn default() -> Self {
        Self::new()
    }
}

impl Internet {
    /// One without any names.
    pub fn new() -> Self {
        let key = KeyPair::generate().unwrap();
        let mut authority = CertificateParams::default();
        authority.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let trusted = authority.self_signed(&key).unwrap().pem();
        Self(Arc::new(Inside {
            authority: Issuer::new(authority, key),
            trusted,
            state: Mutex::default(),
        }))
    }

    /// What Warder needs to be in this network, with `hosts` as the Operator lists them.
    pub fn outbound(&self, hosts: &str, only_listed: bool) -> Outbound {
        Outbound {
            hosts: hosts.parse().unwrap(),
            only_listed,
            trusted: Some(self.0.trusted.clone()),
            network: Arc::new(self.clone()),
        }
    }

    /// The certificate that everyone there trusts, in PEM.
    pub fn trusted(&self) -> &str {
        &self.0.trusted
    }

    /// Lets lookups of `name` find `answers`, one after the other. The last one stays.
    pub fn name(&self, name: &str, answers: &[&[&str]]) {
        let answers = answers.iter().map(|answer| {
            let addresses = answer.iter().map(|address| address.parse().unwrap());
            addresses.collect()
        });
        let answers = answers.collect();
        self.state(|state| state.names.insert(name.to_owned(), answers));
    }

    /// Someone who takes encrypted requests at `address`, with a certificate for `name`, which leads there.
    pub async fn receiver(&self, name: &str, address: &str) -> Receiver {
        self.name(name, &[&[address]]);
        self.receiver_at(&format!("{}:443", in_url(address)), Some(name))
            .await
    }

    /// The same at an address with its port, to which no name leads yet. Without `certificate_for`, the requests are not
    /// encrypted.
    pub async fn receiver_at(&self, address: &str, certificate_for: Option<&str>) -> Receiver {
        let tls = certificate_for.map(|name| self.certificate(name));
        let receiver = Receiver::start(tls).await;
        self.place(address, &receiver);
        receiver
    }

    /// Puts `receiver`, which may be from another network, at `address`.
    pub fn place(&self, address: &str, receiver: &Receiver) {
        self.place_at(address, receiver.address);
    }

    /// Puts whoever really listens at `there` at `address`.
    pub fn place_at(&self, address: &str, there: SocketAddr) {
        let address = address.parse().unwrap();
        self.state(|state| state.there.insert(address, there));
    }

    /// What encrypts the connections of someone with a certificate for `name`, which everyone there trusts.
    pub fn certificate(&self, name: &str) -> TlsAcceptor {
        let key = KeyPair::generate().unwrap();
        let params = CertificateParams::new([name.to_owned()]).unwrap();
        let certificate = params.signed_by(&key, &self.0.authority).unwrap();
        let key = PrivatePkcs8KeyDer::from(key.serialize_der());
        let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![certificate.der().clone()], key.into())
            .unwrap();
        TlsAcceptor::from(Arc::new(config))
    }

    /// From now on, every attempt stops at `step` and goes no further.
    pub fn hang(&self, step: Step) {
        self.state(|state| state.hangs = Some(step));
    }

    /// The names that were looked up, in order.
    pub fn looked_up(&self) -> Vec<String> {
        self.state(|state| state.looked_up.clone())
    }

    /// The addresses to which a connection was tried, in order.
    pub fn connected_to(&self) -> Vec<String> {
        self.state(|state| state.connected_to.iter().map(ToString::to_string).collect())
    }

    fn state<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        change(&mut self.0.state.lock().unwrap())
    }
}

/// An IP address as it stands in front of a port.
pub fn in_url(address: &str) -> String {
    match address.contains(':') {
        true => format!("[{address}]"),
        false => address.to_owned(),
    }
}

impl Network for Internet {
    fn look_up(
        &self,
        name: String,
    ) -> Pin<Box<dyn Future<Output = io::Result<Vec<IpAddr>>> + Send>> {
        let (hangs, answer) = self.state(|state| {
            state.looked_up.push(name.clone());
            let answers = state.names.get_mut(&name);
            let answer = answers.map(|answers| match answers.len() {
                1 => answers[0].clone(),
                _ => answers.remove(0),
            });
            (state.hangs == Some(Step::LookUp), answer)
        });
        Box::pin(async move {
            if hangs {
                std::future::pending::<()>().await;
            }
            answer.ok_or_else(|| io::ErrorKind::NotFound.into())
        })
    }

    fn connect(
        &self,
        to: SocketAddr,
    ) -> Pin<Box<dyn Future<Output = io::Result<TcpStream>> + Send>> {
        let (hangs, there) = self.state(|state| {
            state.connected_to.push(to);
            if state.hangs == Some(Step::Encrypt) {
                let listen = || std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                let silent = state.silent.get_or_insert_with(listen);
                return (false, Some(silent.local_addr().unwrap()));
            }
            let there = state.there.get(&to).copied();
            (state.hangs == Some(Step::Connect), there)
        });
        Box::pin(async move {
            if hangs {
                std::future::pending::<()>().await;
            }
            match there {
                Some(there) => TcpStream::connect(there).await,
                None => Err(io::ErrorKind::ConnectionRefused.into()),
            }
        })
    }
}

/// A server on this computer that takes HTTP requests, such as a webhook's or a chat provider's.
pub struct Receiver {
    /// Where it really listens.
    pub address: SocketAddr,
    replies: Replies,
    requests: mpsc::UnboundedReceiver<Received>,
}

type Replies = Arc<Mutex<Reply>>;

#[derive(Clone)]
enum Reply {
    /// Then the connection stays open until the client leaves.
    Says(Vec<u8>),
    /// Again and again, for as long as the client takes it.
    Repeats(&'static str, &'static str),
}

/// A request that a [`Receiver`] was sent.
#[derive(Debug)]
pub struct Received {
    /// Such as `POST /hooks/1 HTTP/1.1`.
    pub line: String,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl Received {
    #[track_caller]
    pub fn header(&self, name: &str) -> &str {
        let value = self.headers.get(name);
        let value = value.unwrap_or_else(|| panic!("no {name} in {self:?}"));
        value.to_str().unwrap()
    }

    pub fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

impl Receiver {
    async fn start(tls: Option<TlsAcceptor>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let usual = b"HTTP/1.1 204 No Content\r\n\r\n".to_vec();
        let replies = Arc::new(Mutex::new(Reply::Says(usual)));
        let (keep, requests) = mpsc::unbounded_channel();
        let answered = replies.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (tls, replies, keep) = (tls.clone(), answered.clone(), keep.clone());
                // A client may leave at any time.
                tokio::spawn(async move {
                    match tls {
                        Some(tls) => answer(tls.accept(stream).await?, &replies, &keep).await,
                        None => answer(stream, &replies, &keep).await,
                    }
                });
            }
        });
        Self {
            address,
            replies,
            requests,
        }
    }

    /// Waits for the next request, in the order in which they came.
    pub async fn next(&mut self) -> Received {
        soon(self.requests.recv()).await.unwrap()
    }

    /// Whether every request has been looked at.
    pub fn is_empty(&self) -> bool {
        self.requests.is_empty()
    }

    /// From now on answers with exactly `answer`, and leaves the connection open. If it is empty or not all of one, the
    /// client waits.
    pub fn reply(&self, answer: &str) {
        *self.replies.lock().unwrap() = Reply::Says(answer.as_bytes().to_vec());
    }

    /// From now on answers with `start`, and then with `more` for as long as the client takes it.
    pub fn reply_without_end(&self, start: &'static str, more: &'static str) {
        *self.replies.lock().unwrap() = Reply::Repeats(start, more);
    }
}

async fn answer(
    stream: impl AsyncRead + AsyncWrite + Unpin,
    replies: &Replies,
    keep: &mpsc::UnboundedSender<Received>,
) -> io::Result<()> {
    let mut stream = BufReader::new(stream);
    let mut head = Vec::new();
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).await? == 0 {
            return Ok(());
        }
        match line.trim_end() {
            "" => break,
            line => head.push(line.to_owned()),
        }
    }
    let headers = head.iter().skip(1).map(|line| {
        let (name, value) = line.split_once(": ").unwrap();
        let name: HeaderName = name.parse().unwrap();
        (name, HeaderValue::from_str(value).unwrap())
    });
    let headers: HeaderMap = headers.collect();
    let length = headers.get("content-length");
    let length = length.map_or(0, |length| length.to_str().unwrap().parse().unwrap());
    let mut body = vec![0; length];
    stream.read_exact(&mut body).await?;
    let line = head.swap_remove(0);
    // The test may have ended.
    let _ = keep.send(Received {
        line,
        headers,
        body,
    });
    let reply = replies.lock().unwrap().clone();
    match reply {
        Reply::Says(answer) => stream.write_all(&answer).await?,
        Reply::Repeats(start, more) => {
            stream.write_all(start.as_bytes()).await?;
            loop {
                stream.write_all(more.as_bytes()).await?;
            }
        }
    }
    stream.flush().await?;
    // Until the client leaves.
    while stream.read(&mut [0; 64]).await? > 0 {}
    Ok(())
}
