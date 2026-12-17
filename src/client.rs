//! The address that a request comes from. Where Warder serves TLS itself, or where the address that connected is not
//! one of the trusted proxies, it is the address that connected. Where it takes plain HTTP from a trusted proxy, it is
//! the address that the proxy adds at the end of its `X-Forwarded-For`, and, where that is a trusted proxy too, the
//! one before it, and so on. What comes before the first address that is not a trusted proxy, anyone could have sent,
//! so it is never read. With no trusted proxies, which is the default, the header counts for nothing.

use std::{
    net::{IpAddr, SocketAddr},
    str::FromStr,
};

use axum::{
    extract::{ConnectInfo, Request, State, connect_info::Connected},
    http::{HeaderMap, header::HeaderName},
    middleware::Next,
    response::Response,
    serve::IncomingStream,
};
use tokio::net::TcpListener;

use crate::tls::TlsListener;

const FORWARDED_FOR: HeaderName = HeaderName::from_static("x-forwarded-for");

/// Where a request came from, which [`add`] puts into each one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Client(pub IpAddr);

/// The proxies whose `X-Forwarded-For` counts, by address or by network, such as `127.0.0.1 10.0.0.0/8 ::1`. None by
/// default.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrustedProxies(Vec<Network>);

/// An address, or a network of them in CIDR notation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Network {
    address: IpAddr,
    prefix: u8,
}

#[derive(Debug, thiserror::Error)]
#[error(
    "expected addresses or networks of trusted proxies with spaces in between, such as 127.0.0.1 10.0.0.0/8 ::1, \
    but found {0:?}"
)]
pub struct InvalidTrustedProxies(String);

impl FromStr for TrustedProxies {
    type Err = InvalidTrustedProxies;

    fn from_str(text: &str) -> Result<Self, InvalidTrustedProxies> {
        let entries = text.split_whitespace().map(|entry| {
            Network::read(entry).ok_or_else(|| InvalidTrustedProxies(entry.to_owned()))
        });
        entries.collect::<Result<_, _>>().map(Self)
    }
}

impl TrustedProxies {
    /// Only this computer, as for a proxy on it.
    pub fn loopback() -> Self {
        Self(vec![
            Network::read("127.0.0.0/8").expect("a network"),
            Network::read("::1").expect("an address"),
        ])
    }

    fn trust(&self, address: IpAddr) -> bool {
        self.0.iter().any(|network| network.holds(address))
    }
}

impl Network {
    fn read(entry: &str) -> Option<Self> {
        let (address, prefix) = match entry.split_once('/') {
            Some((address, prefix)) => (address, Some(prefix)),
            None => (entry, None),
        };
        let address = address.parse::<IpAddr>().ok()?.to_canonical();
        let bits = if address.is_ipv4() { 32 } else { 128 };
        let prefix = match prefix {
            Some(prefix) if prefix.starts_with(|c: char| c.is_ascii_digit()) => {
                prefix.parse().ok()?
            }
            Some(_) => return None,
            None => bits,
        };
        (prefix <= bits).then_some(Self { address, prefix })
    }

    fn holds(&self, address: IpAddr) -> bool {
        let bits = |address: IpAddr| match address {
            IpAddr::V4(address) => (u128::from(address.to_bits()) << 96, 32),
            IpAddr::V6(address) => (address.to_bits(), 128),
        };
        let ((network, size), (address, other)) =
            (bits(self.address), bits(address.to_canonical()));
        if size != other {
            return false;
        }
        let mask = u128::MAX
            .checked_shl(128 - u32::from(self.prefix))
            .unwrap_or(0);
        network & mask == address & mask
    }
}

/// The proxies to trust on one listener: none where Warder serves TLS itself.
#[derive(Clone)]
pub struct Proxies(pub TrustedProxies);

impl Proxies {
    pub fn none() -> Self {
        Self(TrustedProxies::default())
    }
}

/// The address that connected, which the server keeps with each connection.
#[derive(Clone, Copy)]
pub struct Connection(SocketAddr);

impl Connected<IncomingStream<'_, TcpListener>> for Connection {
    fn connect_info(stream: IncomingStream<'_, TcpListener>) -> Self {
        Self(*stream.remote_addr())
    }
}

impl Connected<IncomingStream<'_, TlsListener>> for Connection {
    fn connect_info(stream: IncomingStream<'_, TlsListener>) -> Self {
        Self(*stream.remote_addr())
    }
}

/// Puts the [`Client`] into each request.
pub async fn add(
    State(Proxies(trusted)): State<Proxies>,
    mut request: Request,
    next: Next,
) -> Response {
    let connected = request.extensions().get::<ConnectInfo<Connection>>();
    if let Some(ConnectInfo(Connection(connected))) = connected.copied() {
        let client = address_of(connected.ip(), request.headers(), &trusted);
        request.extensions_mut().insert(Client(client));
    }
    next.run(request).await
}

