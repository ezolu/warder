#!/bin/sh
# Installs Warder on Linux with systemd, as a service, from this repository's GitHub Releases. Run it again to update
# it or to mend an installation: what is the same stays as it is, and the data and the settings are always kept.
#
#   curl -fsSL https://github.com/ezolu/warder/releases/latest/download/install.sh | BASE_URL=https://errors.example.com sh
#
# The first time, it takes Warder's settings from the environment, such as BASE_URL above, and writes them to
# /etc/warder/warder.env, where they stay. If the service has no Installation key, SECRET_KEY_BASE, it adds one there,
# also later and in an update, and never replaces one. It also takes these:
#   WARDER_VERSION   The release to install, such as v1.2.0 [default: latest]
#   WARDER_RELEASES  Where the releases are, in GitHub's layout: an https or a file address. Updates look there too
#                    [default: https://github.com/ezolu/warder/releases]
#
# Every day, the installed copy of this file looks for a new release and updates to it, after a backup. If the new
# version does not start, or is not well after WARDER_WATCH seconds [default: 120], the version before and its data
# come back, with all that the server took meanwhile, and that release is not tried again by itself. Running this again
# to install another release over an installation does the same. To update now, also to a release that failed before:
#   sudo warder update
# To stop the daily updates:
#   sudo systemctl disable --now warder-update.timer
#
# To uninstall it, keeping the data in /var/lib/warder and the settings:
#   sudo sh /usr/local/lib/warder/install.sh --uninstall
# Add --remove-data to remove those too.
set -eu

# Every setting that `warder --help` lists, but the data directory, which is the service's.
SETTINGS="LISTEN_ADDR TRUSTED_PROXIES BASE_URL TLS_LISTEN_ADDR REDIRECT_LISTEN_ADDR ACME_DIRECTORY CHANNEL_HOSTS ONLY_CHANNEL_HOSTS
DAILY_BACKUPS BACKUP_SPEED SMTP_ADDRESS SMTP_PORT SMTP_SECURITY SMTP_USERNAME SMTP_PASSWORD MAILER_FROM_ADDRESS
SETUP_CODE SECRET_KEY_BASE"

LIB=/usr/local/lib/warder
COMMAND=/usr/local/bin/warder
UNIT=/etc/systemd/system/warder.service
UPDATE_UNIT=/etc/systemd/system/warder-update.service
TIMER=/etc/systemd/system/warder-update.timer
RECOVERY_UNIT=/etc/systemd/system/warder-recovery.service
USERS=/etc/sysusers.d/warder.conf
SETTINGS_DIR=/etc/warder
SETTINGS_FILE=$SETTINGS_DIR/warder.env
DATA=/var/lib/warder
# Where the releases were installed from, so that updates look there too.
RELEASES_FILE=$LIB/releases
# What the installation was before an update, to go back to: the files of the release and the units.
PREVIOUS=$LIB/previous.tar
# The versions of the releases that failed in an update, as their binaries say them, which the daily update does not try
# again.
FAILED=$LIB/failed
# The version of the release that an update installs, which is added to those that failed if it goes back.
INSTALLING=$LIB/installing
# Says that an update is under way, and holds where its backup is once it is taken. While it is there, the server keeps
# what leaves its Backlog, so that going back to the backup loses nothing that the server answered.
UPDATING=$DATA/updating
# Held by the update and by what goes back after one, so that they never run at once.
TURN=/run/warder-update.lock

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

if [ -n "${WARDER_RELEASES:-}" ]; then
    releases=$WARDER_RELEASES
elif [ -f "$RELEASES_FILE" ]; then
    releases=$(cat "$RELEASES_FILE")
else
    releases=https://github.com/ezolu/warder/releases
fi
version=${WARDER_VERSION:-latest}
watch=${WARDER_WATCH:-120}

