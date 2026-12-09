//! What the Operator lists for Channels.

use std::{net::IpAddr, str::FromStr};

use url::Host;

/// The word that allows connections without encryption.
const UNENCRYPTED: &str = "unencrypted";

/// Hosts that Channels may reach although they would be blocked, each with its port.
///
/// They are written with a space between them, such as `chat.internal:443=10.0.0.5,10.0.0.6`. After the `=` are the
/// addresses that need not be public, and `unencrypted` if connections need no TLS.
#[derive(Clone, Debug, Default)]
pub struct ChannelHosts(Vec<Listed>);

#[derive(Clone, Debug)]
pub(super) struct Listed {
    host: Host,
    port: u16,
    /// Those that are allowed even if they are not public.
    pub addresses: Vec<IpAddr>,
    pub allows_unencrypted: bool,
}

#[derive(Debug, thiserror::Error)]
#[error(
    "expected a host with its port, and what is allowed there, such as chat.internal:443=10.0.0.5 or \
    chat.internal:80=10.0.0.5,unencrypted, but found {0:?}"
)]
pub struct InvalidChannelHosts(String);

impl FromStr for ChannelHosts {
    type Err = InvalidChannelHosts;

    fn from_str(text: &str) -> Result<Self, InvalidChannelHosts> {
        let entries = text.split_whitespace().map(|entry| {
            let listed = Listed::read(entry);
            listed.ok_or_else(|| InvalidChannelHosts(entry.to_owned()))
        });
        entries.collect::<Result<_, _>>().map(Self)
    }
}

impl ChannelHosts {
    pub(super) fn find(&self, host: &Host, port: u16) -> Option<&Listed> {
        let host = without_dot(host.clone());
        let mut all = self.0.iter();
        all.find(|listed| listed.host == host && listed.port == port)
    }
}

impl Listed {
    fn read(entry: &str) -> Option<Self> {
        let (place, allowed) = match entry.split_once('=') {
            Some((place, allowed)) => (place, Some(allowed)),
            None => (entry, None),
        };
        let (host, port) = place.rsplit_once(':')?;
        let mut listed = Self {
            host: without_dot(Host::parse(host).ok()?),
            port: port.parse().ok().filter(|port| *port > 0)?,
            addresses: Vec::new(),
            allows_unencrypted: false,
        };
        match &listed.host {
            // Nothing stands for several hosts.
            Host::Domain(name) if name.contains('*') => return None,
            Host::Domain(_) => {}
            // Whoever lists an address as the host means that one.
            Host::Ipv4(address) => listed.addresses.push((*address).into()),
            Host::Ipv6(address) => listed.addresses.push(IpAddr::from(*address).to_canonical()),
        }
        for allowed in allowed.into_iter().flat_map(|it| it.split(',')) {
            match allowed {
                UNENCRYPTED => listed.allows_unencrypted = true,
                address => {
                    let address: IpAddr = address.parse().ok()?;
                    listed.addresses.push(address.to_canonical());
                }
            }
        }
        Some(listed)
    }
}

/// `example.com.` is the same host as `example.com`.
fn without_dot(host: Host) -> Host {
    match host {
        Host::Domain(name) => Host::Domain(name.trim_end_matches('.').to_owned()),
        address => address,
    }
}
