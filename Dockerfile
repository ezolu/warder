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

# The binary alone in an image, which `tests/suite/budget.rs` runs with limits.
FROM scratch AS warder
COPY --from=build /usr/local/bin/warder /warder
ENTRYPOINT ["/warder"]
