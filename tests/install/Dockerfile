# A clean Debian with systemd, on which `tests/suite/installing.rs` runs the installer. It has what the installer asks
# for, as most servers do: curl, the certificate authorities, and sudo for an Operator who is not root. openssl is
# only for the tests, to see which certificate Warder serves, and sqlite3 for a release made up by a test, whose
# migration fails.
FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0
RUN apt-get update \
    && apt-get install --yes --no-install-recommends ca-certificates curl openssl sqlite3 sudo systemd systemd-sysv \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --create-home ops \
    && echo 'ops ALL=(ALL) NOPASSWD: ALL' > /etc/sudoers.d/ops
STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]
