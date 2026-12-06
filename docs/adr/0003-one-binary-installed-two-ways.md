# One binary, installed two ways

The same binary installs two ways:

- **Standalone.** One command, `curl -fsSL https://github.com/ezolu/warder/releases/latest/download/install.sh | sh`, installs it as a systemd service, with no Docker. The installer and the binaries come from this repo's GitHub Releases, so there is no install server to run.
- **ONCE.** A Docker image that meets ONCE's app contract: HTTP on port 80, an `/up` health check, data in `/storage`, and the `/hooks/pre-backup` and `/hooks/post-restore` hooks. `once deploy` installs it beside other apps.

The standalone path is the lightest, as it needs no Docker daemon. The ONCE path gets TLS, zero-downtime updates, backups and hosting of several apps from ONCE.

## Considered Options

- **The Docker image only.** Every install would need Docker.
- **Standalone only.** It would give up ONCE's users and its hosting of several apps on one server.
- **Caddy in front for TLS.** A second process to install and update, where the binary can do TLS itself.
- **An install script served from a domain of our own.** One more server to keep up, for nothing GitHub Releases does not already give.

## Consequences

- **Two TLS modes.** The binary serves its own TLS on ports 80 and 443, with an ACME client that uses ACME Renewal Information (ARI), or plain HTTP behind a proxy, set by `BASE_URL`.
- **The standalone path provides what ONCE gives the image:** a daily self-update with rollback to the previous version, daily SQLite online backups kept 30 days, and a restore that starts with Notifications muted.
- **One data directory holds all state:** `/storage` in the image, `StateDirectory=` under systemd.
- Certificate lifetimes shrink (64 days from 2027-02-10, 45 days from 2028-02-16), so renewal follows ARI, or two-thirds of the lifetime without it.
