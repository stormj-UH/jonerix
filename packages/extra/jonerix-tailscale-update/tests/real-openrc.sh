#!/bin/mksh
# The example OpenRC services and the default restart command, with the
# real tailscaled and no network.
#
#   mksh tests/real-openrc.sh SCRIPT OLD-DIR NEW-DIR EXAMPLES-DIR
#
# Run as root in a throwaway container or root with OpenRC installed and
# no network (never on a host that runs Tailscale: /bin/tailscale,
# /bin/tailscaled, /etc/init.d/tailscaled, /etc/init.d/tailscale-up and
# /etc/default/tailscaled are overwritten).  The example tailscaled
# service is started with FLAGS=--tun=userspace-networking and is never
# logged in.  Its stop_post runs `tailscaled --cleanup`, so use a private
# network namespace without the privileges to change the host's routes
# or firewall (a plain docker container does).  The updater and the
# upstream query are stubs; the restart is the script's default,
# `rc-service --nodeps tailscaled restart`.

set -u
S=${1:?usage: real-openrc.sh SCRIPT OLD-DIR NEW-DIR EXAMPLES-DIR}
OLD=${2:?}
NEW=${3:?}
EX=${4:?}
T=$(mktemp -d /tmp/tsu-real-openrc.XXXXXX) || exit 1
SOCK=/run/tailscale/tailscaled.sock
LOG=/var/log/jonerix-tailscale-update.log
BK=/var/backups/jonerix-tailscale-update
failures=0
checks=0
fail() { print -r -- "FAIL: $*"; failures=$((failures + 1)); }
check() { _d=$1; shift; checks=$((checks + 1)); "$@" || fail "$_d"; }
out_has() { grep -q -F -e "$1" "$T/out"; }
pair_is() { cmp -s "$1/tailscale" /bin/tailscale && cmp -s "$1/tailscaled" /bin/tailscaled; }
install_pair() { # DIR
    for b in tailscale tailscaled; do
        cp -p "$1/$b" "/bin/.$b.test" && mv -f "/bin/.$b.test" "/bin/$b"
    done
}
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
    env TSU_UPSTREAM="echo $newv" TSU_HEALTH_TIMEOUT="$1" TSU_UPDATER="$2" \
        mksh "$S" > "$T/out" 2>&1
    rc=$?
    sed 's/^/    | /' "$T/out"
}

oldv=$("$OLD/tailscale" version | head -n 1)
newv=$("$NEW/tailscale" version | head -n 1)
print "real-openrc: old $oldv, new $newv"

# A new tailscaled that reports its version but never starts.
mkdir -p "$T/broken"
cp -p "$NEW/tailscale" "$T/broken/tailscale"
printf '%s\n' '#!/bin/mksh' \
    "case \$1 in --version) print $newv ;; *) print -u2 'broken build'; exit 1 ;; esac" \
    > "$T/broken/tailscaled"
chmod 755 "$T/broken/tailscaled"
for d in new broken; do
    case $d in new) src=$NEW ;; *) src=$T/broken ;; esac
    printf '%s\n' '#!/bin/mksh' \
        "for b in tailscale tailscaled; do cp -p \"$src/\$b\" \"/bin/.\$b.n\" && mv -f \"/bin/.\$b.n\" \"/bin/\$b\" || exit 1; done" \
        > "$T/install-$d"
    chmod 755 "$T/install-$d"
done

mkdir -p "${LOG%/*}"
install_pair "$OLD"
install -m 755 "$EX/tailscaled" /etc/init.d/tailscaled
install -m 755 "$EX/tailscale-up" /etc/init.d/tailscale-up
mkdir -p /etc/default
print 'FLAGS="--tun=userspace-networking"' > /etc/default/tailscaled
# OpenRC did not boot this system: give it its state directories.
mkdir -p /run/openrc
for d in starting started stopping inactive wasinactive failed hotplugged daemons options exclusive scheduled tmp; do
    mkdir -p "/run/openrc/$d"
done
[ -e /run/openrc/softlevel ] || : > /run/openrc/softlevel
trap 'rc-service --nodeps tailscaled stop > /dev/null 2>&1; rm -rf "$T"' EXIT
rm -rf "$BK"
: > "$LOG"

rc-service --nodeps tailscaled start
check "the example tailscaled service starts" wait_state NeedsLogin
check "it runs $oldv" [ "$(daemon_version)" = "$oldv" ]
pid0=$(cat /run/tailscaled.pid 2> /dev/null)

print "== update applied and healthy, default restart command"
run 60 "$T/install-new"
check "exit 0 (rc $rc)" [ "$rc" = 0 ]
check "restarted with rc-service --nodeps" out_has "restarting tailscaled: rc-service --nodeps tailscaled restart"
check "a new daemon process" [ "$(cat /run/tailscaled.pid 2> /dev/null)" != "$pid0" ]
check "it runs $newv" [ "$(daemon_version)" = "$newv" ]
check "in its old state" [ "$(state)" = NeedsLogin ]
check "the old pair is kept byte for byte" eval 'cmp -s "$OLD/tailscale" "$BK/tailscale" && cmp -s "$OLD/tailscaled" "$BK/tailscaled"'
check "OpenRC sees the service started" rc-service --nodeps tailscaled status

print "== the new daemon does not start: rollback through OpenRC"
install_pair "$OLD"
rc-service --nodeps tailscaled restart > /dev/null 2>&1
check "back on $oldv for the next case" eval 'wait_state NeedsLogin && [ "$(daemon_version)" = "$oldv" ]'
run 15 "$T/install-broken"
check "exit 1 (rc $rc)" [ "$rc" = 1 ]
check "the old pair is back byte for byte" pair_is "$OLD"
check "the daemon answers again with $oldv" [ "$(daemon_version)" = "$oldv" ]
check "in its old state" [ "$(state)" = NeedsLogin ]
check "the rollback is reported" out_has "rolled back to Tailscale $oldv, tailscaled healthy again"

print "== the example tailscale-up: stop runs no tailscale command"
mv /bin/tailscale "$T/real-cli"
printf '%s\n' '#!/bin/mksh' "print -r -- \"\$*\" >> $T/cli-calls" > /bin/tailscale
chmod 755 /bin/tailscale
# Marked started by hand: starting it would run `tailscale up`.
ln -sf /etc/init.d/tailscale-up /run/openrc/started/tailscale-up
rc-service --nodeps tailscale-up stop
check "stop succeeds" [ "$?" = 0 ]
check "and runs no tailscale command" [ ! -s "$T/cli-calls" ]
mv -f "$T/real-cli" /bin/tailscale

rc-service --nodeps tailscaled stop
check "the example tailscaled service stops" [ "$?" = 0 ]
print "== the log"
sed 's/^/    | /' "$LOG"
print "real-openrc tests: $checks checks, $failures failures"
[ "$failures" = 0 ]
