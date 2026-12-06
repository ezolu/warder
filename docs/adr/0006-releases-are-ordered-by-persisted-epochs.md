# Releases are ordered by persisted epochs

Releases use the exact names SDKs send, scoped to a Project. Warder persists an epoch each time newly seen names switch between valid SemVer and opaque names. Releases are ordered by epoch, then by SemVer precedence within a SemVer epoch, or by first-seen order within an opaque epoch. Equal SemVer precedence, including build-only differences, falls back to first-seen order. A name keeps the epoch it was first seen in. Event timestamps never reorder Releases. SemVer is parsed strictly: `v1.2.3` and package-prefixed names are opaque.

"Resolve in next Release" and Regressions both depend on this order, so it must be total, transitive and never change after the fact.

## Considered Options

- **Compare pairwise: SemVer if both parse, otherwise time.** It can form cycles (2.0.0, then an opaque name, then 1.0.0).
- **Switch a whole Project to time order once a non-SemVer name appears.** It would move the fix boundary of Issues already resolved.

## Consequences

- A SemVer name that arrives after an opaque one belongs to the newer epoch, however small its number. Lists and Regression checks apply this the same way.

References: [SemVer precedence](https://semver.org/#spec-item-11).
