//! Where Warder is, and every address in it.

use std::{fmt, net::SocketAddr, str::FromStr, sync::Arc};

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use url::{Host, Url};

use crate::people::{Organisation, Token};

/// What a part of a path cannot have as it is, or what means something to a shell.
const ENCODED: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// The address people open Warder at: a scheme, a host and perhaps a path.
#[derive(Clone, Debug)]
pub struct BaseUrl {
    /// As a browser's `Origin` header says it.
    origin: String,
    /// Empty, or with a slash at its start and none at its end.
    path: String,
}

#[derive(Debug, thiserror::Error)]
#[error("expected an address such as https://example.com or https://example.com/warder")]
pub struct InvalidBaseUrl;

impl FromStr for BaseUrl {
    type Err = InvalidBaseUrl;

    fn from_str(text: &str) -> Result<Self, InvalidBaseUrl> {
        let url = Url::parse(text).map_err(|_| InvalidBaseUrl)?;
        let path = url.path().trim_end_matches('/');
        let plain = matches!(url.scheme(), "http" | "https")
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            // It goes into cookies, and `//` at the start of a link would lead to another site.
            && !path.contains([';', ','])
            && !path.contains("//");
        if !plain {
            return Err(InvalidBaseUrl);
        }
        Ok(Self {
            origin: url.origin().ascii_serialization(),
            path: path.to_owned(),
        })
    }
}

impl BaseUrl {
    /// For a server that nobody gave a base URL: the address it listens on.
    pub(crate) fn of_listener(address: SocketAddr) -> Self {
        let origin = if address.ip().is_unspecified() {
            format!("http://localhost:{}", address.port())
        } else {
            format!("http://{address}")
        };
        let path = String::new();
        Self { origin, path }
    }

    pub(crate) fn origin(&self) -> &str {
        &self.origin
    }

    pub(crate) fn path(&self) -> &str {
        &self.path
    }

    pub(crate) fn host(&self) -> Host {
        let url = Url::parse(&self.origin).expect("an origin is an address");
        url.host().expect("it has a host").to_owned()
    }

    pub(crate) fn is_https(&self) -> bool {
        self.origin.starts_with("https:")
    }
}

/// Builds every link and redirect. Cloning it is cheap.
///
/// An address is written without the base URL's path, as the routes are: `/projects/3?page=2`.
/// Which of the two functions to use depends on whose address it is, and it matters even though
/// both now give the same: an Organisation's addresses get a prefix where there are many (ADR 0019).
#[derive(Clone, Debug)]
pub(crate) struct Links(Arc<BaseUrl>);

/// An address to put in a page or a redirect. Only the two functions of [`Links`] make one.
#[derive(Clone, Debug)]
pub(crate) struct Link(String);

impl Links {
    pub fn new(base: BaseUrl) -> Self {
        Self(Arc::new(base))
    }

    pub fn base(&self) -> &BaseUrl {
        &self.0
    }

    /// An address that shows or changes the data of `organisation`.
    pub fn in_organisation(&self, _organisation: &Organisation, address: &str) -> Link {
        self.link(address)
    }

    /// An address outside any Organisation, such as the page to sign in, or one that a browser
    /// asked for and that is complete as it is.
    pub fn of_installation(&self, address: &str) -> Link {
        self.link(address)
    }

    fn link(&self, address: &str) -> Link {
        debug_assert!(address.starts_with('/'), "{address}");
        Link(format!("{}{address}", self.0.path))
    }

    /// The page where a User sets a new password with the token of a link that was made for them.
    pub fn set_password(&self, token: &Token) -> Link {
        self.of_installation(&format!("/password/{}", token.secret()))
    }

    /// The page to ask for such a link by email.
    pub fn forgot_password(&self) -> Link {
        self.of_installation("/password")
    }

    /// The page where someone joins with the token of an Invitation. They belong to no Organisation yet.
    pub fn join(&self, token: &Token) -> Link {
        self.of_installation(&format!("/invitations/{}", token.secret()))
    }

    /// The page where a User confirms their new email address with the token of the link that was sent there.
    pub fn change_address(&self, token: &Token) -> Link {
        self.of_installation(&format!("/account/email/{}", token.secret()))
    }

    /// `link` with the scheme and host in front, for where no browser adds them.
    pub fn with_origin(&self, link: &Link) -> String {
        format!("{}{link}", self.0.origin)
    }

    /// The DSN that sends to the Project with the id `project`. An SDK puts `/api/` in front of the
    /// id to find where to send, and keeps the path before it.
    pub fn dsn(&self, project: i64, public_key: &str) -> String {
        let BaseUrl { origin, path } = &*self.0;
        let (scheme, host) = origin.split_once("://").expect("an origin has a scheme");
        format!("{scheme}://{public_key}@{host}{path}/{project}")
    }

    /// Where a job without an SDK checks in, with the status in a query that has to follow.
    pub fn check_in(&self, project: i64, slug: &str, public_key: &str) -> String {
        let BaseUrl { origin, path } = &*self.0;
        let slug = utf8_percent_encode(slug, ENCODED);
        format!("{origin}{path}/api/{project}/cron/{slug}/{public_key}/")
    }

    /// Whether `address`, which came from outside, stays within Warder when a link is made of it.
    pub fn stays_here(&self, address: &str) -> bool {
        let written_plainly = address.starts_with('/')
            && !address.starts_with("//")
            && !address.contains('\\')
            && address.bytes().all(|byte| byte.is_ascii_graphic());
        // Resolves `..`, which could lead out of the base URL's path.
        let resolved = Url::parse(&format!("{}{}{address}", self.0.origin, self.0.path));
        written_plainly
            && resolved.is_ok_and(|url| url.path().starts_with(&format!("{}/", self.0.path)))
    }
}

impl Link {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Link {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}
