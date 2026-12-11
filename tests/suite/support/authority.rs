//! A certificate authority in Docker, and the way between it, Warder and people. No test asks a real one.

use std::{
    fs, io,
    net::SocketAddr,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use jiff::Timestamp;
use pem::Pem;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional},
    net::{TcpListener, TcpStream},
    sync::watch,
    task::AbortHandle,
};
use tokio_rustls::{
    TlsAcceptor, TlsConnector,
    client::TlsStream,
    rustls::{
        ClientConfig, RootCertStore, ServerConfig,
        crypto::aws_lc_rs,
        pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName, pem::PemObject},
    },
};
use warder::Tls;
use x509_parser::parse_x509_certificate;

use super::{PATIENCE, container::docker, soon};

/// Pebble, which Let's Encrypt makes for tests like these.
const IMAGE: &str = "ghcr.io/letsencrypt/pebble:2.10.1\
    @sha256:ddf230642b1a584f519f32e347de1b05a6e4c1f6c35c1863b33effeab5f78199";

/// The host that the tests get certificates for.
pub const HOST: &str = "warder.example.com";
pub const BASE_URL: &str = "https://warder.example.com";

/// Where port 80 of [`HOST`] leads.
#[derive(Clone, Copy)]
enum Way {
    /// It is not known yet, so requests wait.
    Unknown,
    To(SocketAddr),
    Nowhere,
}

/// Dropping it removes its container.
pub struct Authority {
    container: String,
    address: String,
    management: String,
    /// What the authority itself serves with, which is made anew for each test.
    certificate: String,
    private_key: Vec<u8>,
    trusts_authority: TlsConnector,
    trusts_issued: TlsConnector,
    way: watch::Sender<Way>,
    is_down: Arc<AtomicBool>,
    tasks: Vec<AbortHandle>,
}

/// What Warder shows to a client that trusts the authority.
#[derive(Clone, Debug, PartialEq)]
pub struct Shown {
    pub certificate: CertificateDer<'static>,
    pub not_before: Timestamp,
    pub not_after: Timestamp,
}

fn trusting(pem: &str) -> TlsConnector {
    let mut roots = RootCertStore::empty();
    let certificate = CertificateDer::from_pem_slice(pem.as_bytes()).unwrap();
    roots.add(certificate).unwrap();
    let config = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    TlsConnector::from(Arc::new(config))
}

