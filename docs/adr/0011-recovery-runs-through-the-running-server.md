# Recovery runs through the running server

In a binary that holds many Organisations, recovery never grants a Role (ADR 0017).

When nobody can sign in as an Owner, nobody inside Warder can help, so an operator who has lost the only Owner's password or 2FA recovers it on the server: `warder recover <email>` prints a one-time sign-in link, valid for one hour. Through it the User sets a new password and has their 2FA turned off, and is made Owner if no Owner can sign in. The same link serves an installation without SMTP, where there is no password reset by email.

The command asks the running server to do this over a local Unix socket in the data directory, readable only by the user Warder runs as, so the one writer stays the only process that writes to the database (ADR 0002). When no server is running, the command writes the change itself.

## Considered Options

- **Write to the database directly, always.** A second writer beside the running server, against ADR 0002.
- **Require the server to be stopped.** Simple and safe, but every recovery costs downtime, and ingest stops while it lasts.
- **A recovery setting in the environment, read at start.** Needs a restart, and a forgotten setting would leave a way in open.

## Consequences

- The socket is a local admin entry point; anyone who can use it can already read the data directory.
- Each recovery is logged by the server.
