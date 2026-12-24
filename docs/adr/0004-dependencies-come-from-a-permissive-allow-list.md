# Dependencies come from a permissive allow-list

Warder's own code is under FSL-1.1-MIT. That licence covers Warder's code, not the crates it depends on: each keeps its own. A dependency is taken only if its licence lets anyone ship it inside Warder's binary, link it into other works under their own terms without publishing their source, and use it for any purpose, including a product that competes with its author.

**Allowed**, as SPDX ids, for direct and transitive dependencies: `MIT`, `Apache-2.0`, `Apache-2.0 WITH LLVM-exception`, `ISC`, `BSD-2-Clause`, `BSD-3-Clause`, `Zlib`, `Unicode-3.0`, `0BSD`, `CDLA-Permissive-2.0`, and SQLite's public-domain dedication. Where a crate offers a choice, we pick `MIT`.

**Allowed per crate, never globally:**

- `FSL-1.1-MIT` for Warder's own crates only. The same id covers other vendors' code, which this list must keep out.
- `MPL-2.0` for unmodified crates named one by one, and only when native symbolication or source maps are built. Before the first release that ships one, someone confirms that pointing at the crate's published source meets MPL-2.0 §3.2.

**Refused:** the GPL family and `AGPL-3.0`; `LGPL` unless an `OR` offers an allowed licence (Rust links statically, so its relink duty is impractical); every non-compete or source-available licence (any `FSL-*` other than the exception above, `BUSL-1.1`, `Elastic-2.0`, `SSPL-1.0`, the PolyForm licences, Commons Clause); and anything unknown.

## Consequences

- **Read for behaviour, never copied:** Sentry's server, Relay, sentry-cli and its developer docs, which are under FSL licences whatever an older version's licence became. Sentry's FSL crates (`sentry_protos`, `sentry-kafka-schemas`) are never taken. Warder implements the Sentry wire protocol itself.
- **Usable directly:** the MIT Sentry SDK crates, `sentry-types`, `symbolic` and `sentry-conventions`, each checked with its whole tree.
- CI runs, each night and for a release, a pinned, checksummed cargo-deny with a `deny.toml` that fails closed, and a test that checks the policy against fixture licences.
- Release artefacts carry a third-party notices file.
- SPDX ids only: `BSL-1.0` is the Boost licence, which is permissive; the Business Source License is `BUSL-1.1`.

## Considered Options

- **MIT all the way down.** Not possible: rustls's crypto providers are ISC and Apache-2.0, and every derive macro pulls in `unicode-ident` under Unicode-3.0.
- **Allow MPL-2.0 globally.** Simpler, but it would let file-level copyleft into any part of the tree unnoticed.
