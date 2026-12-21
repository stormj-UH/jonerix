#!/bin/mksh
# The real tailscaled, no network.
#
#   mksh tests/real-daemon.sh SCRIPT OLD-DIR NEW-DIR
#
# Run as root in a throwaway root inside a private network namespace
# (loopback only), never on a host that runs Tailscale: /bin/tailscale and
# /bin/tailscaled are overwritten.  OLD-DIR and NEW-DIR hold two official
# static releases.  tailscaled runs with --tun=userspace-networking and
# its own state directory and socket under /var/lib/tsu-test and
# /run/tsu-test; it is never logged in (no `tailscale up` or `login`), so
# its state stays NeedsLogin.  The updater (copies NEW-DIR into /bin) and
# the upstream query are stubs, because there is no network; the restart
# stub stops the test daemon and starts /bin/tailscaled again.  The health
# check is the script's own, reading the real `tailscale status --json`.

set -u
S=${1:?usage: real-daemon.sh SCRIPT OLD-DIR NEW-DIR}
OLD=${2:?}
NEW=${3:?}
T=$(mktemp -d /tmp/tsu-real-daemon.XXXXXX) || exit 1
SD=/var/lib/tsu-test
RD=/run/tsu-test
SOCK=$RD/tailscaled.sock
LOG=/var/log/jonerix-tailscale-update.log
BK=/var/backups/jonerix-tailscale-update
failures=0
checks=0
fail() { print -r -- "FAIL: $*"; failures=$((failures + 1)); }
check() { _d=$1; shift; checks=$((checks + 1)); "$@" || fail "$_d"; }
out_has() { grep -q -F -e "$1" "$T/out"; }
pair_is() { cmp -s "$1/tailscale" /bin/tailscale && cmp -s "$1/tailscaled" /bin/tailscaled; }

oldv=$("$OLD/tailscale" version | head -n 1)
newv=$("$NEW/tailscale" version | head -n 1)
print "real-daemon: old $oldv, new $newv"
mkdir -p "$SD" "$RD"

# Restart stub: stop the test daemon, start /bin/tailscaled again.  The
# version named by $TSU_TEST_BREAK gets an unknown flag and exits at once.
cat > "$T/restart" <<EOF
#!/bin/mksh
p=\$(cat "$RD/pid" 2> /dev/null)
if [ -n "\$p" ] && kill "\$p" 2> /dev/null; then
    i=0
    while kill -0 "\$p" 2> /dev/null && [ \$i -lt 100 ]; do sleep 0.1; i=\$((i + 1)); done
fi
v=\$(/bin/tailscaled --version 2> /dev/null | head -n 1)
extra=
[ "\$v" = "\${TSU_TEST_BREAK:-}" ] && extra=--no-such-flag
/bin/tailscaled --tun=userspace-networking --statedir="$SD" \\
    --state="$SD/tailscaled.state" --socket="$SOCK" --port=0 \$extra \\
    >> /var/log/tsu-test-daemon.log 2>&1 < /dev/null &
print \$! > "$RD/pid"
print "restart \$v" >> "$T/calls"
EOF
cat > "$T/install-new" <<EOF
#!/bin/mksh
for b in tailscale tailscaled; do
    cp -p "$NEW/\$b" "/bin/.\$b.test" && mv -f "/bin/.\$b.test" "/bin/\$b" || exit 1
done
print "Updated /bin/tailscale"
print "Updated /bin/tailscaled"
EOF
chmod 755 "$T/restart" "$T/install-new"

stop_daemon() {
    p=$(cat "$RD/pid" 2> /dev/null)
    [ -n "$p" ] && kill "$p" 2> /dev/null
    sleep 1
}
trap 'stop_daemon; rm -rf "$T" "$SD" "$RD"' EXIT

state() {
    /bin/tailscale --socket="$SOCK" status --json --peers=false 2> /dev/null |
        sed -n 's/^[[:space:]]*"BackendState":[[:space:]]*"\([^"]*\)".*/\1/p'
}
daemon_version() {
    /bin/tailscale --socket="$SOCK" version --daemon 2> /dev/null | sed -n 's/^Daemon: \([0-9.]*\).*/\1/p'
}
wait_state() { # STATE
    i=0
    while [ "$(state)" != "$1" ] && [ $i -lt 60 ]; do sleep 0.5; i=$((i + 1)); done
    [ "$(state)" = "$1" ]
}
run() {
    env TSU_RESTART="$T/restart" TSU_SOCKET="$SOCK" TSU_UPDATER="$T/install-new" \
        TSU_HEALTH_TIMEOUT=30 "$@" > "$T/out" 2>&1
    rc=$?
    sed 's/^/    | /' "$T/out"
}
install_pair() { # DIR
    for b in tailscale tailscaled; do
        cp -p "$1/$b" "/bin/.$b.test" && mv -f "/bin/.$b.test" "/bin/$b"
    done
}

mkdir -p "${LOG%/*}"
install_pair "$OLD"
rm -rf "$BK"
: > "$LOG"
: > "$T/calls"
"$T/restart"
check "the test daemon starts and settles in NeedsLogin" wait_state NeedsLogin
check "it runs $oldv" [ "$(daemon_version)" = "$oldv" ]
pid0=$(cat "$RD/pid")

print "== no update available"
run env TSU_UPSTREAM="echo $oldv" mksh "$S"
check "exit 0 (rc $rc)" [ "$rc" = 0 ]
check "says up to date" out_has "Tailscale $oldv is up to date"
check "the daemon was not restarted" [ "$(cat "$RD/pid")" = "$pid0" ]

print "== update applied, the new daemon does not come back"
run env TSU_UPSTREAM="echo $newv" TSU_TEST_BREAK="$newv" mksh "$S"
check "exit 1 (rc $rc)" [ "$rc" = 1 ]
check "the old pair is back byte for byte" pair_is "$OLD"
check "the new daemon was started, then the old one" eval 'grep -q -x "restart $newv" "$T/calls" && [ "$(tail -n 1 "$T/calls")" = "restart $oldv" ]'
check "the daemon answers again with $oldv" [ "$(daemon_version)" = "$oldv" ]
check "in its old state" [ "$(state)" = NeedsLogin ]
check "the reason is logged" grep -q "not answering on $SOCK" "$LOG"
check "the rollback is reported" out_has "rolled back to Tailscale $oldv, tailscaled healthy again (NeedsLogin, version $oldv)"

print "== update applied and healthy"
: > "$T/calls"
run env TSU_UPSTREAM="echo $newv" mksh "$S"
check "exit 0 (rc $rc)" [ "$rc" = 0 ]
check "the new pair is installed" pair_is "$NEW"
check "the old pair is kept byte for byte" eval 'cmp -s "$OLD/tailscale" "$BK/tailscale" && cmp -s "$OLD/tailscaled" "$BK/tailscaled"'
check "restarted once" [ "$(grep -c restart "$T/calls")" = 1 ]
check "the daemon runs $newv" [ "$(daemon_version)" = "$newv" ]
check "in its old state" [ "$(state)" = NeedsLogin ]
check "the update is reported" out_has "updated Tailscale $oldv -> $newv; tailscaled healthy (NeedsLogin, version $newv)"

print "== the log"
sed 's/^/    | /' "$LOG"
print "real-daemon tests: $checks checks, $failures failures"
[ "$failures" = 0 ]