uninstall() {
    remove_data=$1
    if [ -e "$TIMER" ]; then
        as_root systemctl disable --now --quiet warder-update.timer
    fi
    if [ -e "$UNIT" ]; then
        as_root systemctl disable --now --quiet warder.service
    fi
    as_root systemctl stop --quiet warder-recovery.service 2>/dev/null || true
    as_root rm -f "$UNIT" "$UPDATE_UNIT" "$TIMER" "$RECOVERY_UNIT" "$COMMAND" "$UPDATING"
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

# The checksum of a file, or nothing if there is none.
checksum() {
    if as_root test -f "$1"; then as_root sha256sum <"$1" | cut -d ' ' -f 1; fi
}

# Waits until this start of the service listens, which it logs once it has opened its data. Fails if it stops first or
# takes two minutes.
until_it_listens() {
    started=$(as_root systemctl show --property InvocationID --value warder.service)
    waited=0
    until as_root journalctl --quiet --output cat "_SYSTEMD_INVOCATION_ID=$started" | grep -q '"message":"listening"'; do
        if ! as_root systemctl is-active --quiet warder.service || [ "$waited" -ge 120 ]; then
            as_root journalctl --no-pager --lines 20 --unit warder.service >&2 || true
            return 1
        fi
        sleep 1
        waited=$((waited + 1))
    done
}

# Says where to create the Organisation and with which setup code, also when this runs again after a start that failed.
# Fails if there is nothing to set up, or the release is from before v0.3.0, which has no such command. A release that is
# stuck gets 10 seconds, so that an update to it still goes back.
say_how_to_set_up() {
    shown=$(as_root timeout --kill-after 5 10 "$COMMAND" setup-code 2>/dev/null) || return 1
    say "$shown"
}

# Takes the turn to update or to go back after an update, or says that another has it. It is held until this ends. A
# lock needs no right to write, so an Operator who is not root takes it too.
take_turn() {
    command -v flock >/dev/null || fail "this needs flock"
    as_root test -e "$TURN" || as_root touch "$TURN"
    exec 9<"$TURN"
    flock -n 9
}

# Puts the version before an update and its data back. With `start`, the service runs, and is stopped first and started
# again; without, it is about to start, as after the server was cut off from power.
go_back() {
    why=$1 start=$2
    under_way=no
    backup=$(as_root cat "$UPDATING")
    if [ -z "$backup" ]; then
        # The release was not installed yet, and the server only kept what it processed.
        as_root rm -f "$UPDATING"
        say "$why, before anything was changed."
        return 0
    fi
    say "$why, so the version before it and its data come back."
    if [ "$start" = yes ]; then
        as_root systemctl stop warder.service
    fi
    # By its version, as one that changes only this file or the units fails as surely as one with another binary.
    failed=$(as_root cat "$INSTALLING" 2>/dev/null || true)
    units=$(cat "$UNIT" "$UPDATE_UNIT" "$TIMER" "$RECOVERY_UNIT" 2>/dev/null | sha256sum)
    as_root tar --extract --absolute-names --file "$PREVIOUS"
    if [ -n "$failed" ]; then
        printf '%s\n' "$failed" | as_root tee -a "$FAILED" >/dev/null
    fi
    as_root rm -f "$INSTALLING"
    if [ "$(cat "$UNIT" "$UPDATE_UNIT" "$TIMER" "$RECOVERY_UNIT" 2>/dev/null | sha256sum)" != "$units" ]; then
        as_root systemctl daemon-reload
    fi
    # The version before does it, which knows its data.
    if ! restored=$(as_root "$COMMAND" restore --after-update "$backup" 2>&1); then
        fail "the data could not go back to the backup in $backup, so the service is stopped: $restored
Run 'sudo sh $LIB/install.sh --recover' to try again."
    fi
    say "$restored"
    as_root rm -f "$UPDATING"
    as_root sync
    if [ "$start" = yes ]; then
        as_root systemctl start warder.service
        until_it_listens ||
            fail "the version before did not start either. 'journalctl -u warder' says more"
        say "$("$LIB/warder" --version) runs again."
    fi
}

# Goes back if an update was cut off, as by a loss of power, or as its unit stopped. With `start`, the service is
# started again; without, systemd starts it next.
recover() {
    take_turn || exit 0
    if as_root test -e "$UPDATING"; then
        go_back "an update was cut off" "$1"
    fi
}

mode=install why=
case "${1:-}" in
    --uninstall)
        case "${2:-}" in
            '') uninstall no ;;
            --remove-data) uninstall yes ;;
            *) fail "unknown option: $2" ;;
        esac
        exit 0
        ;;
    --update)
        mode=update version=latest
        case "${2:-}" in
            daily | asked) why=$2 ;;
            *) fail "--update is followed by daily or asked" ;;
        esac
        ;;
    # Before the service starts, from warder-recovery.service.
    --recover)
        recover no
        exit 0
        ;;
    # Once the daily update has ended, in whatever way, from warder-update.service.
    --update-ended)
        recover yes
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
for tool in curl sha256sum setpriv tar; do
    command -v "$tool" >/dev/null || fail "this needs $tool"
