# Watches Warder from a container of its own, so that watching costs Warder nothing, and stands in for the receiver of
# its Channels (`receive`). `tests/suite/budget.rs` runs Warder as releases are built, by the Dockerfile at the root of
# the repository.
FROM alpine:3.22 AS observer
RUN apk add --no-cache coreutils sqlite
COPY tests/budget/observe tests/budget/receive /usr/local/bin/
ENTRYPOINT ["observe"]