/// The address of the client that `connected` sent `headers` for.
fn address_of(connected: IpAddr, headers: &HeaderMap, trusted: &TrustedProxies) -> IpAddr {
    let mut named = Vec::new();
    for value in headers.get_all(FORWARDED_FOR) {
        match value.to_str() {
            Ok(value) => named.extend(value.split(',')),
            // Nothing in it can be read, so neither can what comes before it.
            Err(_) => named.push(""),
        }
    }
    let mut client = connected.to_canonical();
    for entry in named.into_iter().rev() {
        if !trusted.trust(client) {
            break;
        }
        match entry.trim().parse::<IpAddr>() {
            Ok(address) => client = address.to_canonical(),
            Err(_) => break,
        }
    }
    client
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    fn forwarded(values: &[&'static str]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for value in values {
            headers.append(FORWARDED_FOR, HeaderValue::from_static(value));
        }
        headers
    }

    fn ip(address: &str) -> IpAddr {
        address.parse().unwrap()
    }

    fn trusting(proxies: &str) -> TrustedProxies {
        proxies.parse().unwrap()
    }

    #[test]
    fn a_trusted_proxy_names_the_client_at_the_end() {
        let trusted = trusting("127.0.0.1 ::1 10.0.0.0/8 172.16.0.0/12");
        let headers = forwarded(&["198.51.100.1, 203.0.113.7"]);
        for proxy in [
            "127.0.0.1",
            "::1",
            "10.0.0.2",
            "172.17.0.1",
            "::ffff:127.0.0.1",
        ] {
            assert_eq!(
                address_of(ip(proxy), &headers, &trusted),
                ip("203.0.113.7"),
                "{proxy}"
            );
        }
        // A second proxy may add its own header, after the first.
        let headers = forwarded(&["198.51.100.1", "203.0.113.8"]);
        assert_eq!(
            address_of(ip("127.0.0.1"), &headers, &trusted),
            ip("203.0.113.8")
        );
        let headers = forwarded(&["::ffff:203.0.113.9"]);
        assert_eq!(
            address_of(ip("127.0.0.1"), &headers, &trusted),
            ip("203.0.113.9")
        );
    }

    #[test]
    fn behind_trusted_proxies_in_a_row_the_client_is_the_first_address_that_is_none() {
        let trusted = trusting("127.0.0.1 10.0.0.0/8");
        let headers = forwarded(&["198.51.100.1, 203.0.113.7, 10.0.0.9", "10.0.0.3"]);
        assert_eq!(
            address_of(ip("127.0.0.1"), &headers, &trusted),
            ip("203.0.113.7")
        );
        // Only proxies, all the way: the first of them.
        let headers = forwarded(&["10.0.0.4, 10.0.0.3"]);
        assert_eq!(
            address_of(ip("127.0.0.1"), &headers, &trusted),
            ip("10.0.0.4")
        );
    }

    #[test]
    fn an_address_that_is_not_a_trusted_proxy_is_the_client_whatever_it_sends() {
        let headers = forwarded(&["203.0.113.7"]);
        // No trusted proxies, which is the default.
        for peer in [
            "127.0.0.1",
            "10.0.0.2",
            "192.168.1.20",
            "100.64.0.5",
            "fd00::1",
        ] {
            assert_eq!(
                address_of(ip(peer), &headers, &TrustedProxies::default()),
                ip(peer),
                "{peer}"
            );
        }
        // Another computer on the same network as the trusted proxy.
        let trusted = trusting("10.0.0.2");
        assert_eq!(
            address_of(ip("10.0.0.3"), &headers, &trusted),
            ip("10.0.0.3")
        );
        // From the internet, straight to plain HTTP.
        assert_eq!(address_of(ip("8.8.8.8"), &headers, &trusted), ip("8.8.8.8"));
        assert_eq!(
            address_of(ip("::ffff:8.8.8.8"), &headers, &trusted),
            ip("8.8.8.8")
        );
    }

    #[test]
    fn a_proxy_that_names_nobody_is_the_client() {
        let trusted = TrustedProxies::loopback();
        for values in [
            &[][..],
            &[""],
            &["203.0.113.7, unknown"],
            &["203.0.113.7:443"],
        ] {
            let headers = forwarded(values);
            assert_eq!(
                address_of(ip("127.0.0.1"), &headers, &trusted),
                ip("127.0.0.1"),
                "{values:?}"
            );
        }
    }

    #[test]
    fn trusted_proxies_are_addresses_and_networks() {
        let trusted = trusting(" 127.0.0.1  10.0.0.0/8 fd00::/8 ::ffff:192.168.0.1 ");
        for address in ["127.0.0.1", "10.255.0.1", "fd12::1", "192.168.0.1"] {
            assert!(trusted.trust(ip(address)), "{address}");
        }
        for address in ["127.0.0.2", "11.0.0.1", "fe80::1", "192.168.0.2", "::1"] {
            assert!(!trusted.trust(ip(address)), "{address}");
        }
        assert!(trusting("0.0.0.0/0").trust(ip("::ffff:8.8.8.8")));
        assert_eq!(trusting(""), TrustedProxies::default());
        for wrong in [
            "localhost",
            "10.0.0.0/33",
            "::/129",
            "10.0.0.0/",
            "10.0.0.0/+8",
            "10.0.0.1:80",
        ] {
            assert!(wrong.parse::<TrustedProxies>().is_err(), "{wrong}");
        }
    }
}
