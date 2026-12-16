# The client is the address that connected, unless a trusted proxy names it

An Extension may count or limit requests by whom they come from, such as sign-ups from one address. Behind a proxy that serves TLS, every request connects from the proxy, and only the proxy's `X-Forwarded-For` names the client. But anyone can send that header, so whoever can reach Warder without going through the proxy could name any client they like.

**By default, the client is the address that connected.** The header counts for nothing.

**The Operator names the proxies to trust**, with `TRUSTED_PROXIES`: addresses or networks, such as `127.0.0.1` or `10.0.0.0/8`. A request over plain HTTP from one of them is from the last address in `X-Forwarded-For` that is not one of them. Nothing before that is read, as anyone could have sent it. An entry that is not an address ends the walk, and the last trusted address is the client.

**Where Warder serves TLS itself**, no proxy stands in front, and the header counts for nothing, whatever the setting.

## Considered Options

- **Trust any address that is not public**, as a proxy on the same computer or network would have. Nothing to set, but on a LAN, in Docker, in a cloud network, behind CGNAT or on a Tailscale network, every other machine there could name any client.
- **Read the first address in the header.** That one is what the client itself sent.
- **The `Forwarded` header of RFC 7239.** Few proxies send it by default, and it would be trusted the same way.

## Consequences

- An installation behind a proxy has to set `TRUSTED_PROXIES` for an Extension to tell clients apart. Without it, every request is from the proxy, which is safe but counts everyone as one.
- Behind a CDN in front of the proxy, the client is the CDN's edge, unless the proxy puts the address that the CDN names at the end of `X-Forwarded-For` first.
- Tests run the server on this computer, trusting it, and name clients by sending the header.
