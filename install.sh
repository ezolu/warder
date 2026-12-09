#!/bin/sh
# Installs Warder on Linux with systemd, as a service, from this repository's GitHub Releases. Run it again to update
# it or to mend an installation: what is the same stays as it is, and the data and the settings are always kept.
#
#   curl -fsSL https://github.com/ezolu/warder/releases/latest/download/install.sh | BASE_URL=https://errors.example.com sh
#
# The first time, it takes Warder's settings from the environment, such as BASE_URL above, and writes them to
# /etc/warder/warder.env, where they stay. It also takes these:
#   WARDER_VERSION   The release to install, such as v1.2.0 [default: latest]
#   WARDER_RELEASES  Where the releases are, in GitHub's layout: an https or a file address
#                    [default: https://github.com/ezolu/warder/releases]
#
# To uninstall it, keeping the data in /var/lib/warder and the settings:
#   sudo sh /usr/local/lib/warder/install.sh --uninstall
# Add --remove-data to remove those too.
set -eu

releases=${WARDER_RELEASES:-https://github.com/ezolu/warder/releases}
version=${WARDER_VERSION:-latest}

# Every setting that `warder --help` lists, but the data directory, which is the service's.
SETTINGS="LISTEN_ADDR BASE_URL TLS_LISTEN_ADDR REDIRECT_LISTEN_ADDR ACME_DIRECTORY CHANNEL_HOSTS ONLY_CHANNEL_HOSTS
DAILY_BACKUPS BACKUP_SPEED SMTP_ADDRESS SMTP_PORT SMTP_SECURITY SMTP_USERNAME SMTP_PASSWORD MAILER_FROM_ADDRESS"

LIB=/usr/local/lib/warder
COMMAND=/usr/local/bin/warder
UNIT=/etc/systemd/system/warder.service
USERS=/etc/sysusers.d/warder.conf
SETTINGS_DIR=/etc/warder
SETTINGS_FILE=$SETTINGS_DIR/warder.env
DATA=/var/lib/warder

say() { printf 'warder: %s\n' "$*"; }
fail() {
    printf 'warder: %s\n' "$*" >&2
    exit 1
}

if [ "$(id -u)" -eq 0 ]; then
    as_root() { "$@"; }
else
    command -v sudo >/dev/null || fail "run this as root, or install sudo"
    as_root() { sudo "$@"; }
fi

uninstall() {
    remove_data=$1
    if [ -e "$UNIT" ]; then
        as_root systemctl disable --now --quiet warder.service
    fi
    as_root rm -f "$UNIT" "$COMMAND"
    as_root rm -rf "$LIB"
    as_root systemctl daemon-reload
    if [ "$remove_data" = yes ]; then
        as_root rm -rf "$DATA" "$SETTINGS_DIR" "$USERS"
        if getent passwd warder >/dev/null; then as_root userdel warder; fi
        if getent group warder >/dev/null; then as_root groupdel warder; fi
        say "Warder is uninstalled, with its data and its settings."
    else
        say "Warder is uninstalled. Its data is still in $DATA, and its settings in $SETTINGS_DIR."
        say "Install it again to go on with them, or remove them with the installer's --uninstall --remove-data."
    fi
}

case "${1:-}" in
    --uninstall)
        case "${2:-}" in
            '') uninstall no ;;
            --remove-data) uninstall yes ;;
            *) fail "unknown option: $2" ;;
        esac
        exit 0
        ;;
    '') ;;
    *) fail "unknown option: $1. Settings are taken from the environment, such as BASE_URL=https://errors.example.com" ;;
esac

[ "$(uname -s)" = Linux ] || fail "Warder is installed this way on Linux only"
case "$(uname -m)" in
    x86_64 | amd64) arch=amd64 ;;
    aarch64 | arm64) arch=arm64 ;;
    *) fail "there is no release for $(uname -m), only for amd64 and arm64" ;;
esac
[ -d /run/systemd/system ] || fail "this needs systemd, which does not run here"
for tool in curl sha256sum setpriv; do
    command -v "$tool" >/dev/null || fail "this needs $tool"
done
case "$releases" in
    https://* | file://*) ;;
    *) fail "WARDER_RELEASES must begin with https:// or file://" ;;
esac
case "$version" in
    latest) from=$releases/latest/download ;;
    v[0-9]*.[0-9]*.[0-9]*) from=$releases/download/$version ;;
    *) fail "WARDER_VERSION is latest or a version such as v1.2.0" ;;
esac
case "$version" in *[!A-Za-z0-9.+-]*) fail "WARDER_VERSION is latest or a version such as v1.2.0" ;; esac

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
trap 'exit 1' HUP INT TERM

binary=warder-linux-$arch
for name in SHA256SUMS "$binary" install.sh; do
    curl --fail --silent --show-error --location --proto '=https,file' --proto-redir '=https' --retry 3 \
        --output "$work/$name" "$from/$name" || fail "cannot download $from/$name"
done
# Each file has to have exactly one line, which only the files of the release do.
for name in "$binary" install.sh; do
    line=$(awk -v name="$name" '$2 == name || $2 == "*" name' "$work/SHA256SUMS")
    if [ -z "$line" ] || [ "$(printf '%s\n' "$line" | wc -l)" -ne 1 ]; then fail "SHA256SUMS has no line for $name"; fi
    (cd "$work" && printf '%s\n' "$line" | sha256sum --check --status) ||
        fail "$name does not have the checksum in SHA256SUMS, so nothing was changed"
done
chmod 755 "$work/$binary"
installing=$("$work/$binary" --version) || fail "the binary of the release does not run here"

