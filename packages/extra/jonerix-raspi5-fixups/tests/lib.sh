# Shared helpers for the package tests. POSIX sh; sourced by each t-*.sh.
# Every test works inside a throwaway directory with stub commands first on
# PATH and fake /proc, /sys and /run trees: nothing here touches the
# running system, loads a module, or talks to hardware.
set -u
PKG=${PKG:-$(cd "$(dirname "$0")/.." && pwd)}
T=${TEST_TMP:-$(mktemp -d "${TMPDIR:-/tmp}/raspi5-fixups-test.XXXXXX")}
mkdir -p "$T"
trap 'rm -rf "$T"' EXIT
pass=0
failn=0
ok() { pass=$((pass + 1)); }
fail() { failn=$((failn + 1)); echo "FAIL: $*" >&2; }
# check DESCRIPTION COMMAND... : passes when the command succeeds
check() { c_d=$1; shift; if "$@"; then ok; else fail "$c_d"; fi; }
# eq DESCRIPTION EXPECTED ACTUAL
eq() { if [ "$2" = "$3" ]; then ok; else fail "$1: expected [$2] got [$3]"; fi; }
finish() {
    echo "$(basename "$0"): $pass passed, $failn failed"
    [ "$failn" -eq 0 ]
}
# stub NAME: create an executable $T/stub/NAME from stdin
stub() {
    mkdir -p "$T/stub"
    { echo '#!/bin/sh'; cat; } > "$T/stub/$1"
    chmod 755 "$T/stub/$1"
}
