//! Which IP addresses are public.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Where Azure answers its virtual machines about themselves. It looks public, but leads nowhere else.
const AZURE: Ipv4Addr = Ipv4Addr::new(168, 63, 129, 16);

/// Whether `address` belongs to one host on the internet, and to nothing that is nearer to this server. Whatever IANA has
/// set apart for another use is not.
pub fn is_public(address: IpAddr) -> bool {
    match address.to_canonical() {
        IpAddr::V4(address) => is_public_v4(address),
        IpAddr::V6(address) => is_public_v6(address),
    }
}

/// See <https://www.iana.org/assignments/iana-ipv4-special-registry>.
fn is_public_v4(address: Ipv4Addr) -> bool {
    let is_set_apart = matches!(
        address.octets(),
        // This host, and private networks.
        [0 | 10 | 127, ..]
            | [172, 16..=31, ..]
            | [192, 168, ..]
            // Between a provider and its customers. Some clouds answer here about a server.
            | [100, 64..=127, ..]
            // Link-local, where most clouds do.
            | [169, 254, ..]
            // For protocols, where one more does, and for the old way from IPv6 to IPv4.
            | [192, 0, 0, _]
            | [192, 88, 99, _]
            // For tests and examples.
            | [198, 18..=19, ..]
            | [192, 0, 2, _]
            | [198, 51, 100, _]
            | [203, 0, 113, _]
            // Multicast, reserved and broadcast.
            | [224..=255, ..]
    );
    !is_set_apart && address != AZURE
}

/// See <https://www.iana.org/assignments/iana-ipv6-special-registry>.
fn is_public_v6(address: Ipv6Addr) -> bool {
    match address.segments() {
        // NAT64, through which a server without IPv4 reaches the IPv4 address at the end.
        [0x64, 0xff9b, 0, 0, 0, 0, high, low] => {
            let [[a, b], [c, d]] = [high.to_be_bytes(), low.to_be_bytes()];
            is_public_v4(Ipv4Addr::new(a, b, c, d))
        }
        // For protocols. Among them is Teredo, which has an IPv4 address inside.
        [0x2001, 0..=0x1ff, ..]
        // For examples.
        | [0x2001, 0xdb8, ..]
        | [0x3fff, 0..=0xfff, ..]
        // 6to4, which has an IPv4 address inside.
        | [0x2002, ..] => false,
        // Everything else that was given to anyone so far. Loopback, link-local, private networks, multicast and all
        // other ways to write an IPv4 address are outside.
        [0x2000..=0x3fff, ..] => true,
        _ => false,
    }
}
