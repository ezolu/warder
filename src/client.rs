//! The address that a request comes from. Where Warder serves TLS itself, it is the address that connected. Where it
//! takes plain HTTP, a proxy in front may serve TLS: a request that comes from an address that is not public, as one
//! from a proxy on the same computer or network does, is from the address that the proxy adds at the end of its
//! `X-Forwarded-For`. What comes before that, anyone could have sent, so it is never read.

use std::net::{IpAddr, SocketAddr};

use axum::{
    extract::{ConnectInfo, Request, State, connect_info::Connected},
    http::{HeaderMap, header::HeaderName},
    middleware::Next,
    response::Response,
    serve::IncomingStream,
};
use tokio::net::TcpListener;

use crate::{outbound::is_public, tls::TlsListener};

const FORWARDED_FOR: HeaderName = HeaderName::from_static("x-forwarded-for");

/// Where a request came from, which [`add`] puts into each one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Client(pub IpAddr);

/// Whether a proxy may stand in front: true where Warder takes plain HTTP.
#[derive(Clone, Copy)]
pub struct MayBeProxied(pub bool);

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
    State(MayBeProxied(proxied)): State<MayBeProxied>,
    mut request: Request,
    next: Next,
) -> Response {
    let connected = request.extensions().get::<ConnectInfo<Connection>>();
    if let Some(ConnectInfo(Connection(connected))) = connected.copied() {
        let client = address_of(connected.ip(), request.headers(), proxied);
        request.extensions_mut().insert(Client(client));
    }
    next.run(request).await
}

/// The address of the client that `connected` sent `headers` for.
fn address_of(connected: IpAddr, headers: &HeaderMap, proxied: bool) -> IpAddr {
    let connected = connected.to_canonical();
    if !proxied || is_public(connected) {
        return connected;
    }
    let forwarded = headers.get_all(FORWARDED_FOR).iter().next_back();
    let named = forwarded.and_then(|value| value.to_str().ok()?.rsplit(',').next());
    let named = named.and_then(|address| address.trim().parse::<IpAddr>().ok());
    named.map_or(connected, |address| address.to_canonical())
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

    #[test]
    fn a_proxy_on_this_computer_or_network_names_the_client_at_the_end() {
        let headers = forwarded(&["198.51.100.1, 203.0.113.7"]);
        for proxy in [
            "127.0.0.1",
            "::1",
            "10.0.0.2",
            "172.17.0.1",
            "::ffff:127.0.0.1",
        ] {
            assert_eq!(
                address_of(ip(proxy), &headers, true),
                ip("203.0.113.7"),
                "{proxy}"
            );
        }
        // A second proxy may add its own header, after the first.
        let headers = forwarded(&["198.51.100.1", "203.0.113.8"]);
        assert_eq!(
            address_of(ip("127.0.0.1"), &headers, true),
            ip("203.0.113.8")
        );
        let headers = forwarded(&["::ffff:203.0.113.9"]);
        assert_eq!(
            address_of(ip("127.0.0.1"), &headers, true),
            ip("203.0.113.9")
        );
    }

    #[test]
    fn without_a_proxy_in_front_the_header_counts_for_nothing() {
        let headers = forwarded(&["203.0.113.7"]);
        // Warder serves TLS itself.
        assert_eq!(address_of(ip("10.0.0.2"), &headers, false), ip("10.0.0.2"));
        // From the internet, straight to plain HTTP.
        assert_eq!(address_of(ip("8.8.8.8"), &headers, true), ip("8.8.8.8"));
        assert_eq!(
            address_of(ip("::ffff:8.8.8.8"), &headers, false),
            ip("8.8.8.8")
        );
    }

    #[test]
    fn a_proxy_that_names_nobody_is_the_client() {
        for values in [
            &[][..],
            &[""],
            &["203.0.113.7, unknown"],
            &["203.0.113.7:443"],
        ] {
            let headers = forwarded(values);
            assert_eq!(
                address_of(ip("127.0.0.1"), &headers, true),
                ip("127.0.0.1"),
                "{values:?}"
            );
        }
    }
}