done
case "$releases" in
    https://* | file://*) ;;
    *) fail "WARDER_RELEASES must begin with https:// or file://" ;;
esac
case "$releases" in *[!A-Za-z0-9._~:/+-]*) fail "WARDER_RELEASES has a character that an address does not need" ;; esac
# Never a pre-release, such as v1.2.0-rc.1: the daily update follows the latest release, which could be older.
if [ "$version" = latest ]; then
    from=$releases/latest/download
elif printf '%s\n' "$version" | grep -Eqx 'v[0-9]+\.[0-9]+\.[0-9]+'; then
    from=$releases/download/$version
else
    fail "WARDER_VERSION is latest or a version such as v1.2.0"
fi
case "$watch" in '' | *[!0-9]*) fail "WARDER_WATCH is a number of seconds" ;; esac
# Warder would not start with a key that it refuses, so nothing is changed then.
if [ -n "${SECRET_KEY_BASE:-}" ]; then
    case "$SECRET_KEY_BASE" in *'
'*) fail "SECRET_KEY_BASE has more than one line" ;; esac
    if [ "$(printf '%s' "$SECRET_KEY_BASE" | LC_ALL=C tr -cd '!-~' | wc -c)" -lt 32 ]; then
        fail "SECRET_KEY_BASE needs at least 32 letters, digits or signs, so that nobody can guess it"
    fi
fi
# An update hands the files that it checked to the installer of the new release.
if [ -n "${WARDER_FILES:-}" ]; then from=file://$WARDER_FILES; fi

under_way=no
# An update hands the files to the installer of the new release while it holds the turn, and that installs them.
# Anything else that changes an installation takes the turn, as an update does.
if [ -z "${WARDER_FILES:-}" ] && { [ "$mode" = update ] || as_root test -e "$LIB/warder"; }; then
    take_turn || fail "another update is under way"
    if as_root test -e "$UPDATING"; then
        if [ "$mode" = update ]; then
            go_back "an update was cut off" yes
        else
            fail "an update was cut off, so nothing was changed. 'sudo warder update' puts the version before it back, and then updates"
        fi
    fi
fi

# Not in /tmp, where many a server runs nothing: in the installer's own directory, where the binary runs from anyway.
work=
# An update that does not finish goes back, whatever ended it. A first installation that did not get far leaves nothing.
trap 'if [ -n "$work" ]; then as_root rm -rf "$work"; as_root rmdir "$LIB" 2>/dev/null || true; fi
if [ "$under_way" = yes ]; then go_back "the update did not finish" yes; fi' EXIT
trap 'exit 1' HUP INT TERM
as_root install -d -m 755 "$LIB"
work=$(as_root mktemp -d "$LIB/staging.XXXXXXXX")
as_root chown "$(id -u):$(id -g)" "$work"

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

# Another release over an installation is installed as an update, with a backup to go back to if it fails.
if [ "$mode" = install ] && [ -z "${WARDER_FILES:-}" ] && as_root test -e "$LIB/warder"; then
    if [ "$(sha256sum <"$work/$binary" | cut -d ' ' -f 1)" != "$(checksum "$LIB/warder")" ] ||
        [ "$(checksum "$work/install.sh")" != "$(checksum "$LIB/install.sh")" ]; then
        mode=update why=asked
    fi
fi

