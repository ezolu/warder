# Warder

Warder is source-available under the Functional Source License (`LICENSE.md`, FSL-1.1-MIT) and made to be self-hosted by one organisation. This file is for anyone, person or agent, who changes this repo.

## Build and test

Warder needs the Rust version in `rust-toolchain.toml` (rustup installs it by itself), a C compiler for SQLite, and Linux or macOS. Releases are for Linux, and CI runs there.

```sh
cargo run -- --data-dir data      # run it: http://127.0.0.1:3000/up answers 200; Ctrl-C stops it
cargo build --release             # build target/release/warder
```

`cargo run -- --help` lists the settings. Each is a flag or an environment variable.

CI runs these on every pull request. Run them before you commit:

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
scripts/check-licences            # needs Python 3; downloads a pinned cargo-deny the first time
```

`cargo test server::` runs only the tests over HTTP, and `cargo test process::` only those that start the binary. One of the latter watches an idle server for 17 seconds, and only on Linux can it see whether the process wakes.

## How the code is laid out

- `src/lib.rs` is the core, a library. `src/main.rs` only calls it, so that another binary can be built on it (ADR 0002).
- `src/server.rs` starts and stops the whole server. The binary and the tests start it the same way.
- `src/storage/` holds the databases. `Storage::write` runs on the one writer, in one transaction; `Storage::read` uses a read-only connection. Nothing else opens a database.
- `src/storage/migrations/` holds the schema. To change it, add a file and name it in `migrations.rs`. Never change one that was released. Every table with an Organisation's data has `organisation_id INTEGER NOT NULL`, and a test checks it.
- `src/clock.rs` is the only place that reads the time or sleeps. Pass the `Clock` in, and wait with `Clock::sleep_until`. Clippy refuses the usual ways around it; in SQL, never use `CURRENT_TIMESTAMP` or `'now'`.
- Nothing polls (ADR 0016). Work waits for a message or for a time when something is due.

## Tests

Test what an SDK, a browser or a person would see, not tables or private functions.

- `tests/suite/server.rs`: nearly every test. `TestServer::start()` runs the real server in the test's process, over real HTTP, on a temporary data directory. Time stands still until the test calls `server.clock.advance(...)`. Work that this wakes has not finished when `advance` returns, so wait for what it changes. `server.clock.next_deadline()` waits until the server sleeps, and says until when.
- `tests/suite/process.rs`: only what cannot be seen from inside one process. `WarderProcess::start(...)` runs the built binary, `stop()` ends it with SIGTERM and `kill()` with SIGKILL.
- Wrap a wait that could last forever in `soon(...)`, so that the test fails and does not hang.

## Rules for every change

- Never commit secrets or the files that usually hold them: `.env` (except `.env.example`), `*.pem`, `*.key`, `master.key`. CI scans every push with gitleaks.
- Never commit customer data or screenshots of real accounts.
- Sign off every commit (`git commit -s`) and keep the contributor grant in each pull request (`CONTRIBUTING.md`).
- A security issue is reported privately (`SECURITY.md`), never in an issue or pull request.
- Use the terms of `GLOSSARY.md`. A decision that is hard to reverse is written as an ADR in `docs/adr/`.
- No `CLAUDE.local.md`, and no `.claude/settings.json` that enables plugins: each contributor chooses their own agent's skills.

## Agent skills

### Issue tracker

Issues live in the GitHub issues of `ezolu/warder`. See `docs/agents/issue-tracker.md`.

### Triage labels

The five default triage roles, each label string the same as its name. See `docs/agents/triage-labels.md`.

### Domain docs

Single-context: one `GLOSSARY.md` and `docs/adr/` at the root. See `docs/agents/domain.md`.
