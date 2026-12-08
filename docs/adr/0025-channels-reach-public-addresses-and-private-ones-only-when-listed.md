# Channels reach public addresses, and private ones only when listed

A Channel makes the server connect to an address that an Owner or Admin typed. That must not become a way into the network the server stands in. But Slack or email should also work straight after a one-command install (ADR 0003).

**By default**, Notifications may go to any public address, over TLS, with nothing to set up first.

**Private addresses are blocked**: private, loopback, link-local, multicast and reserved ones, in IPv4 and IPv6. The Operator can allow one by listing its host, its port and its exact IP addresses.

**Unencrypted connections are blocked**, unless the Operator allows them for a listed host and port.

**Only what is listed.** An Operator who wants tighter control can turn on a mode in which Notifications go only to listed hosts and ports.

The list and the mode are the Operator's settings on the server. No page changes them, so someone who takes over an Owner's sign-in cannot open the network.

**At each attempt** the name is looked up once, and every address in the answer is checked. One blocked address refuses the attempt. Warder then connects to an address it checked, without a second lookup, and TLS verifies the original name. Redirects are not followed.

## Considered Options

- **Block everything until it is listed**, as Warder's predecessor did. The safest, but no Channel works after installing until someone edits a file on the server.
- **Allow private addresses as well.** Simpler for a chat server on the same network, but anyone who can add a Channel could then reach internal services.
- **Check the address only when a Channel is saved.** The name can point somewhere else by the time a Notification is sent.

## Consequences

- A chat or mail server on a private network needs an entry in the list. The Channel's error says that the address is blocked and that the Operator can allow it.
- An Owner or Admin can make the server send a request to any public host. The limits in ADR 0024 keep the number small.
