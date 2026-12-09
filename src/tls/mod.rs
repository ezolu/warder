//! TLS that Warder serves by itself, for an Operator without a proxy (ADR 0003).
//!
//! [`listener`] takes the connections. [`renewal`] gets the certificate from an authority through
//! [`acme`], keeps it in the database and renews it. The authority checks that the host is Warder's with a
//! plain HTTP request, which [`redirect`] answers; it sends all others to `https`.

mod acme;
mod certificate;
mod listener;
mod redirect;
mod renewal;

use std::{fmt, net::SocketAddr, str::FromStr};

use url::{Host, Url};

pub(crate) use self::{
    certificate::Serving,
    listener::{Time, TlsListener},
    redirect::Challenge,
    renewal::Renewal,
};
use crate::BaseUrl;

/// How Warder serves TLS by itself.
#[derive(Clone)]
pub struct Tls {
    /// The address to take plain HTTP requests on, which are sent to `https`. The authority asks at port
    /// 80 of the host, so that must lead here.
    pub redirect_from: SocketAddr,
    /// The authority that the certificate comes from.
    pub directory: AcmeDirectory,
    /// The certificates, in PEM, that are trusted when Warder connects to the authority. If there are
    /// none, they are those that the system trusts.
    pub trusted: Option<String>,
}

/// The address at which a certificate authority says how to ask it for certificates (RFC 8555).
#[derive(Clone, Debug)]
pub struct AcmeDirectory(String);

impl AcmeDirectory {
    pub const LETS_ENCRYPT: &str = "https://acme-v02.api.letsencrypt.org/directory";
}

#[derive(Debug, thiserror::Error)]
#[error("expected an address such as {}", AcmeDirectory::LETS_ENCRYPT)]
pub struct InvalidDirectory;

impl FromStr for AcmeDirectory {
    type Err = InvalidDirectory;

    fn from_str(text: &str) -> Result<Self, InvalidDirectory> {
        match Url::parse(text) {
            Ok(url) if url.scheme() == "https" => Ok(Self(url.into())),
            _ => Err(InvalidDirectory),
        }
    }
}

impl fmt::Display for AcmeDirectory {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// The host of `base_url`, if it is one that an authority gives certificates for.
pub(crate) fn host(base_url: &BaseUrl) -> Option<String> {
    match base_url.host() {
        Host::Domain(name) if base_url.is_https() && name.contains('.') => Some(name),
        _ => None,
    }
}