impl Authority {
    pub async fn start() -> Self {
        // Containers reach this computer at another address than 127.0.0.1 on Linux.
        let here = if cfg!(target_os = "linux") {
            "0.0.0.0:0"
        } else {
            "127.0.0.1:0"
        };
        let port_80 = TcpListener::bind(here).await.unwrap();

        let made = rcgen::generate_simple_self_signed(["127.0.0.1".to_owned()]).unwrap();
        let files = tempfile::tempdir().unwrap();
        let config = json!({ "pebble": {
            "listenAddress": "0.0.0.0:14000",
            "managementListenAddress": "0.0.0.0:15000",
            "certificate": "/files/certificate",
            "privateKey": "/files/private",
            "httpPort": port_80.local_addr().unwrap().port(),
            "tlsPort": 443,
            "profiles": { "default": { "description": "", "validityPeriod": 90 * 24 * 60 * 60 } },
        }});
        fs::write(files.path().join("config.json"), config.to_string()).unwrap();
        fs::write(files.path().join("certificate"), made.cert.pem()).unwrap();
        fs::write(
            files.path().join("private"),
            made.signing_key.serialize_pem(),
        )
        .unwrap();
        let container = docker(&[
            "create",
            &format!("--add-host={HOST}:host-gateway"),
            "--publish=127.0.0.1::14000",
            "--publish=127.0.0.1::15000",
            "--env=PEBBLE_VA_NOSLEEP=1",
            // It would refuse some requests at random, and check the host for only half the orders.
            "--env=PEBBLE_WFE_NONCEREJECT=0",
            "--env=PEBBLE_AUTHZREUSE=0",
            IMAGE,
            "-config=/files/config.json",
            "-strict",
        ]);
        let (way, _) = watch::channel(Way::Unknown);
        let mut authority = Self {
            container,
            address: String::new(),
            management: String::new(),
            trusts_authority: trusting(&made.cert.pem()),
            // Replaced below, once the authority has made its own.
            trusts_issued: trusting(&made.cert.pem()),
            certificate: made.cert.pem(),
            private_key: made.signing_key.serialize_der(),
            way,
            is_down: Arc::default(),
            tasks: Vec::new(),
        };
        let from = format!("{}/.", files.path().display());
        docker(&["cp", &from, &format!("{}:/files", authority.container)]);
        docker(&["start", &authority.container]);
        authority.address = docker(&["port", &authority.container, "14000/tcp"]);
        authority.management = docker(&["port", &authority.container, "15000/tcp"]);
        let way = authority.way.subscribe();
        let leading = tokio::spawn(lead(port_80, way)).abort_handle();
        authority.tasks.push(leading);

        let started = Instant::now();
        let root = loop {
            match authority.ask_management("GET", "/roots/0", "").await {
                Ok(root) => break root,
                Err(error) => assert!(started.elapsed() < PATIENCE, "{error}"),
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        authority.trusts_issued = trusting(&root);
        authority
    }

    /// The directory, for `ACME_DIRECTORY`.
    pub fn directory(&self) -> String {
        format!("https://{}/dir", self.address)
    }

    /// What has to be trusted to ask the authority, in PEM.
    pub fn certificate(&self) -> &str {
        &self.certificate
    }

    /// For a server in the test's process.
    pub fn tls(&self) -> Tls {
        Tls {
            redirect_from: "127.0.0.1:0".parse().unwrap(),
            directory: self.directory().parse().unwrap(),
            trusted: Some(self.certificate.clone()),
        }
    }

    /// The same authority, as if it were one that never says when to renew. The test can take it down.
    pub async fn tls_without_advice(&mut self) -> Tls {
        let answer = ask(&self.trusts_authority, &self.address, "GET", "/dir", "").await;
        let mut directory: Value = serde_json::from_str(&answer.unwrap()).unwrap();
        let removed = directory.as_object_mut().unwrap().remove("renewalInfo");
        assert!(removed.is_some(), "{directory}");
        let directory = directory.to_string();

        let key = PrivatePkcs8KeyDer::from(self.private_key.clone());
        let certificate = CertificateDer::from_pem_slice(self.certificate.as_bytes()).unwrap();
        let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![certificate], key.into())
            .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let is_down = self.is_down.clone();
        let answering = tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                if is_down.load(Ordering::Relaxed) {
                    continue;
                }
                let mut stream = acceptor.accept(stream).await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    request.push(stream.read_u8().await.unwrap());
                }
                let length = directory.len();
                let answer = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n{directory}"
                );
                stream.write_all(answer.as_bytes()).await.unwrap();
                stream.shutdown().await.unwrap();
            }
        });
        self.tasks.push(answering.abort_handle());
        Tls {
            directory: format!("https://{address}/dir").parse().unwrap(),
            ..self.tls()
        }
    }

    /// From now on, port 80 of the host leads to `address`. Until the first call, requests there wait.
    pub fn lead_to(&self, address: SocketAddr) {
        self.way.send_replace(Way::To(address));
    }

    /// Whether [`Authority::tls_without_advice`] leads to an authority that hangs up on everyone.
    pub fn set_down(&self, is_down: bool) {
        self.is_down.store(is_down, Ordering::Relaxed);
    }

    /// From now on, port 80 of the host leads nowhere, so the authority gives no first certificate. It can
    /// still renew one: even when told not to, it skips the check of a host that it knows once in a while.
    pub fn lead_nowhere(&self) {
        self.way.send_replace(Way::Nowhere);
    }

    /// From now on, says that `certificate` should be renewed between `start` and `end`.
    pub async fn advise(&self, shown: &Shown, start: Timestamp, end: Timestamp) {
        let certificate = Pem::new("CERTIFICATE", shown.certificate.to_vec());
        let certificate = pem::encode(&certificate);
        let window = json!({ "suggestedWindow": {
            "start": start.to_string(),
            "end": end.to_string(),
        }});
        let body = json!({ "Certificate": certificate, "ARIResponse": window.to_string() });
        let body = body.to_string();
        self.ask_management("POST", "/set-renewal-info/", &body)
            .await
            .unwrap();
    }

    /// From now on, the authority answers nobody.
    pub fn pause(&self) {
        docker(&["pause", &self.container]);
    }

    pub fn go_on(&self) {
        docker(&["unpause", &self.container]);
    }

    /// Everything that the authority logged.
    pub fn log(&self) -> String {
        docker(&["logs", &self.container])
    }

    /// Connects to Warder at `address` as a client that trusts the authority.
    pub async fn connect(&self, address: SocketAddr) -> io::Result<TlsStream<TcpStream>> {
        let name = ServerName::try_from(HOST).unwrap();
        let stream = TcpStream::connect(address).await?;
        self.trusts_issued.connect(name, stream).await
    }

    /// The certificate that Warder shows at `address`, if it has a valid one.
    pub async fn shown_at(&self, address: SocketAddr) -> Option<Shown> {
        let stream = soon(self.connect(address)).await.ok()?;
        let certificates = stream.get_ref().1.peer_certificates().unwrap();
        let certificate = certificates[0].clone().into_owned();
        let (_, parsed) = parse_x509_certificate(&certificate).unwrap();
        let time =
            |time: x509_parser::time::ASN1Time| Timestamp::from_second(time.timestamp()).unwrap();
        let validity = parsed.validity();
        let (not_before, not_after) = (time(validity.not_before), time(validity.not_after));
        Some(Shown {
            not_before,
            not_after,
            certificate,
        })
    }

    /// An address for plain HTTP from which everything goes to Warder at `address` over TLS, for the tests'
    /// clients. They see an answer only if Warder's certificate is valid.
    pub async fn tunnel_to(&mut self, address: SocketAddr) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tunnel = format!("http://{}", listener.local_addr().unwrap());
        let tls = self.trusts_issued.clone();
        let leading = tokio::spawn(async move {
            loop {
                let (mut near, _) = listener.accept().await.unwrap();
                let tls = tls.clone();
                tokio::spawn(async move {
                    let name = ServerName::try_from(HOST).unwrap();
                    let far = TcpStream::connect(address).await?;
                    let mut far = tls.connect(name, far).await?;
                    copy_bidirectional(&mut near, &mut far).await
                });
            }
        });
        self.tasks.push(leading.abort_handle());
        tunnel
    }

    async fn ask_management(&self, method: &str, path: &str, body: &str) -> io::Result<String> {
        ask(&self.trusts_authority, &self.management, method, path, body).await
    }
}

