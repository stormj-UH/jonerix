#!/bin/sh
# Every script parses; init scripts use openrc-run; no script needs awk;
# no kernel module is ever written to a fixed path in /tmp.
. "$(dirname "$0")/lib.sh"
MK=${MKSH:-mksh}
cd "$PKG" || exit 1
for f in bin/* init.d/*; do
    [ -f "$f" ] || continue
    first=$(head -n 1 "$f")
    case $first in
        '#!/bin/sh'|'#!/bin/mksh'|'#!/bin/openrc-run')
            check "$f parses" "$MK" -n "$f" ;;
        '#!/usr/bin/env python3')
            check "$f parses" python3 -B -c 'import ast,sys; ast.parse(open(sys.argv[1]).read())' "$f" ;;
        *) fail "$f: unexpected first line: $first" ;;
    esac
    case $f in
        init.d/*) eq "$f is an openrc-run script" '#!/bin/openrc-run' "$first" ;;
    esac
    check "$f does not call awk" sh -c '! grep -v "^[[:space:]]*#" "$1" | grep -Eq "(^|[^[:alnum:]_.-])awk[[:space:]]"' sh "$f"
    check "$f does not use xzcat" sh -c '! grep -v "^[[:space:]]*#" "$1" | grep -qw xzcat' sh "$f"
    check "$f writes no module to /tmp" sh -c '! grep -v "^[[:space:]]*#" "$1" | grep -Eq "/tmp/[^ ]*\.ko"' sh "$f"
done
for f in cron.d/*; do
    check "$f names a command" grep -q '^COMMAND="/bin/' "$f"
    check "$f has a schedule" grep -q '^SNOOZE_ARGS=' "$f"
done
# what the scripts call must be declared: snooze for the cron dispatcher, xz for .ko.xz
runtime=$(grep '^runtime = ' recipe.toml)
for dep in snooze jonerix-logrotate xz python3 mksh toybox openrc shadow; do
    case $runtime in *"\"$dep\""*) ok ;; *) fail "runtime dependency $dep not declared" ;; esac
done
finish