if [ "$mode" = update ]; then
    new=$(sha256sum <"$work/$binary" | cut -d ' ' -f 1)
    if [ "$new" = "$(checksum "$LIB/warder")" ] &&
        [ "$(checksum "$work/install.sh")" = "$(checksum "$LIB/install.sh")" ]; then
        say "$installing is installed already, so there is nothing to update."
        exit 0
    fi
    if [ "$why" = daily ] && as_root grep -qxF "$installing" "$FAILED" 2>/dev/null; then
        say "$installing failed here before, so it is not tried again by itself. 'sudo warder update' tries it."
        exit 0
    fi
    say "updating $("$LIB/warder" --version) to $installing"

    # From here on, the server keeps what it processes, so the backup must be taken after this.
    printf '' | as_root tee "$UPDATING.new" >/dev/null
    as_root chown warder:warder "$UPDATING.new"
    as_root chmod 600 "$UPDATING.new"
    as_root mv -f "$UPDATING.new" "$UPDATING"
    under_way=yes
    # The server's own speed for backups leaves the disk to ingest.
    taken=$(as_root "$COMMAND" backup 2>&1) || {
        under_way=no
        as_root rm -f "$UPDATING"
        fail "the backup failed, so nothing was changed: $taken"
    }
    backup=${taken##* to }
    backup=${backup%.}
    as_root rm -f "$PREVIOUS"
    files=
    for file in "$LIB/warder" "$LIB/install.sh" "$RELEASES_FILE" "$COMMAND" "$UNIT" "$UPDATE_UNIT" "$TIMER" \
        "$RECOVERY_UNIT"; do
        if [ -e "$file" ]; then files="$files $file"; fi
    done
    # shellcheck disable=SC2086 # The paths have no spaces.
    as_root tar --create --absolute-names --file "$PREVIOUS" $files
    printf '%s\n' "$installing" | as_root tee "$INSTALLING" >/dev/null
    # Only now is there something to go back to.
    printf '%s\n' "$backup" | as_root tee "$UPDATING.new" >/dev/null
    as_root chown warder:warder "$UPDATING.new"
    as_root mv -f "$UPDATING.new" "$UPDATING"
    as_root sync

    # The installer of the new release installs it, as it may need to install it otherwise.
    WARDER_FILES=$work WARDER_RELEASES=$releases sh "$work/install.sh" || fail "$installing did not start"
    started=$(as_root systemctl show --property InvocationID --value warder.service)
    say "watching $installing for $watch seconds before it is kept"
    waited=0
    while [ "$waited" -lt "$watch" ]; do
        sleep 1
        waited=$((waited + 1))
        if [ "$(as_root systemctl show --property InvocationID --value warder.service)" != "$started" ] ||
            ! as_root systemctl is-active --quiet warder.service; then
            fail "$installing stopped while it was watched"
        fi
    done
    well=$(as_root "$COMMAND" status 2>&1) || fail "$installing is not well: ${well#error: }"

    under_way=no
    as_root rm -f "$UPDATING" "$INSTALLING"
    as_root sync
    say "$installing runs, and is kept. The backup taken before it is $backup."
    exit 0
fi

# Prints the setting $1 with the value $2 as the service reads it: in double quotes, in which systemd reads these four
# escaped.
setting() {
    printf '%s="%s"\n' "$1" "$(printf '%s' "$2" | sed 's/[\\"$`]/\\&/g')"
}

# Settings are taken only the first time, and never changed afterwards: they are the Operator's. Only the Installation key
# is also added later, below, if there is none.
first=no given=no value=
if ! as_root test -e "$SETTINGS_FILE"; then
    first=yes
    [ -n "${BASE_URL:-}" ] || fail "set BASE_URL to the address people will open, such as:
  curl -fsSL $releases/latest/download/install.sh | BASE_URL=https://errors.example.com sh"
    {
        echo "# Warder's settings, which 'warder --help' and docs/self-hosting/README.md in its repository explain. After a change, run:"
        echo "#   sudo systemctl restart warder"
        for name in $SETTINGS; do
            eval "given=\${$name+yes} value=\${$name-}"
            if [ "$given" != yes ] || [ "$name" = SECRET_KEY_BASE ]; then continue; fi
            case "$value" in *'
'*) fail "$name has more than one line" ;; esac
            setting "$name" "$value"
        done
    } >"$work/warder.env"
else
    for name in $SETTINGS; do
        eval "given=\${$name+yes}"
        if [ "$given" = yes ] && [ "$name" != SECRET_KEY_BASE ]; then
            say "kept the settings in $SETTINGS_FILE, so $name and the others given are not used: change them there"
            break
        fi
    done
fi

printf '%s\n' "$releases" >"$work/releases"

cat >"$work/users" <<'EOF'
# The user that Warder's service runs as. Written by Warder's installer.
u warder - "Warder" /var/lib/warder
EOF

cat >"$work/command" <<'EOF'
#!/bin/sh
# Runs a command of Warder, such as `warder backup`, on the data of its service, as the user that the service runs
# as, so that whatever it writes stays the service's. `warder update` updates it now. Written by Warder's installer.
export DATA_DIR=/var/lib/warder
if [ "${1:-}" = update ]; then
    if [ "$(id -u)" -ne 0 ]; then
        echo "error: run it as root: sudo warder update" >&2
        exit 1
    fi
    exec /bin/sh /usr/local/lib/warder/install.sh --update asked
fi
if [ "$(id -u)" -eq 0 ]; then
    exec setpriv --reuid=warder --regid=warder --init-groups -- /usr/local/lib/warder/warder "$@"
fi
exec /usr/local/lib/warder/warder "$@"
EOF

# It may bind ports 80 and 443 and write its data directory, and nothing else. It reads the system's certificate
# authorities in /etc/ssl. Updates are done by root, beside it.
cat >"$work/unit" <<'EOF'
# Written by Warder's installer, which writes it again each time. Change settings in /etc/warder/warder.env.
[Unit]
Description=Warder, error tracking for applications that use Sentry's SDKs
Documentation=https://github.com/ezolu/warder/blob/main/docs/self-hosting/README.md
Wants=network-online.target
Requires=warder-recovery.service
After=network-online.target warder-recovery.service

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

cat >"$work/update-unit" <<'EOF'
# Written by Warder's installer. Its timer starts it every day.
[Unit]
Description=Warder's daily update, which goes back to the version before if the new one fails
Documentation=https://github.com/ezolu/warder/blob/main/docs/self-hosting/README.md#updates
Wants=network-online.target
After=network-online.target warder-recovery.service

[Service]
Type=oneshot
ExecStart=/bin/sh /usr/local/lib/warder/install.sh --update daily
ExecStopPost=/bin/sh /usr/local/lib/warder/install.sh --update-ended
TimeoutStartSec=2h
EOF

cat >"$work/timer" <<'EOF'
# Written by Warder's installer. To stop the daily updates: sudo systemctl disable --now warder-update.timer
[Unit]
Description=Warder's daily update
Documentation=https://github.com/ezolu/warder/blob/main/docs/self-hosting/README.md#updates

[Timer]
OnCalendar=daily
RandomizedDelaySec=4h
Persistent=true

[Install]
WantedBy=timers.target
EOF

cat >"$work/recovery-unit" <<'EOF'
# Written by Warder's installer. Before the service starts, it goes back to the version before an update that was cut
# off, as by a loss of power.
[Unit]
Description=Warder's recovery from an update that was cut off
Documentation=https://github.com/ezolu/warder/blob/main/docs/self-hosting/README.md#updates
Before=warder.service

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/sh /usr/local/lib/warder/install.sh --recover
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

# Whether the settings that it reads, one on a line as NAME=value, have an Installation key. As systemd has it, the last
# one counts, and an empty one is none.
has_key() {
    awk '/^[ \t]*SECRET_KEY_BASE[ \t]*=/ { value = $0; sub(/^[^=]*=/, "", value); gsub(/[ \t"\047]/, "", value); key = value }
        END { exit key == "" }'
}

# Whether the service has an Installation key already, wherever the Operator set it: in one of the files that it reads,
# in a drop-in, or in what systemd or a program before Warder gives it.
key_is_set() {
    as_root cat "$SETTINGS_FILE" | has_key && return 0
    # A drop-in that was written and not loaded yet counts too.
    as_root systemctl daemon-reload
    as_root systemctl show --property EnvironmentFiles --value warder.service |
        sed 's/ (ignore_errors=[a-z]*)$//' | while IFS= read -r files; do
        # Each may be a pattern, which root expands, and may lack the end of its last line.
        # shellcheck disable=SC2016
        as_root sh -c 'IFS=; for file in $1; do cat "$file"; echo; done' sh "$files" </dev/null 2>/dev/null
    done | has_key && return 0
    # As systemctl shows it: NAME=value, with quotes around it if it has spaces.
    as_root systemctl show --property Environment --value warder.service |
        grep -Eq "(^|[ \"'])SECRET_KEY_BASE=[\"']?[^ \"']" && return 0
    as_root systemctl show-environment | has_key && return 0
    pid=$(as_root systemctl show --property MainPID --value warder.service)
    [ "${pid:-0}" != 0 ] && as_root cat "/proc/$pid/environ" 2>/dev/null | tr '\0' '\n' | has_key
}

# Whether the settings that it reads end inside quotes that nothing closes. systemd takes those up to the end of the file,
# so whatever is added there would become part of the last value.
ends_in_quotes() {
    LC_ALL=C awk '
        BEGIN { at = "start" }
        {
            line = $0 "\n"
            for (i = 1; i <= length(line); i++) {
                c = substr(line, i, 1)
                if (escaped) escaped = 0
                else if (c == "\\" && (at == "value" || at == "text" || at == "\"")) {
                    escaped = 1
                    if (at == "value") at = "text"
                }
                else if (at == "\"" || at == "\047") { if (c == at) at = "value" }
                else if (c == "\n") at = "start"
                else if (at == "name") { if (c == "=") at = "value" }
                else if (c ~ /[ \t\r]/) continue
                else if (at == "start") at = c ~ /[#;]/ ? "comment" : "name"
                else if (at == "value") at = c == "\"" || c == "\047" ? c : "text"
            }
        }
        END { exit at != "\"" && at != "\047" }'
}

# Adds the Installation key that was given, or a new one, to the end of the settings, and changes nothing else of them:
# not their owner nor who may read them, nor a link to them. There is no moment in which they are half written.
add_key() {
    key=${SECRET_KEY_BASE:-}
    if [ -z "$key" ]; then
        key=$(head -c 32 /dev/urandom | od -An -v -tx1 | tr -d ' \n')
        [ "${#key}" -eq 64 ] || return 1
    fi
    file=$(as_root readlink -f "$SETTINGS_FILE") || return 1
    # The key is only ever in a pipe, as others on the server can see arguments. The empty line ends a last line that has
    # no end.
    if as_root cp -a "$file" "$file.new" &&
        {
            printf '\n\n%s\n' "# The Installation key, which encrypts secrets that are entered on Warder's pages. Keep a copy, apart from the backups."
            setting SECRET_KEY_BASE "$key"
        } | as_root tee -a "$file.new" >/dev/null &&
        as_root sync && as_root mv -f "$file.new" "$file" && as_root sync; then
        return 0
    fi
    as_root rm -f "$file.new" || true
    return 1
}

restart=no reload=no timer_is_new=no
put "$work/users" "$USERS" 644 || true
as_root systemd-sysusers "$USERS"
if put "$work/$binary" "$LIB/warder" 755; then restart=yes; fi
put "$work/install.sh" "$LIB/install.sh" 644 || true
put "$work/releases" "$RELEASES_FILE" 644 || true
put "$work/command" "$COMMAND" 755 || true
if [ "$first" = yes ]; then
    as_root install -d -m 700 "$SETTINGS_DIR"
    put "$work/warder.env" "$SETTINGS_FILE" 600
    restart=yes
fi
# The Operator may have turned the daily updates off, which only a new installation turns on.
if [ ! -e "$TIMER" ]; then timer_is_new=yes; fi
if put "$work/unit" "$UNIT" 644; then reload=yes restart=yes; fi
if put "$work/update-unit" "$UPDATE_UNIT" 644; then reload=yes; fi
if put "$work/timer" "$TIMER" 644; then reload=yes; fi
if put "$work/recovery-unit" "$RECOVERY_UNIT" 644; then reload=yes; fi
if [ "$reload" = yes ]; then as_root systemctl daemon-reload; fi
if key_is_set; then
    if [ -n "${SECRET_KEY_BASE:-}" ]; then
        say "kept the Installation key that the service has, so the SECRET_KEY_BASE given is not used"
    fi
elif as_root cat "$SETTINGS_FILE" | ends_in_quotes; then
    say "added no Installation key to $SETTINGS_FILE, as its last value has a quote that is never closed. Close it, and run the installer again or wait for the next update"
elif add_key; then
    restart=yes
    say "added an Installation key, SECRET_KEY_BASE, to $SETTINGS_FILE. Keep a copy of it, apart from the backups"
else
    # Warder does all but keep secrets without one, so this fails no update.
    say "could not add an Installation key to $SETTINGS_FILE. Set SECRET_KEY_BASE there yourself"
fi
as_root systemctl enable --quiet warder.service
if [ "$timer_is_new" = yes ]; then as_root systemctl enable --now --quiet warder-update.timer; fi
if [ "$restart" = no ] && as_root systemctl is-active --quiet warder.service; then
    say "$installing is installed and running already, so nothing was changed."
    say_how_to_set_up || true
    exit 0
fi
as_root systemctl restart warder.service
until_it_listens || fail "the service did not start. 'journalctl -u warder' says more, and the settings are in $SETTINGS_FILE"

say "$installing runs, as the service warder. Its data is in $DATA, and its settings in $SETTINGS_FILE."
if ! say_how_to_set_up && [ "$first" = yes ]; then
    # A release from before v0.3.0, which asks for no code, or data that was kept.
    say "Open ${BASE_URL} to use it."
fi
