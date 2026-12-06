# One Rust binary on SQLite, with pages rendered on the server

Warder is one Rust binary: an axum web server on tokio, one SQLite database through rusqlite with SQLite compiled in, and every page rendered on the server from askama templates. There is no separate front-end build and no JavaScript application; the little script a page needs ships inside the binary. All state lives in one data directory.

The binary is built from a library crate. The same crate can be built into other binaries that add to it through its extension traits, without forking it.

The aim is an error tracker that one organisation installs with one command and runs on a small server. Self-hosted error trackers that grow their own database servers, queues and front-end builds need many services and gigabytes of memory before the first Event arrives; Warder needs a process and a disk.

## Considered Options

- **A single-page app in React or similar, talking to a JSON API.** A second build, a second toolchain for contributors, and a heavier first page, for screens that are mostly lists and forms.
- **Postgres instead of SQLite.** Many writers and a richer query planner, but a second service to install, back up and upgrade. Warder's writes go through one writer anyway.

## Consequences

- One writer task owns the only writable connection. How ingest shares it fairly is a decision of its own.
- Backups are SQLite online backups of the data directory; there is no database server to dump.
- Growing past one process is a later decision, not something the MVP is built for.
