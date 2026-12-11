# Warder as releases are built: one static binary, with musl and its allocator. Build it for the platform of the
# release, which runs the compilers there:
#   docker build --platform linux/arm64 --target release --output dist .
# `scripts/build-release` does that, with the Rust version of rust-toolchain.toml.
ARG RUST
FROM rust:${RUST}-alpine AS build
WORKDIR /warder
COPY . .
ARG TARGETARCH
# The target directory is one for each platform, as both may be built on one computer.
RUN --mount=type=cache,id=warder-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=warder-target-${TARGETARCH},target=/warder/target \
    cargo build --release --locked && cp target/release/warder /usr/local/bin/warder
# The program may need no library of the system.
RUN ! readelf --dynamic /usr/local/bin/warder | grep NEEDED

# The binary, as a release names it.
FROM scratch AS release
ARG TARGETARCH
COPY --from=build /usr/local/bin/warder /warder-linux-${TARGETARCH}

# Warder for ONCE (ADR 0003): the binary of the release, which serves plain HTTP on port 80 behind ONCE's proxy, keeps
# all it stores in /storage, and runs as a user of its own. ONCE provides TLS, updates and backups, so Warder's daily
# backups are off, and the update is the installer's, which is not here. ONCE starts a new version beside the old one,
# which therefore hands the data directory over (TAKE_OVER). The release workflow builds it from the binary that it
# releases, which takes the place of the stage `release`:
#   docker build --platform linux/arm64 --build-context release=dist --target once .
# BusyBox runs ONCE's hook, and `sleep`, which ONCE runs in the container where the hook restores a backup. Alpine also
# has the certificate authorities that the system trusts, for mail servers and Channels.
FROM alpine:3.23.8@sha256:469c9ea410b9215eaee7976ba6c0639039b444be8e5d638f7abbada189971eb2 AS once
ARG TARGETARCH
LABEL org.opencontainers.image.title="Warder" \
      org.opencontainers.image.description="Error tracking for applications that use Sentry's SDKs" \
      org.opencontainers.image.source="https://github.com/ezolu/warder" \
      org.opencontainers.image.licenses="FSL-1.1-MIT"
# A new volume takes the owner of the directory that it is mounted on.
RUN addgroup -S -g 10001 warder \
    && adduser -S -D -H -h /storage -u 10001 -G warder warder \
    && mkdir /storage \
    && chown warder:warder /storage \
    && chmod 700 /storage
COPY --from=release --chmod=755 /warder-linux-${TARGETARCH} /usr/local/bin/warder
COPY --chmod=755 once/ /hooks/
ENV DATA_DIR=/storage \
    LISTEN_ADDR=0.0.0.0:80 \
    DAILY_BACKUPS=false \
    TAKE_OVER=true
USER 10001:10001
EXPOSE 80
ENTRYPOINT ["/usr/local/bin/warder"]

# The binary alone in an image, which `tests/suite/budget.rs` runs with limits.
FROM scratch AS warder
COPY --from=build /usr/local/bin/warder /warder
ENTRYPOINT ["/warder"]

# The same with a binary that a release already built, which takes the place of the stage `release`, so that the budget
# is measured on what is published:
#   docker build --build-context release=dist --target released .
FROM scratch AS released
ARG TARGETARCH
COPY --from=release --chmod=755 /warder-linux-${TARGETARCH} /warder
ENTRYPOINT ["/warder"]

# Warder built on the core with the Extension of the tests (`examples/test_extension.rs`), as releases are built, which
# `tests/suite/budget.rs` runs with the same limits.
FROM build AS build-extension
ARG TARGETARCH
RUN --mount=type=cache,id=warder-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=warder-target-${TARGETARCH},target=/warder/target \
    cargo build --release --locked --example test_extension \
    && cp target/release/examples/test_extension /usr/local/bin/warder
RUN ! readelf --dynamic /usr/local/bin/warder | grep NEEDED

FROM scratch AS extension
COPY --from=build-extension /usr/local/bin/warder /warder
ENTRYPOINT ["/warder"]
