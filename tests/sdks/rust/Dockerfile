FROM rust:1.100.1-trixie@sha256:df62ac7989cb1de3fe91497ed50fdb5148534baafcb75bdabef0a5f7b965f7a2
WORKDIR /app
COPY rust/Cargo.toml rust/Cargo.lock ./
# The packages alone, so that a change to the application does not build them again.
RUN mkdir src && echo 'fn main() {}' > src/main.rs && cargo build --locked && rm -r src
COPY rust/src src
COPY rust/run.sh ./
RUN touch src/main.rs && cargo build --locked
CMD ["sh", "run.sh"]
