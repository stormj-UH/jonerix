#!/bin/mksh
# Tests for jonerix-tailscale-update with a stub Tailscale (tests/stubs.sh);
# the package build runs them.
#
#   mksh tests/run.sh PATH-TO-jonerix-tailscale-update
#
# Everything happens in a scratch directory: the stub CLI and daemon, the
# restart seam and the logger stand in for the real ones, and no path
# outside the scratch directory is written.  Root is not needed.  When
# TSU_TEST_SMALLFS names an empty directory on a small filesystem (a
# tmpfs of a few hundred KiB), the free-space check is also run against
# it for real.

set -u
S=${1:?usage: run.sh PATH-TO-jonerix-tailscale-update}
case $S in /*) ;; *) S=$PWD/$S ;; esac
HERE=$(cd "$(dirname "$0")" && pwd)
. "$HERE/stubs.sh"
T=$(mktemp -d "${TMPDIR:-/tmp}/tsutest.XXXXXX") || exit 1
trap 'rm -rf "$T"' EXIT
W=$T/w
B=$T/var/backups/tsu
failures=0
checks=0

fail() { print -r -- "FAIL: $*"; failures=$((failures + 1)); }
check() { # description, command...
    _d=$1
    shift
    checks=$((checks + 1))
    "$@" || fail "$_d"
}
out_has() { grep -q -F -e "$1" "$T/out"; }
log_has() { grep -q -F -e "$1" "$T/log" 2> /dev/null; }
syslog_has() { grep -q -F -e "$1" "$W/syslog" 2> /dev/null; }
same() { cmp -s "$1" "$2"; }
pair_is() { # DIR: the installed pair is byte for byte the one in DIR
    cmp -s "$1/tailscale" "$W/bin/tailscale" && cmp -s "$1/tailscaled" "$W/bin/tailscaled"
}
calls() { grep -c -x -e "$1" "$W/calls" 2> /dev/null; }
cli_updates() { grep -c ' update --yes$' "$W/cli-calls" 2> /dev/null; }
daemon_runs() { [ -e "$W/daemon/up" ] && [ "$(cat "$W/daemon/version")" = "$1" ]; }
only_pair() { [ -z "$(ls -A "$W/bin" | grep -v -x -e tailscale -e tailscaled)" ]; }

# A fresh world: 1.96.4 installed and Running, 1.106.6 upstream.
fresh() {
    [ -f "$W/cli-calls" ] && cat "$W/cli-calls" >> "$T/all-cli-calls"
    rm -rf "$W" "$T/var" "$T/run" "$T/log" "$T/conf" "$T/jpkg.lock" "$T/proc"
    mkdir -p "$W/daemon" "$T/run" "$T/proc"
    mkpair "$W/bin" 1.96.4
    mkpair "$W/new" 1.106.6
    mkdir -p "$W/orig"
    cp -p "$W/bin/tailscale" "$W/bin/tailscaled" "$W/orig/"
    print 1.106.6 > "$W/upstream"
    print Running > "$W/daemon/state"
    print nodekey:0123abcd > "$W/daemon/key"
    print 1.96.4 > "$W/daemon/version"
    : > "$W/daemon/up"
    : > "$W/calls"
    : > "$W/cli-calls"
    mkrestart "$W/restart"
    mkhealth "$W/health"
    mklogger "$W/logger"
}

# Run the script under test against the world; $rc is its exit status.
tsu() {
    env TSU_TEST_WORLD="$W" TSU_CONF="$T/conf" TSU_BINDIR="$W/bin" \
        TSU_SOCKET="$W/sock" TSU_BACKUP="$B" TSU_CACHE="$T/var/cache/tsu" \
        TSU_LOG="$T/log" TSU_LOCK="$T/run/tsu.lock" TSU_JPKG_LOCK="$T/jpkg.lock" \
        TSU_PROC="$T/proc" TSU_RESTART="$W/restart" TSU_LOGGER="$W/logger" \
        TSU_HEALTH_TIMEOUT="${HT:-2}" TSU_UPDATE_TIMEOUT="${UT:-20}" \
        TSU_RESERVE_KB="${RES:-0}" TSU_HEALTH="${HEALTH:-}" \
        mksh "$S" "$@" > "$T/out" 2>&1
    rc=$?
}
nothing_changed() { # the pair, the daemon and the backup are untouched
    pair_is "$W/orig" && [ ! -e "$B" ] && [ "$(calls restart)" = 0 ] &&
        [ "$(cli_updates)" = 0 ] && daemon_runs 1.96.4
}

# --- usage and configuration ---------------------------------------------------
fresh
tsu -h; check "-h exits 0 (rc $rc)" [ "$rc" = 0 ]
check "-h shows the usage" out_has "usage: jonerix-tailscale-update"
tsu -V; check "-V exits 0 (rc $rc)" [ "$rc" = 0 ]
check "-V prints the version" out_has "jonerix-tailscale-update 1.0.0"
tsu -x; check "an unknown option is refused (rc $rc)" [ "$rc" = 2 ]
UT=x tsu
check "a non-numeric TSU_UPDATE_TIMEOUT from the environment is refused (rc $rc)" [ "$rc" = 2 ]
print 'TSU_RESERVE_KB=1000000000' > "$T/conf"; chmod 644 "$T/conf"
tsu; check "a TSU_RESERVE_KB of 10 digits is refused (rc $rc)" [ "$rc" = 2 ]
print 'TSU_HEALTH_TIMEOUT=0' > "$T/conf"; chmod 644 "$T/conf"
tsu; check "a zero timeout is refused (rc $rc)" [ "$rc" = 2 ]
print 'TSU_ENABLE=maybe' > "$T/conf"
tsu; check "TSU_ENABLE=maybe is refused (rc $rc)" [ "$rc" = 2 ]
print 'TSU_BACKUP=/backup' > "$T/conf"
tsu; check "a top-level TSU_BACKUP is refused (rc $rc)" [ "$rc" = 2 ]
print 'TSU_BINDIR="/bin dir"' > "$T/conf"
tsu; check "a TSU_BINDIR with a blank is refused (rc $rc)" [ "$rc" = 2 ]
print 'TSU_BACKUP=/var/../etc' > "$T/conf"
tsu; check "a TSU_BACKUP with .. is refused (rc $rc)" [ "$rc" = 2 ]
print 'TSU_ENABLE=yes' > "$T/conf"; chmod 666 "$T/conf"
tsu; check "a world-writable configuration is not read (rc $rc)" [ "$rc" = 2 ]
check "and says why" out_has "not writable by group or other"
chmod 644 "$T/conf"; print 'if then' > "$T/conf"
tsu; check "a configuration with a syntax error is refused (rc $rc)" [ "$rc" = 2 ]
check "everything is still untouched" nothing_changed

# --- nothing to do -------------------------------------------------------------
fresh
rm "$W/bin/tailscaled"
tsu; check "binaries missing: exit 0 (rc $rc)" [ "$rc" = 0 ]
check "binaries missing: says so" out_has "not both installed"
check "binaries missing: the updater is not run" [ "$(cli_updates)" = 0 ]
rm "$W/bin/tailscale"
tsu; check "no binaries at all: exit 0 (rc $rc)" [ "$rc" = 0 ]

fresh
mv "$W/bin/tailscale" "$W/tailscale.real"; ln -s "$W/tailscale.real" "$W/bin/tailscale"
tsu; check "a symlinked binary is refused (rc $rc)" [ "$rc" = 2 ]

fresh
print 1.96.4 > "$W/upstream"
tsu; check "no update available: exit 0 (rc $rc)" [ "$rc" = 0 ]
check "no update available: says up to date" out_has "Tailscale 1.96.4 is up to date"
check "no update available: nothing changed" nothing_changed
check "no update available: the lock is released" [ ! -e "$T/run/tsu.lock" ]
print 1.94.2 > "$W/upstream"
tsu; check "an older upstream is never installed (rc $rc)" [ "$rc" = 0 ]
check "an older upstream: nothing changed" nothing_changed

fresh
: > "$W/upstream-fail"
tsu; check "upstream unreachable: exit 1 (rc $rc)" [ "$rc" = 1 ]
check "upstream unreachable: reported" out_has "cannot learn the newest Tailscale version"
check "upstream unreachable: the updater's message is logged" log_has "network is down"
check "upstream unreachable: nothing changed" nothing_changed

fresh
tsu -n; check "-n with an update available: exit 0 (rc $rc)" [ "$rc" = 0 ]
check "-n reports the update" out_has "update available: Tailscale 1.96.4 -> 1.106.6"
check "-n changes nothing" nothing_changed

fresh
rm "$W/daemon/up"
tsu; check "daemon not running: exit 0 (rc $rc)" [ "$rc" = 0 ]
check "daemon not running: says so" out_has "does not answer"
check "daemon not running: nothing changed" pair_is "$W/orig"
check "daemon not running: not started" eval '[ "$(calls restart)" = 0 ] && [ ! -e "$W/daemon/up" ]'

fresh
print Starting > "$W/daemon/state"
tsu; check "daemon starting: busy, exit 3 (rc $rc)" [ "$rc" = 3 ]
check "daemon starting: nothing changed" nothing_changed

fresh
print 1.94.2 > "$W/daemon/version"
tsu; check "daemon runs another version than the file: exit 1 (rc $rc)" [ "$rc" = 1 ]
check "and says what to do" out_has "rc-service --nodeps tailscaled restart"
check "nothing changed" eval '[ "$(cli_updates)" = 0 ] && pair_is "$W/orig"'

fresh
mkpair "$W/mixed" 1.106.6
cp "$W/mixed/tailscaled" "$W/bin/tailscaled"
tsu; check "tailscale and tailscaled disagree: exit 1 (rc $rc)" [ "$rc" = 1 ]
check "nothing run" eval '[ "$(cli_updates)" = 0 ] && [ "$(calls restart)" = 0 ]'

# --- disabled, busy --------------------------------------------------------------
fresh
print 'TSU_ENABLE=no' > "$T/conf"; chmod 644 "$T/conf"
tsu --cron; check "--cron with TSU_ENABLE=no: exit 0 (rc $rc)" [ "$rc" = 0 ]
check "--cron with TSU_ENABLE=no: logged" log_has "disabled (TSU_ENABLE=no)"
check "--cron with TSU_ENABLE=no: nothing changed" nothing_changed
check "--cron writes nothing to stdout" [ ! -s "$T/out" ]

fresh
mkdir "$T/run/tsu.lock"
mksh -c 'sleep 20; :' jonerix-tailscale-update &
holder=$!
print $holder > "$T/run/tsu.lock/pid"
tsu; check "lock held by a live run: busy, exit 3 (rc $rc)" [ "$rc" = 3 ]
check "lock held: says who" out_has "another run (pid $holder)"
check "lock held: nothing changed" nothing_changed
check "lock held: the holder's lock stays" [ "$(cat "$T/run/tsu.lock/pid")" = "$holder" ]
kill $holder 2> /dev/null; wait $holder 2> /dev/null
tsu; check "a lock left by a dead run is taken over (rc $rc)" [ "$rc" = 0 ]
check "the stale lock is reported" out_has "removing the stale lock"
check "the lock is released afterwards" [ ! -e "$T/run/tsu.lock" ]

fresh
mkdir "$T/run/tsu.lock"
sleep 20 &
other=$!
print $other > "$T/run/tsu.lock/pid"
print 1.96.4 > "$W/upstream"
tsu; check "a lock whose pid now belongs to another program is taken over (rc $rc)" [ "$rc" = 0 ]
kill $other 2> /dev/null; wait $other 2> /dev/null

fresh
sleep 20 &
jp=$!
print $jp > "$T/jpkg.lock"
tsu; check "jpkg holds its lock: busy, exit 3 (rc $rc)" [ "$rc" = 3 ]
check "jpkg holds its lock: says so" out_has "jpkg (pid $jp) holds"
check "jpkg holds its lock: nothing changed" nothing_changed
kill $jp 2> /dev/null; wait $jp 2> /dev/null
tsu; check "a jpkg lock file of a finished jpkg does not block (rc $rc)" [ "$rc" = 0 ]
fresh
mkdir -p "$T/proc/4242"; print jpkg > "$T/proc/4242/comm"
tsu; check "a running jpkg process: busy, exit 3 (rc $rc)" [ "$rc" = 3 ]
check "a running jpkg process: nothing changed" nothing_changed

# --- disk full ---------------------------------------------------------------------
fresh
RES=999999999 tsu
check "not enough free space: exit 1 (rc $rc)" [ "$rc" = 1 ]
check "not enough free space: says where" out_has "not enough free space"
check "not enough free space: nothing changed" nothing_changed
if [ -n "${TSU_TEST_SMALLFS:-}" ]; then
    fresh
    mkpair "$W/bin" 1.96.4 300
    cp -p "$W/bin/tailscale" "$W/bin/tailscaled" "$W/orig/"
    env TSU_TEST_WORLD="$W" TSU_CONF="$T/conf" TSU_BINDIR="$W/bin" \
        TSU_SOCKET="$W/sock" TSU_BACKUP="$TSU_TEST_SMALLFS/b/tsu" \
        TSU_CACHE="$T/var/cache/tsu" TSU_LOG="$T/log" TSU_LOCK="$T/run/tsu.lock" \
        TSU_JPKG_LOCK="$T/jpkg.lock" TSU_PROC="$T/proc" TSU_RESTART="$W/restart" \
        TSU_LOGGER="$W/logger" TSU_RESERVE_KB=0 mksh "$S" > "$T/out" 2>&1
    rc=$?
    check "a backup filesystem too small for the pair: exit 1 (rc $rc)" [ "$rc" = 1 ]
    check "it names that filesystem" out_has "$TSU_TEST_SMALLFS/b (needs"
    check "nothing was written there" eval '[ ! -e "$TSU_TEST_SMALLFS/b/tsu" ] && [ ! -e "$TSU_TEST_SMALLFS/b/tsu.new" ]'
    check "nothing changed" eval 'pair_is "$W/orig" && [ "$(cli_updates)" = 0 ]'
    rm -rf "$TSU_TEST_SMALLFS/b"
else
    print "SKIPPED: real small-filesystem check (set TSU_TEST_SMALLFS)"
fi
fresh
# A pair kept by an earlier update, and a directory where the new copy
# cannot be made (root writes anyway, so only without root).
mkdir -p "$B" && cp -p "$W/orig/tailscale" "$W/orig/tailscaled" "$B/" && print 1.90.0 > "$B/VERSION"
: > "$B.new"; chmod 555 "$T/var/backups" 2> /dev/null
if [ "$(id -u)" != 0 ]; then
    tsu; check "a backup that cannot be written: exit 1 (rc $rc)" [ "$rc" = 1 ]
    check "says so" out_has "cannot keep a copy"
    check "nothing changed" eval 'pair_is "$W/orig" && [ "$(cli_updates)" = 0 ]'
    check "the pair kept before is still there" eval '[ "$(cat "$B/VERSION")" = 1.90.0 ] && pair_is "$B"'
fi
chmod 755 "$T/var/backups"

# --- the log ---------------------------------------------------------------------------
fresh
env TSU_TEST_WORLD="$W" TSU_CONF="$T/conf" TSU_BINDIR="$W/bin" TSU_SOCKET="$W/sock" \
    TSU_LOG="$T/newdir/tsu.log" TSU_LOGGER="$W/logger" mksh "$S" -n > "$T/out" 2>&1
rc=$?
check "a missing log directory is created (rc $rc)" grep -q "update available" "$T/newdir/tsu.log"
check "without an error message" eval '[ "$(cat "$T/out")" = "jonerix-tailscale-update: update available: Tailscale 1.96.4 -> 1.106.6" ]'
env TSU_TEST_WORLD="$W" TSU_CONF="$T/conf" TSU_BINDIR="$W/bin" TSU_SOCKET="$W/sock" \
    TSU_LOG="$W/orig/tailscale/no.log" TSU_LOGGER="$W/logger" mksh "$S" --cron -n > "$T/out" 2>&1
rc=$?
check "--cron with a log that cannot be written: the messages go to standard output (rc $rc)" eval '[ "$(cat "$T/out")" = "jonerix-tailscale-update: update available: Tailscale 1.96.4 -> 1.106.6" ]'
rm -rf "$T/newdir"

# --- update applied and healthy -----------------------------------------------------
fresh
tsu; check "update applied and healthy: exit 0 (rc $rc)" [ "$rc" = 0 ]
check "the new pair is installed" pair_is "$W/new"
check "the old pair is kept byte for byte" eval 'same "$B/tailscale" "$W/orig/tailscale" && same "$B/tailscaled" "$W/orig/tailscaled"'
check "the kept pair keeps its mode" eval '[ -x "$B/tailscale" ] && [ -x "$B/tailscaled" ]'
check "the kept version is recorded" [ "$(cat "$B/VERSION")" = 1.96.4 ]
check "the daemon was restarted once" [ "$(calls restart)" = 1 ]
check "the daemon runs the new version" daemon_runs 1.106.6
check "the success is logged" log_has "NOTICE: updated Tailscale 1.96.4 -> 1.106.6"
check "and sent to syslog as daemon.notice" syslog_has "-p daemon.notice updated Tailscale 1.96.4 -> 1.106.6"
check "the updater ran once, with the cache as XDG_CACHE_HOME and HOME" eval '[ "$(cli_updates)" = 1 ] && [ "$(cat "$W/updater-env")" = "$T/var/cache/tsu $T/var/cache/tsu" ]'
check "the updater's download is removed" [ ! -e "$T/var/cache/tsu/tailscale-update" ]
check "no temporary copies are left" eval '[ ! -e "$B.new" ] && [ ! -e "$B.old" ] && [ -z "$(ls -A "$W/bin" | grep -v -x -e tailscale -e tailscaled)" ]'
check "the lock is released" [ ! -e "$T/run/tsu.lock" ]
# The next update replaces the kept pair with the one it replaces.
mkpair "$W/new" 1.108.0
print 1.108.0 > "$W/upstream"
tsu; check "a second update: exit 0 (rc $rc)" [ "$rc" = 0 ]
check "it keeps the 1.106.6 pair" eval '[ "$(cat "$B/VERSION")" = 1.106.6 ] && "$B/tailscaled" --version | grep -qx 1.106.6'
check "the daemon runs 1.108.0" daemon_runs 1.108.0

fresh
print Stopped > "$W/daemon/state"
tsu; check "a Stopped node is updated (rc $rc)" [ "$rc" = 0 ]
check "and stays Stopped" eval '[ "$(cat "$W/daemon/state")" = Stopped ] && daemon_runs 1.106.6'

fresh
print NeedsLogin > "$W/daemon/state"
print nodekey:fresh > "$W/override-key-1.106.6"
tsu; check "a NeedsLogin node is updated; its node key is not compared (rc $rc)" [ "$rc" = 0 ]

fresh
HEALTH="$W/health" tsu
check "the TSU_HEALTH seam is used for the probes (rc $rc)" eval '[ "$rc" = 0 ] && [ "$(calls health)" -ge 2 ]'

# --- update applied, daemon not healthy: rollback ------------------------------------
fresh
: > "$W/no-start-1.106.6"
tsu; check "daemon does not come back: exit 1 (rc $rc)" [ "$rc" = 1 ]
check "the old pair is back byte for byte" pair_is "$W/orig"
check "restarted twice (new, then old)" [ "$(calls restart)" = 2 ]
check "the daemon runs the old version again" daemon_runs 1.96.4
check "the rollback is logged as an error" log_has "rolled back to Tailscale 1.96.4, tailscaled healthy again"
check "and sent to syslog as daemon.err" syslog_has "-p daemon.err update to Tailscale 1.106.6 failed"
check "it says why" log_has "not answering on"
check "the kept pair stays" same "$B/tailscaled" "$W/orig/tailscaled"

fresh
print 4 > "$W/status-hang-1.106.6"
HT=1 tsu
check "the new daemon accepts but never answers: rolled back, exit 1 (rc $rc)" eval '[ "$rc" = 1 ] && pair_is "$W/orig" && daemon_runs 1.96.4'
secs() { # the log line matching $1: its time of day in seconds
    _t=$(grep -F -e "$1" "$T/log" | head -n 1)
    _t=${_t#*T}
    _t=${_t%%Z*}
    print $(( 10#${_t%%:*} * 3600 + 10#$(print -r -- "$_t" | cut -d: -f2) * 60 + 10#${_t##*:} ))
}
t0=$(secs "restarting tailscaled")
t1=$(secs "put Tailscale 1.96.4 back")
check "no probe runs past TSU_HEALTH_TIMEOUT (waited $((t1 - t0)) s for 1 s)" [ $((t1 - t0)) -le 2 ]

fresh
print Stopped > "$W/override-state-1.106.6"
tsu; check "Running before, Stopped after: rolled back, exit 1 (rc $rc)" [ "$rc" = 1 ]
check "the old pair is back" eval 'pair_is "$W/orig" && daemon_runs 1.96.4'

fresh
print nodekey:ffff0000 > "$W/override-key-1.106.6"
tsu; check "another node key after the update: rolled back, exit 1 (rc $rc)" [ "$rc" = 1 ]
check "the old pair is back" eval 'pair_is "$W/orig" && daemon_runs 1.96.4'

fresh
: > "$W/lose-state-1.106.6"
tsu; check "the new version loses the login: rollback cannot fix it, exit 4 (rc $rc)" [ "$rc" = 4 ]
check "the old pair is back all the same" pair_is "$W/orig"
check "it asks for an operator" log_has "needs an operator"

# --- the updater fails ---------------------------------------------------------------
fresh
print half > "$W/update-mode"
tsu; check "updater fails half-way: exit 1 (rc $rc)" [ "$rc" = 1 ]
check "the old pair is back byte for byte" pair_is "$W/orig"
check "the daemon, never restarted, is not restarted" eval '[ "$(calls restart)" = 0 ] && daemon_runs 1.96.4'
check "the updater's error is logged" log_has "unexpected EOF"
check "the outcome is logged" log_has "tailscaled was not restarted and is healthy"
check "the updater's partial tailscaled.new is removed" only_pair

fresh
print fail > "$W/update-mode"
tsu; check "updater fails without a change: exit 1 (rc $rc)" [ "$rc" = 1 ]
check "says the binaries were not changed" log_has "the binaries were not changed"
check "no restart" eval '[ "$(calls restart)" = 0 ] && pair_is "$W/orig"'

fresh
print same > "$W/update-mode"
tsu; check "updater exits 0 but changes nothing: exit 1 (rc $rc)" [ "$rc" = 1 ]
check "no restart" eval '[ "$(calls restart)" = 0 ] && pair_is "$W/orig"'

fresh
print hang > "$W/update-mode"
UT=2 tsu
check "updater hangs: stopped after TSU_UPDATE_TIMEOUT, exit 1 (rc $rc)" [ "$rc" = 1 ]
check "the old pair is back" eval 'pair_is "$W/orig" && [ "$(calls restart)" = 0 ]'
check "the timeout is reported" log_has "exited with status 124"
check "the updater's partial tailscaled.new is removed" only_pair

fresh
print half > "$W/update-mode"
print keep > "$W/bin/tailscaled.new"
tsu; check "a tailscaled.new from before the run: exit 1 (rc $rc)" [ "$rc" = 1 ]
check "a file this run did not create is left alone" [ -e "$W/bin/tailscaled.new" ]

fresh
print slow > "$W/update-mode"
env TSU_TEST_WORLD="$W" TSU_CONF="$T/conf" TSU_BINDIR="$W/bin" \
    TSU_SOCKET="$W/sock" TSU_BACKUP="$B" TSU_CACHE="$T/var/cache/tsu" \
    TSU_LOG="$T/log" TSU_LOCK="$T/run/tsu.lock" TSU_JPKG_LOCK="$T/jpkg.lock" \
    TSU_PROC="$T/proc" TSU_RESTART="$W/restart" TSU_LOGGER="$W/logger" \
    TSU_HEALTH_TIMEOUT=2 TSU_RESERVE_KB=0 mksh "$S" > "$T/out" 2>&1 &
pid=$!
i=0
while [ ! -e "$W/updater-started" ] && [ "$i" -lt 100 ]; do sleep 0.1; i=$((i + 1)); done
kill -TERM $pid
wait $pid
rc=$?
check "SIGTERM during the update: exit 1 (rc $rc)" [ "$rc" = 1 ]
check "the old pair is back byte for byte" pair_is "$W/orig"
check "the signal is logged" log_has "interrupted by a signal"
check "the daemon still runs the old version" daemon_runs 1.96.4

fresh
: > "$W/upstream-slow"
env TSU_TEST_WORLD="$W" TSU_CONF="$T/conf" TSU_BINDIR="$W/bin" \
    TSU_SOCKET="$W/sock" TSU_BACKUP="$B" TSU_CACHE="$T/var/cache/tsu" \
    TSU_LOG="$T/log" TSU_LOCK="$T/run/tsu.lock" TSU_JPKG_LOCK="$T/jpkg.lock" \
    TSU_PROC="$T/proc" TSU_RESTART="$W/restart" TSU_LOGGER="$W/logger" \
    TSU_RESERVE_KB=0 mksh "$S" > "$T/out" 2>&1 &
pid=$!
i=0
while [ ! -e "$W/upstream-started" ] && [ "$i" -lt 100 ]; do sleep 0.1; i=$((i + 1)); done
kill -TERM $pid
wait $pid
rc=$?
check "SIGTERM before anything changed: exit 1 (rc $rc)" [ "$rc" = 1 ]
check "nothing changed" nothing_changed
check "no temporary directory is left" [ -z "$(ls -d "${TMPDIR:-/tmp}"/jonerix-tailscale-update.* 2> /dev/null)" ]

# --- the daily run ---------------------------------------------------------------------
fresh
read -r st < /proc/$$/stat && set -- ${st##*") "} && mysid=$4
tsu --cron
check "--cron updates (rc $rc)" eval '[ "$rc" = 0 ] && pair_is "$W/new"'
check "--cron writes to the log only" eval '[ ! -s "$T/out" ] && log_has "updated Tailscale 1.96.4 -> 1.106.6"'
if command -v setsid > /dev/null 2>&1; then
    check "--cron runs in a session of its own" eval '[ -s "$W/updater-sid" ] && [ "$(cat "$W/updater-sid")" != "$mysid" ]'
else
    print "SKIPPED: no setsid here"
fi

# --- never up, down, login or logout; no firewall, no state directory -----------------
check "the script runs no firewall tool and names no state directory" sh -c '! grep -v "^[[:space:]]*#" "$1" | grep -n -E "iptables|nft|ip6tables|/var/lib/tailscale|statedir|--state"' sh "$S"
cat "$W/cli-calls" >> "$T/all-cli-calls"
check "the CLI was asked for updates at all" grep -q ' update --yes$' "$T/all-cli-calls"
check "the CLI was never asked to go up, down, log in or out" sh -c '! grep -E " (up|down|login|logout)( |$)" "$1"' sh "$T/all-cli-calls"

print "jonerix-tailscale-update tests: $checks checks, $failures failures"
[ "$failures" = 0 ]
