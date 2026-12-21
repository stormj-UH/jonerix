#!/bin/mksh
# Tests for jonerix-logrotate; the package build runs them.
#
#   mksh tests/run.sh PATH-TO-jonerix-logrotate
#
# Everything happens in a scratch directory; the real /var/log, /run and
# /etc/jonerix-logrotate.conf are never used.  Rotation needs a root-owned
# directory, so most checks need root; without root they are reported as
# SKIPPED.  A full disk is simulated with /dev/full through the
# configuration file, which the script sources as shell.

set -u
LR=${1:?usage: run.sh PATH-TO-jonerix-logrotate}
case "$LR" in /*) ;; *) LR=$PWD/$LR ;; esac
T=$(mktemp -d "${TMPDIR:-/tmp}/lrtest.XXXXXX") || exit 1
trap 'rm -rf "$T"' EXIT
chmod 755 "$T"
D=$T/d
failures=0
checks=0

fail() { echo "FAIL: $*"; failures=$((failures + 1)); }
ok() { checks=$((checks + 1)); }
check() { # description, command...
    _d=$1; shift
    if "$@"; then ok; else fail "$_d"; fi
}

# Run the script under test with a private lock, configuration and glob.
lr() {
    LOGROTATE_CONF=$T/conf LOGROTATE_LOCK=$T/lock LOGROTATE_FILES="$D/*.log" \
        LOGROTATE_MAX_KB=${MAX_KB:-1} LOGROTATE_KEEP=${KEEP:-2} mksh "$LR" "$@" > "$T/out" 2>&1
    rc=$?
}
out_has() { grep -q -F -e "$1" "$T/out"; }
size() { stat -c %s "$1"; }
bytes() { # N: the first N bytes of a run of numbered 8-byte lines
    _i=0
    while [ $((_i * 8)) -lt "$1" ]; do
        printf '%07d\n' $_i
        _i=$((_i + 1))
    done | head -c "$1"
}
fresh() { rm -rf "$D" "$T/conf" "$T/lock"; mkdir "$D"; chmod 755 "$D"; }
have_gzip=0
command -v gzip > /dev/null 2>&1 && have_gzip=1
# Contents of generation N of FILE, compressed or not.
gen() {
    if [ "$have_gzip" = 1 ]; then gzip -dc "$1.$2.gz"; else cat "$1.$2"; fi
}
gen_file() { if [ "$have_gzip" = 1 ]; then echo "$1.$2.gz"; else echo "$1.$2"; fi; }

# --- configuration errors: no root needed --------------------------------
fresh
MAX_KB=x lr; check "LOGROTATE_MAX_KB=x is refused (rc $rc)" [ "$rc" = 2 ]
KEEP=0 lr; check "LOGROTATE_KEEP=0 is refused (rc $rc)" [ "$rc" = 2 ]
lr -z; check "an unknown option is refused (rc $rc)" [ "$rc" = 2 ]

# --- the configuration is shell code: read only if nobody else wrote it ----
# lr sets a 1 KiB cap, so a.log would be rotated if the run went on.
untrusted_conf() { # description, expected reason
    lr
    check "$1: the run stops (rc $rc)" [ "$rc" = 2 ]
    check "$1: it says why" out_has "not reading $T/conf: $2"
    check "$1: nothing is rotated" [ "$(size "$D/a.log")" = 3000 ]
    rm -f "$T/conf"
}
fresh
bytes 3000 > "$D/a.log"
echo 'LOGROTATE_MAX_KB=1' > "$T/conf"; chmod 646 "$T/conf"
untrusted_conf "a world-writable configuration" "it is writable by group or other"
echo 'LOGROTATE_MAX_KB=1' > "$T/conf"; chmod 664 "$T/conf"
untrusted_conf "a group-writable configuration" "it is writable by group or other"
echo 'LOGROTATE_MAX_KB=1' > "$T/elsewhere"; ln -s "$T/elsewhere" "$T/conf"
untrusted_conf "a symlinked configuration" "it is a symlink"
mkdir "$T/conf"
lr; check "a directory as configuration is refused (rc $rc)" [ "$rc" = 2 ]
check "  and it says why" out_has "not reading $T/conf: it is not a regular file"
rmdir "$T/conf"
echo 'LOGROTATE_MAX_KB=1' > "$T/conf"; chmod 777 "$T"
untrusted_conf "a configuration in a world-writable directory" "its directory $T is writable by group or other"
chmod 755 "$T"

if [ "$(id -u)" != 0 ]; then
    echo "SKIPPED: the rotation tests need root (rotation only happens in root-owned directories)"
    echo "jonerix-logrotate tests: $checks checks, $failures failures"
    [ "$failures" = 0 ]
    exit
fi

# A configuration owned by another user.
fresh
bytes 3000 > "$D/a.log"
echo 'LOGROTATE_MAX_KB=1' > "$T/conf"; chown 4321 "$T/conf"
untrusted_conf "a configuration owned by uid 4321" "it is owned by uid 4321"
# A root-owned 0644 one is read: its 2 KiB cap (the default is 10 MiB)
# rotates the 3000-byte log.
chown 0 "$T/conf"; chmod 644 "$T/conf"; echo 'LOGROTATE_MAX_KB=2' > "$T/conf"
LOGROTATE_CONF=$T/conf LOGROTATE_LOCK=$T/lock LOGROTATE_FILES="$D/*.log" mksh "$LR" > "$T/out" 2>&1
rc=$?
check "a root-owned 0644 configuration is read (rc $rc)" [ "$rc" = 0 ]
check "  and its cap applies" [ "$(size "$D/a.log")" = 0 ]
check "  and it is reported" out_has "rotated $D/a.log (3000 bytes)"
rm -f "$T/conf"

# --- the size cap ----------------------------------------------------------
fresh
bytes 1023 > "$D/below.log"
bytes 1024 > "$D/at.log"
lr -v
check "a run with nothing wrong exits 0 (rc $rc)" [ "$rc" = 0 ]
check "a file below the cap is kept" [ "$(size "$D/below.log")" = 1023 ]
check "-v reports the kept file" out_has "keep $D/below.log (1023 bytes < 1024)"
check "a file at the cap is truncated" [ "$(size "$D/at.log")" = 0 ]
check "its copy holds the whole file" [ "$(gen "$D/at.log" 1 | cksum)" = "$(bytes 1024 | cksum)" ]
check "the rotation is reported" out_has "rotated $D/at.log (1024 bytes)"
check "no uncompressed copy is left when gzip exists" [ "$have_gzip" = 0 -o ! -e "$D/at.log.1" ]
check "the lock is released" [ ! -e "$T/lock" ]

# --- generations -------------------------------------------------------------
fresh
for round in 1 2 3; do
    printf 'round %s\n' $round > "$D/g.log"
    bytes 1100 >> "$D/g.log"
    lr
done
check "generation 1 holds round 3" [ "$(gen "$D/g.log" 1 | head -n 1)" = "round 3" ]
check "generation 2 holds round 2" [ "$(gen "$D/g.log" 2 | head -n 1)" = "round 2" ]
check "only LOGROTATE_KEEP generations are kept" [ ! -e "$D/g.log.3.gz" -a ! -e "$D/g.log.3" ]

# --- a runaway log: only the last 2 x cap is copied ------------------------
fresh
bytes 5000 > "$D/big.log"
lr
check "the copy of a large file is its last 2048 bytes" [ "$(gen "$D/big.log" 1 | cksum)" = "$(bytes 5000 | tail -c 2048 | cksum)" ]
check "the large file is truncated" [ "$(size "$D/big.log")" = 0 ]
check "the partial copy is reported" out_has "kept the last 2048"

# --- owner and mode are kept -------------------------------------------------
fresh
bytes 1500 > "$D/svc.log"
chown 4321:8765 "$D/svc.log"
chmod 604 "$D/svc.log"
bytes 1500 > "$D/private.log"
chown 4321:8765 "$D/private.log"
chmod 600 "$D/private.log"
lr
f=$(gen_file "$D/svc.log" 1)
check "the copy keeps the owner and group" [ "$(stat -c %u:%g "$f")" = 4321:8765 ]
check "the copy keeps the mode" [ "$(stat -c %a "$f")" = 604 ]
check "the log keeps its owner and mode" [ "$(stat -c %u:%g:%a "$D/svc.log")" = 4321:8765:604 ]
f=$(gen_file "$D/private.log" 1)
check "an owner-only log gets an owner-only copy" [ "$(stat -c %u:%g:%a "$f")" = 4321:8765:600 ]
bytes 1500 > "$D/svc.log"
lr
f=$(gen_file "$D/svc.log" 2)
check "an older generation keeps them too" [ "$(stat -c %u:%g:%a "$f" 2>/dev/null)" = 4321:8765:604 ]

# --- what is never touched ---------------------------------------------------
fresh
bytes 2000 > "$T/target"
ln -s "$T/target" "$D/link.log"
bytes 2000 > "$D/hard.log"
ln "$D/hard.log" "$T/hard-other-name"
lr -v
check "a symlink is skipped" out_has "skip $D/link.log: symlink"
check "its target is untouched" [ "$(size "$T/target")" = 2000 ]
check "a file with two links is skipped" out_has "skip $D/hard.log: 2 hard links"
check "it is untouched" [ "$(size "$D/hard.log")" = 2000 ]
fresh
bytes 2000 > "$D/a.log"
chmod 775 "$D"
lr
check "a group-writable directory is skipped" out_has "skip $D/a.log: $D is not root-owned or is group/other-writable"
check "its log is untouched" [ "$(size "$D/a.log")" = 2000 ]
chmod 755 "$D"
chown 4321 "$D"
lr
check "a directory owned by another user is skipped" out_has "is not root-owned"
chown 0 "$D"

# --- dry run -----------------------------------------------------------------
fresh
bytes 2000 > "$D/a.log"
lr -n
check "-n says what it would do" out_has "would rotate $D/a.log (2000 bytes)"
check "-n changes nothing" [ "$(size "$D/a.log")" = 2000 -a ! -e "$D/a.log.1" -a ! -e "$D/a.log.1.gz" ]

# --- the lock ----------------------------------------------------------------
fresh
bytes 2000 > "$D/a.log"
mkdir "$T/lock"; echo $$ > "$T/lock/pid"
lr
check "a live holder's lock stops the run" out_has "another run (pid $$) holds $T/lock"
check "the log is untouched then" [ "$(size "$D/a.log")" = 2000 ]
echo 2147483646 > "$T/lock/pid"
lr
check "a dead holder's lock is taken over" [ "$(size "$D/a.log")" = 0 -a ! -e "$T/lock" ]

# --- a writer with O_APPEND keeps writing at the new end ----------------------
fresh
exec 3>> "$D/w.log"
bytes 2000 >&3
lr
echo after >&3
exec 3>&-
check "after truncation an appending writer leaves no hole" [ "$(cat "$D/w.log")" = after ]

# --- no room for the copy ----------------------------------------------------
fresh
bytes 1500 > "$D/full.log"
bytes 1200 > "$D/old.log"
lr
bytes 1500 > "$D/full.log"
cat > "$T/conf" <<'CONF'
# The copy runs into a full disk: writes to /dev/full fail with ENOSPC.
cat() { command cat "$@" > /dev/full; }
CONF
if [ -c /dev/full ]; then
    lr
    check "a full disk makes the run fail (rc $rc)" [ "$rc" = 1 ]
    check "the log is truncated anyway" [ "$(size "$D/full.log")" = 0 ]
    check "the log says so" out_has "no room for a copy of $D/full.log"
    check "the log names the cause" out_has "No space left on device"
    check "no partial copy is left" [ ! -e "$D/full.log.1" ]
    check "the previous generation survives" [ -e "$(gen_file "$D/full.log" 2)" ]
    # The same for a log so large that only its tail is copied.
    bytes 5000 > "$D/full.log"
    lr
    check "a full disk makes the run fail for a large log too (rc $rc)" [ "$rc" = 1 ]
    check "the large log is truncated anyway" [ "$(size "$D/full.log")" = 0 ]
    check "the log says so for the large log" out_has "no room for a copy of $D/full.log"
    check "no partial copy of the large log is left" [ ! -e "$D/full.log.1" ]
else
    echo "SKIPPED: no /dev/full to simulate a full disk"
fi
# Any other copy failure leaves the log alone.
bytes 1500 > "$D/full.log"
cat > "$T/conf" <<'CONF'
cat() { echo "cat: read error: Input/output error" >&2; return 1; }
CONF
lr
check "another copy failure makes the run fail (rc $rc)" [ "$rc" = 1 ]
check "the log is not truncated then" [ "$(size "$D/full.log")" = 1500 ]
check "the failure is reported" out_has "cannot copy $D/full.log: cat: read error: Input/output error"

echo "jonerix-logrotate tests: $checks checks, $failures failures"
[ "$failures" = 0 ]
