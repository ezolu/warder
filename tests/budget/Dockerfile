# What `tests/suite/budget.rs` runs. `warder` is built as releases are to be: one static binary, with musl.
ARG RUST
FROM rust:${RUST}-alpine AS build
WORKDIR /warder
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/warder/target \
    cargo build --release --locked && cp target/release/warder /usr/local/bin/warder
# The program may need no library of the system.
RUN ! readelf --dynamic /usr/local/bin/warder | grep NEEDED

FROM scratch AS warder
COPY --from=build /usr/local/bin/warder /warder
ENTRYPOINT ["/warder"]

# Watches that from a container of its own, so that watching costs Warder nothing.
FROM alpine:3.22 AS observer
RUN apk add --no-cache coreutils sqlite
COPY tests/budget/observe /usr/local/bin/observe
ENTRYPOINT ["observe"]
