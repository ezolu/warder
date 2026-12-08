//! Asks a certificate authority for a certificate (RFC 8555), and when to renew it (RFC 9773).

use std::{error::Error as StdError, pin::Pin, sync::Arc, time::Duration};

use axum::{
    body::Bytes,
    http::{HeaderValue, Request, Uri, header, uri::Scheme},
};
use http_body_util::{BodyExt, Limited};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use instant_acme::{
    Account, AccountCredentials, AuthorizationStatus, BodyWrapper, BytesResponse,
    CertificateIdentifier, ChallengeType, HttpClient, Identifier, NewAccount, NewOrder, Order,
    OrderStatus,
};
use jiff::Timestamp;
use rcgen::{CertificateParams, DistinguishedName, KeyPair};
use rusqlite::OptionalExtension;
use tokio::{net::TcpStream, task::spawn_blocking};
use tokio_rustls::{
    TlsConnector,
    rustls::{
        ClientConfig, RootCertStore,
        crypto::aws_lc_rs,
        pki_types::{CertificateDer, ServerName, pem::PemObject},
    },
};

use super::{Challenge, Tls, certificate::Stored, listener::Time};
use crate::{
    Clock,
    storage::{self, Storage},
};

/// The longest answer that is read, in bytes.
const LONGEST_ANSWER: usize = 1024 * 1024;