# Settings are taken only the first time, and never changed afterwards: they are the Operator's.
first=no given=no value=
if ! as_root test -e "$SETTINGS_FILE"; then
    first=yes
    [ -n "${BASE_URL:-}" ] || fail "set BASE_URL to the address people will open, such as:
  curl -fsSL $releases/latest/download/install.sh | BASE_URL=https://errors.example.com sh"
    {
        echo "# Warder's settings, which 'warder --help' and the guide in its README explain. After a change, run:"
        echo "#   sudo systemctl restart warder"
        for name in $SETTINGS; do
            eval "given=\${$name+yes} value=\${$name-}"
            [ "$given" = yes ] || continue
            case "$value" in *'
'*) fail "$name has more than one line" ;; esac
            # In double quotes, which systemd reads with these four escaped.
            printf '%s="%s"\n' "$name" "$(printf '%s' "$value" | sed 's/[\\"$`]/\\&/g')"
        done
    } >"$work/warder.env"
else
    for name in $SETTINGS; do
        eval "given=\${$name+yes}"
        if [ "$given" = yes ]; then
            say "kept the settings in $SETTINGS_FILE, so $name and the others given are not used: change them there"
            break
        fi
    done
fi

cat >"$work/users" <<'EOF'
# The user that Warder's service runs as. Written by Warder's installer.
u warder - "Warder" /var/lib/warder
EOF

cat >"$work/command" <<'EOF'
#!/bin/sh
# Runs a command of Warder, such as `warder backup`, on the data of its service, as the user that the service runs
# as, so that whatever it writes stays the service's. Written by Warder's installer.
export DATA_DIR=/var/lib/warder
if [ "$(id -u)" -eq 0 ]; then
    exec setpriv --reuid=warder --regid=warder --init-groups -- /usr/local/lib/warder/warder "$@"
fi
exec /usr/local/lib/warder/warder "$@"
EOF

# It may bind ports 80 and 443 and write its data directory, and nothing else. It reads the system's certificate
# authorities in /etc/ssl.
cat >"$work/unit" <<'EOF'
# Written by Warder's installer, which writes it again each time. Change settings in /etc/warder/warder.env.
[Unit]
Description=Warder, error tracking for applications that use Sentry's SDKs
Documentation=https://github.com/ezolu/warder#self-hosting
Wants=network-online.target
After=network-online.target

[Service]
Type=exec
ExecStart=/usr/local/lib/warder/warder --data-dir /var/lib/warder
EnvironmentFile=/etc/warder/warder.env
User=warder
Group=warder
StateDirectory=warder
StateDirectoryMode=0700
UMask=0077
LimitNOFILE=65536
Restart=on-failure
RestartSec=5s

AmbientCapabilities=CAP_NET_BIND_SERVICE
CapabilityBoundingSet=CAP_NET_BIND_SERVICE
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectKernelLogs=yes
ProtectControlGroups=yes
ProtectClock=yes
ProtectHostname=yes
ProtectProc=invisible
ProcSubset=pid
RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6
RestrictNamespaces=yes
RestrictRealtime=yes
RestrictSUIDSGID=yes
LockPersonality=yes
MemoryDenyWriteExecute=yes
RemoveIPC=yes
SystemCallArchitectures=native
SystemCallFilter=@system-service
SystemCallFilter=~@privileged @resources
SystemCallErrorNumber=EPERM

[Install]
WantedBy=multi-user.target
EOF

# Puts `from` at `to` unless it is there already, without a moment in which `to` is half written. Says whether it
# changed anything.
put() {
    from=$1 to=$2 mode=$3
    if as_root test -f "$to" && [ "$(sha256sum <"$from")" = "$(as_root sha256sum <"$to")" ]; then
        return 1
    fi
    as_root install -D -m "$mode" "$from" "$to.new"
    as_root mv -f "$to.new" "$to"
}

restart=no
put "$work/users" "$USERS" 644 || true
as_root systemd-sysusers "$USERS"
if put "$work/$binary" "$LIB/warder" 755; then restart=yes; fi
put "$work/install.sh" "$LIB/install.sh" 644 || true
put "$work/command" "$COMMAND" 755 || true
if [ "$first" = yes ]; then
    as_root install -d -m 700 "$SETTINGS_DIR"
    put "$work/warder.env" "$SETTINGS_FILE" 600
    restart=yes
fi
if put "$work/unit" "$UNIT" 644; then
    as_root systemctl daemon-reload
    restart=yes
fi
as_root systemctl enable --quiet warder.service
if [ "$restart" = no ] && as_root systemctl is-active --quiet warder.service; then
    say "$installing is installed and running already, so nothing was changed."
    exit 0
fi
as_root systemctl restart warder.service

# Waits until this start of the service listens, which it logs once it has opened its data.
started=$(as_root systemctl show --property InvocationID --value warder.service)
waited=0
until as_root journalctl --quiet --output cat "_SYSTEMD_INVOCATION_ID=$started" | grep -q '"message":"listening"'; do
    if ! as_root systemctl is-active --quiet warder.service || [ "$waited" -ge 120 ]; then
        as_root journalctl --no-pager --lines 20 --unit warder.service >&2 || true
        fail "the service did not start. 'journalctl -u warder' says more, and the settings are in $SETTINGS_FILE"
    fi
    sleep 1
    waited=$((waited + 1))
done

say "$installing runs, as the service warder. Its data is in $DATA, and its settings in $SETTINGS_FILE."
if [ "$first" = yes ]; then
    say "Open ${BASE_URL} to create your Organisation."
fi
