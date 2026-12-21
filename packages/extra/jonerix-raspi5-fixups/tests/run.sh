#!/bin/sh
# Run every test of jonerix-raspi5-fixups. Needs mksh, python3, xz and
# the usual toybox tools; uses only temporary directories.
d=$(cd "$(dirname "$0")" && pwd)
rc=0
for t in "$d"/t-*.sh; do
    sh "$t" || rc=1
done
for t in "$d"/t-*.py; do
    python3 -B "$t" || { rc=1; echo "FAILED: $(basename "$t")" >&2; }
done
if [ "$rc" -eq 0 ]; then echo "raspi5-fixups tests: all passed"; else echo "raspi5-fixups tests: FAILURES" >&2; fi
exit $rc
