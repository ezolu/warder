//! The HTTP client. Each request has a connection of its own, because they are rare.

use std::{error::Error, sync::Arc};

use axum::http::{HeaderValue, Request, Response, Uri, header};
use hyper::{
    body::{Body, Incoming},
    client::conn::http1,
};
use hyper_util::rt::TokioIo;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    task::spawn_blocking,
};
use tokio_rustls::{
    TlsConnector,
    rustls::{
        ClientConfig, RootCertStore,
        crypto::aws_lc_rs,
        pki_types::{CertificateDer, pem::PemObject},
    },
};

use crate::{Clock, tls::Time};

/// The most that is read of an answer before its body starts, in bytes.
const LONGEST_HEAD: usize = 16 * 1024;

pub type AnyError = Box<dyn Error + Send + Sync>;

#[derive(Debug, thiserror::Error)]
#[error("cannot tell which certificate authorities to trust: {0}")]
pub struct NoTrust(String);

/// Encrypts connections to servers whose certificates lead to `trusted`, in PEM. Without it, they have to lead to those
/// that the system trusts.
pub async fn tls(trusted: Option<String>, clock: Clock) -> Result<TlsConnector, NoTrust> {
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
    Ok(TlsConnector::from(Arc::new(config)))
}

/// `trusted`, or else those that the system trusts or that are in `SSL_CERT_FILE`.
fn trusted_roots(trusted: Option<&str>) -> Result<RootCertStore, NoTrust> {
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
        return Err(NoTrust(reason));
    }
    Ok(roots)
}

/// Sends `request`, whose address has a host, through `stream`, and returns what `read` makes of the answer. A redirect is
/// an answer like any other.
///
/// This has no time limit, and `read` must limit how much it reads. Dropping it ends the connection.
pub async fn exchange<S, B, F, T>(
    stream: S,
    mut request: Request<B>,
    read: impl FnOnce(Response<Incoming>) -> F,
) -> Result<T, AnyError>
where
    S: AsyncRead + AsyncWrite + Unpin,
    B: Body + 'static,
    B::Data: Send,
    B::Error: Into<AnyError>,
    F: Future<Output = Result<T, AnyError>>,
{
    let address = request.uri();
    let host = address.authority().ok_or("the address has no host")?;
    let host = HeaderValue::try_from(host.as_str())?;
    let path = address.path_and_query().map_or("/", |it| it.as_str());
    *request.uri_mut() = Uri::try_from(path)?;
    let headers = request.headers_mut();
    headers.insert(header::HOST, host);
    headers.insert(header::CONNECTION, HeaderValue::from_static("close"));

    let mut client = http1::Builder::new();
    client.max_buf_size(LONGEST_HEAD);
    let (mut sender, connection) = client.handshake(TokioIo::new(stream)).await?;
    let exchange = async move { read(sender.send_request(request).await?).await };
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
