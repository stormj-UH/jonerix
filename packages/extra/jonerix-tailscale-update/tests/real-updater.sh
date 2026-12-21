#!/bin/mksh
# The real upstream updater, no daemon.
#
#   mksh tests/real-updater.sh SCRIPT OLD-DIR NEW-DIR
#
# Run as root in a throwaway root that has network access and whose /bin
# may be overwritten (never on a host that runs Tailscale).  OLD-DIR holds
# an older official static tailscale/tailscaled pair, NEW-DIR the pair of
# the release pkgs.tailscale.com currently serves for that track, both
# checked against the published .sha256 beforehand.  The real
# `tailscale version --upstream` and `tailscale update --yes` are used;
# tailscaled is never started, so the restart and the health probe are
# stubs, and every CLI call goes to a socket that does not exist.  The
# script under test runs with its default paths for the backup, the
# cache, the lock and the log.

set -u
S=${1:?usage: real-updater.sh SCRIPT OLD-DIR NEW-DIR}
OLD=${2:?}
NEW=${3:?}
T=$(mktemp -d /tmp/tsu-real-updater.XXXXXX) || exit 1
trap 'rm -rf "$T"' EXIT
LOG=/var/log/jonerix-tailscale-update.log
BK=/var/backups/jonerix-tailscale-update
failures=0
checks=0
fail() { print -r -- "FAIL: $*"; failures=$((failures + 1)); }
check() { _d=$1; shift; checks=$((checks + 1)); "$@" || fail "$_d"; }
out_has() { grep -q -F -e "$1" "$T/out"; }
pair_is() { cmp -s "$1/tailscale" /bin/tailscale && cmp -s "$1/tailscaled" /bin/tailscaled; }
calls() { grep -c -x -e "$1" "$T/calls" 2> /dev/null; }
# The updater writes NAME.new in /bin before renaming it into place.
no_new() { [ -z "$(ls -A /bin | grep -x -e 'tailscale\.new' -e 'tailscaled\.new')" ]; }

oldv=$("$OLD/tailscale" version | head -n 1)
newv=$("$NEW/tailscale" version | head -n 1)
print "real-updater: old $oldv, new $newv"

# The restart stub "starts" the tailscaled on disk: it records that
# version as running, unless it is \$TSU_TEST_UNHEALTHY, which does not
# come back.  The health stub reports the recorded daemon.
cat > "$T/restart" <<EOF
#!/bin/mksh
print restart >> "$T/calls"
v=\$(/bin/tailscaled --version 2> /dev/null | head -n 1)
if [ -n "\$v" ] && [ "\$v" != "\${TSU_TEST_UNHEALTHY:-}" ]; then
    print -r -- "\$v" > "$T/running"
else
    rm -f "$T/running"
fi
EOF
cat > "$T/health" <<EOF
#!/bin/mksh
v=\$(cat "$T/running" 2> /dev/null) || exit 1
print -r -- "Running nodekey:stub \$v-tstub"
EOF
chmod 755 "$T/restart" "$T/health"

install_pair() { # DIR
    for b in tailscale tailscaled; do
        cp -p "$1/$b" "/bin/.$b.test" && mv -f "/bin/.$b.test" "/bin/$b"
    done
}
run() {
    env TSU_RESTART="$T/restart" TSU_HEALTH="$T/health" \
        TSU_SOCKET=/run/tsu-none/tailscaled.sock TSU_HEALTH_TIMEOUT=3 \
        "$@" > "$T/out" 2>&1
    rc=$?
    sed 's/^/    | /' "$T/out"
}

mkdir -p "${LOG%/*}"
install_pair "$OLD"
print -r -- "$oldv" > "$T/running"
: > "$T/calls"
rm -rf "$BK" /var/cache/jonerix-tailscale-update
: > "$LOG"

print "== -n: is an update available?"
run mksh "$S" -n
check "-n exits 0 (rc $rc)" [ "$rc" = 0 ]
check "-n names the update" out_has "update available: Tailscale $oldv -> $newv"
check "-n changes nothing" pair_is "$OLD"

print "== real update, the new daemon does not come back: rollback"
run env TSU_TEST_UNHEALTHY="$newv" mksh "$S"
check "exit 1 (rc $rc)" [ "$rc" = 1 ]
check "the updater checked the signature" grep -q 'Signature OK' "$LOG"
check "the updater downloaded into the package's cache" grep -q 'Extracting "/var/cache/jonerix-tailscale-update/tailscale-update/' "$LOG"
check "the updater replaced both binaries" grep -q 'Updated /bin/tailscaled' "$LOG"
check "the old pair is back byte for byte" pair_is "$OLD"
check "restarted twice (new, old)" [ "$(calls restart)" = 2 ]
check "the rollback is reported" out_has "rolled back to Tailscale $oldv"
check "the download is gone" [ ! -e /var/cache/jonerix-tailscale-update/tailscale-update ]
check "no NAME.new is left in /bin" no_new

print "== real update, healthy"
: > "$T/calls"
run mksh "$S"
check "exit 0 (rc $rc)" [ "$rc" = 0 ]
check "the installed pair is the verified upstream pair" pair_is "$NEW"
check "the kept pair is the old one byte for byte" eval 'cmp -s "$OLD/tailscale" "$BK/tailscale" && cmp -s "$OLD/tailscaled" "$BK/tailscaled"'
check "the kept version is recorded" [ "$(cat "$BK/VERSION")" = "$oldv" ]
check "restarted once" [ "$(calls restart)" = 1 ]
check "the update is reported" out_has "updated Tailscale $oldv -> $newv"
check "the download is gone" [ ! -e /var/cache/jonerix-tailscale-update/tailscale-update ]
check "no NAME.new is left in /bin" no_new
check "no lock is left" [ ! -e /run/jonerix-tailscale-update.lock ]

print "== no update available"
: > "$T/calls"
run mksh "$S"
check "exit 0 (rc $rc)" [ "$rc" = 0 ]
check "says up to date" out_has "Tailscale $newv is up to date"
check "nothing changed" eval 'pair_is "$NEW" && [ "$(calls restart)" = 0 ]'

print "== the log"
sed 's/^/    | /' "$LOG"
print "real-updater tests: $checks checks, $failures failures"
[ "$failures" = 0 ]