/// The first and the longest pause before the authority is asked whether it is done. Each is twice as long
/// as the one before.
const PAUSES: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(8)];

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("the certificate authority: {0}")]
    Acme(#[from] instant_acme::Error),
    #[error("the certificate authority could not check that {host} leads here: {reason}")]
    NotConfirmed { host: String, reason: String },
    #[error("the certificate authority does not offer to check the host over HTTP")]
    NoHttpChallenge,
    #[error("the certificate authority ended the order as {0:?}")]
    Ended(OrderStatus),
    #[error("cannot tell which certificate authorities to trust: {0}")]
    NoTrust(String),
    #[error("cannot ask for a certificate: {0}")]
    Request(#[from] rcgen::Error),
    #[error(transparent)]
    Storage(#[from] storage::Error),
}

/// When the authority wants a certificate to be renewed.
pub struct Advice {
    pub start: Timestamp,
    pub end: Timestamp,
    /// How long until it wants to be asked again.
    pub ask_again_in: Duration,
}

/// The authority. Nothing here has a time limit: whoever calls it has one.
pub struct Authority {
    pub tls: Tls,
    pub host: String,
    pub challenge: Challenge,
    pub storage: Storage,
    pub clock: Clock,
}

impl Authority {
    /// Gets a certificate with a new key. `replaces` is the one it takes the place of, for an authority that
    /// gives [`Advice`].
    pub async fn issue(&self, replaces: Option<&CertificateDer<'_>>) -> Result<Stored, Error> {
        let account = self.account().await?;
        let identifiers = [Identifier::Dns(self.host.clone())];
        let mut order = NewOrder::new(&identifiers);
        if let Some(replaces) = replaces {
            order = order.replaces(identify(replaces)?);
        }
        let mut order = account.new_order(&order).await?;

        self.confirm_host(&mut order).await?;
        match self.wait_while(&mut order, OrderStatus::Pending).await? {
            OrderStatus::Ready => {}
            OrderStatus::Invalid => return Err(self.why_not_confirmed(&mut order).await),
            other => return Err(Error::Ended(other)),
        }

        let key = KeyPair::generate()?;
        let mut request = CertificateParams::new([self.host.clone()])?;
        request.distinguished_name = DistinguishedName::new();
        let request = request.serialize_request(&key)?;
        order.finalize_csr(request.der()).await?;
        self.wait_while(&mut order, OrderStatus::Processing).await?;
        // Fails unless the order is now valid.
        let chain = order.certificate().await?;
        Ok(Stored {
            chain: chain.ok_or(Error::Ended(OrderStatus::Processing))?,
            private_key: key.serialize_der(),
        })
    }

    /// When to renew `certificate`. Returns `None` if the authority never says.
    pub async fn advice(&self, certificate: &CertificateDer<'_>) -> Result<Option<Advice>, Error> {
        let account = self.account().await?;
        let (info, ask_again_in) = match account.renewal_info(&identify(certificate)?).await {
            Ok(answer) => answer,
            Err(instant_acme::Error::Unsupported(_)) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let window = info.suggested_window;
        let time = |seconds| {
            Timestamp::from_second(seconds).map_err(|_| instant_acme::Error::Str("a real time"))
        };
        // The library adds the seconds that it was told to the system's time and then takes that off again, a
        // moment later. Rounded up, they are what it was told.
        let ask_again_in = Duration::from_secs(ask_again_in.as_secs_f64().ceil() as u64);
        Ok(Some(Advice {
            start: time(window.start.unix_timestamp())?,
            end: time(window.end.unix_timestamp())?,
            ask_again_in,
        }))
    }

    /// Warder's account with the authority. It is made the first time.
    async fn account(&self) -> Result<Account, Error> {
        let http = Http::new(self.tls.trusted.clone(), self.clock.clone()).await?;
        let builder = Account::builder_with_http(Box::new(http));
        let directory = self.tls.directory.0.clone();
        let stored = self.storage.read(move |transaction| {
            let sql = "SELECT credentials FROM acme_accounts WHERE directory = ?1";
            let stored = transaction.query_row(sql, [directory], |row| row.get::<_, String>(0));
            Ok::<_, storage::Error>(stored.optional()?)
        });
        if let Some(stored) = stored.await? {
            let credentials: AccountCredentials =
                serde_json::from_str(&stored).map_err(instant_acme::Error::from)?;
            return Ok(builder.from_credentials(credentials).await?);
        }

        let new = NewAccount {
            contact: &[],
            terms_of_service_agreed: true,
            only_return_existing: false,
        };
        let directory = self.tls.directory.0.clone();
        let (account, credentials) = builder.create(&new, directory.clone(), None).await?;
        let credentials = serde_json::to_string(&credentials).map_err(instant_acme::Error::from)?;
        let now = self.clock.now().as_millisecond();
        let save = self.storage.write(move |transaction| {
            transaction.execute(
                "INSERT INTO acme_accounts (directory, credentials, created_at) VALUES (?1, ?2, ?3)",
                (directory, credentials, now),
            )?;
            Ok::<_, storage::Error>(())
        });
        save.await?;
        Ok(account)
    }

    /// Has the authority check that the host leads here, unless it still knows from an earlier order.
    async fn confirm_host(&self, order: &mut Order) -> Result<(), Error> {
        let mut authorizations = order.authorizations();
        while let Some(authorization) = authorizations.next().await {
            let mut authorization = authorization?;
            if authorization.status == AuthorizationStatus::Valid {
                continue;
            }
            let mut challenge = authorization
                .challenge(ChallengeType::Http01)
                .ok_or(Error::NoHttpChallenge)?;
            let answer = challenge.key_authorization();
            self.challenge.expect(&challenge.token, answer.as_str());
            challenge.set_ready().await?;
        }
        Ok(())
    }

    async fn wait_while(
        &self,
        order: &mut Order,
        status: OrderStatus,
    ) -> Result<OrderStatus, Error> {
        let [mut pause, longest] = PAUSES;
        while order.state().status == status {
            self.clock.sleep_until(self.clock.now() + pause).await;
            pause = longest.min(pause * 2);
            order.refresh().await?;
        }
        Ok(order.state().status)
    }

    /// The order itself does not say.
    async fn why_not_confirmed(&self, order: &mut Order) -> Error {
        let mut reason = None;
        let mut authorizations = order.authorizations();
        while let Some(Ok(mut authorization)) = authorizations.next().await {
            if let Ok(state) = authorization.refresh().await {
                let mut errors = state.challenges.iter().filter_map(|it| it.error.as_ref());
                reason = reason.or(errors.next().map(ToString::to_string));
            }
        }
        Error::NotConfirmed {
            host: self.host.clone(),
            reason: reason.unwrap_or_else(|| "it does not say why".to_owned()),
        }
    }
}

fn identify<'a>(certificate: &'a CertificateDer<'_>) -> Result<CertificateIdentifier<'a>, Error> {
    let identifier = CertificateIdentifier::try_from(certificate);
    Ok(identifier.map_err(|error| instant_acme::Error::Other(error.into()))?)
}

/// Sends each request through a connection of its own. Requests are rare, so none is kept open.
struct Http(TlsConnector);

impl Http {
    async fn new(trusted: Option<String>, clock: Clock) -> Result<Self, Error> {
        // Read again each time, as the system's may have changed since.
        let reading = spawn_blocking(move || trusted_roots(trusted.as_deref()));
        let roots = reading
            .await
            .expect("reading certificates does not panic")?;
        let provider = Arc::new(aws_lc_rs::default_provider());
        let config = ClientConfig::builder_with_details(provider, Arc::new(Time(clock)))
            .with_safe_default_protocol_versions()
            .expect("the provider has what TLS 1.2 and 1.3 need")
            .with_root_certificates(roots)
            .with_no_client_auth();
        Ok(Self(TlsConnector::from(Arc::new(config))))
    }
}

/// `trusted`, or else those that the system trusts or that are in `SSL_CERT_FILE`.
fn trusted_roots(trusted: Option<&str>) -> Result<RootCertStore, Error> {
    let (certificates, error) = match trusted {
        Some(pem) => {
            let certificates = CertificateDer::pem_slice_iter(pem.as_bytes());
            (certificates.filter_map(Result::ok).collect(), None)
        }
        None => {
            let found = rustls_native_certs::load_native_certs();
            (found.certs, found.errors.into_iter().next())
        }
    };
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(certificates);
    if roots.is_empty() {
        let reason = error.map_or_else(|| "there are none".to_owned(), |it| it.to_string());
        return Err(Error::NoTrust(reason));
    }
    Ok(roots)
}

type AnyError = Box<dyn StdError + Send + Sync>;

impl HttpClient for Http {
    fn request(
        &self,
        request: Request<BodyWrapper<Bytes>>,
    ) -> Pin<Box<dyn Future<Output = Result<BytesResponse, instant_acme::Error>> + Send>> {
        let sending = send(self.0.clone(), request);
        Box::pin(async { sending.await.map_err(instant_acme::Error::Other) })
    }
}

async fn send(
    tls: TlsConnector,
    mut request: Request<BodyWrapper<Bytes>>,
) -> Result<BytesResponse, AnyError> {
    let address = request.uri().clone();
    let server = address
        .authority()
        .filter(|_| address.scheme() == Some(&Scheme::HTTPS))
        .ok_or_else(|| format!("{address} is not an https address"))?;
    let host = server.host().trim_matches(['[', ']']);
    let failed = |error: &dyn StdError| format!("cannot connect to {server}: {error}");

    let stream = TcpStream::connect((host, server.port_u16().unwrap_or(443))).await;
    let stream = stream.map_err(|error| failed(&error))?;
    let name = ServerName::try_from(host.to_owned())?;
    let stream = tls.connect(name, stream).await;
    let stream = stream.map_err(|error| failed(&error))?;

    let path = address.path_and_query().map_or("/", |it| it.as_str());
    *request.uri_mut() = Uri::try_from(path)?;
    let headers = request.headers_mut();
    headers.insert(header::HOST, HeaderValue::try_from(server.as_str())?);
    headers.insert(header::CONNECTION, HeaderValue::from_static("close"));

    let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await?;
    let exchange = async move {
        let (parts, body) = sender.send_request(request).await?.into_parts();
        let body = Limited::new(body, LONGEST_ANSWER).collect().await?;
        let body = Box::new(body.to_bytes());
        Ok(BytesResponse { parts, body })
    };
    tokio::pin!(exchange);
    // Both here and not in a task, so that the connection ends if the caller gives up.
    tokio::select! {
        answer = &mut exchange => answer,
        ended = connection => {
            ended?;
            exchange.await
        }
    }
}