impl Drop for Authority {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
        let remove = ["rm", "--force", "--volumes", &self.container];
        let _ = Command::new("docker").args(remove).output();
    }
}

/// Passes on what comes to `port_80`, as the host's address and its server would.
async fn lead(port_80: TcpListener, way: watch::Receiver<Way>) {
    loop {
        let (mut from, _) = port_80.accept().await.unwrap();
        let mut way = way.clone();
        tokio::spawn(async move {
            let way = way.wait_for(|way| !matches!(way, Way::Unknown)).await;
            let Ok(Way::To(address)) = way.map(|way| *way) else {
                return Ok((0, 0));
            };
            let mut to = TcpStream::connect(address).await?;
            copy_bidirectional(&mut from, &mut to).await
        });
    }
}

/// Sends one request to the authority, which must answer it with 200, and returns the body.
async fn ask(
    tls: &TlsConnector,
    address: &str,
    method: &str,
    path: &str,
    body: &str,
) -> io::Result<String> {
    let name = ServerName::try_from("127.0.0.1").unwrap();
    let mut stream = tls
        .connect(name, TcpStream::connect(address).await?)
        .await?;
    // In HTTP/1.0 an answer has no chunks, and ends with the connection.
    let length = body.len();
    let request = format!(
        "{method} {path} HTTP/1.0\r\nhost: {address}\r\nuser-agent: test\r\ncontent-length: {length}\r\n\r\n{body}"
    );
    stream.write_all(request.as_bytes()).await?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer).await?;
    let (head, body) = answer.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.0 200"), "{answer}");
    Ok(body.to_owned())
}
