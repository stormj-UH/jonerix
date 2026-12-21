#!/bin/mksh
# The shipped examples and documentation agree with the script:
#   - the example OpenRC scripts parse; stopping tailscale-up runs no
#     tailscale command; tailscaled writes no module to a fixed /tmp name;
#   - every setting the script reads, with its default, is listed in the
#     example configuration and in the README table;
#   - the cron entry parses as snooze-crond reads it.
#
#   mksh tests/examples.sh        (from anywhere; the package build runs it)

set -u
cd "$(dirname "$0")/.." || exit 1
tmp=$(mktemp "${TMPDIR:-/tmp}/tsu-examples.XXXXXX") || exit 1
trap 'rm -f "$tmp"' EXIT
failures=0
checks=0
fail() { print -r -- "FAIL: $*"; failures=$((failures + 1)); }
check() { _d=$1; shift; checks=$((checks + 1)); "$@" || fail "$_d"; }

for f in examples/tailscaled examples/tailscale-up; do
    check "$f is an openrc-run script" [ "$(head -n 1 "$f")" = '#!/bin/openrc-run' ]
    check "$f parses" mksh -n "$f"
done

# Load tailscale-up as openrc-run does (it only defines functions) and
# call stop() with stub helpers.
stopdef=$(
    ebegin() { :; }
    eend() { return "${1:-0}"; }
    . ./examples/tailscale-up
    stop || exit 1
    typeset -f stop
)
check "tailscale-up's stop() succeeds" [ -n "$stopdef" ]
check "tailscale-up's stop() runs no tailscale command" sh -c '! printf "%s\n" "$1" | grep -q "/bin/tailscale"' sh "$stopdef"
check "tailscale-up still brings the tunnel up on start" grep -q '^    /bin/tailscale up 2>&1$' examples/tailscale-up
check "tailscaled unpacks no module to a fixed name in /tmp" sh -c '! grep -v "^[[:space:]]*#" examples/tailscaled | grep -q "/tmp/"'

# Settings: name and default from the script, e.g. bindir=${TSU_BINDIR:-/bin}
# (the test seams and internal paths are documented in the script only)
sed -n 's/^[a-z_]*=\${\(TSU_[A-Z_]*\):-\(.*\)}$/\1 \2/p' jonerix-tailscale-update |
    grep -v -E '^TSU_(CONF|LOCK|JPKG_LOCK|PROC|LOGGER|UPSTREAM|UPDATER|HEALTH) ' > "$tmp"
n=0
while read -r name def; do
    n=$((n + 1))
    case $def in *' '*) want="#$name=\"$def\"" ;; *) want="#$name=$def" ;; esac
    check "the example configuration lists $name with its default" grep -q -x -F -e "$want" examples/jonerix-tailscale-update.conf
    check "the README lists $name with its default" grep -q -F -e "| \`$name\` | \`$def\`" README.md
done < "$tmp"
check "eleven settings found in the script" [ "$n" = 11 ]
check "the example configuration parses" mksh -n examples/jonerix-tailscale-update.conf

check "the cron entry sets SNOOZE_ARGS and the --cron command" sh -c '
    . ./cron.d/jonerix-tailscale-update
    [ "$COMMAND" = "/bin/jonerix-tailscale-update --cron" ] && [ -n "$SNOOZE_ARGS" ] &&
    case $SNOOZE_ARGS in *"*/"*) exit 1 ;; esac'
if command -v snooze > /dev/null 2>&1; then
    check "snooze accepts the schedule" sh -c '. ./cron.d/jonerix-tailscale-update; set -f; snooze -n $SNOOZE_ARGS > /dev/null'
else
    print "SKIPPED: no snooze here"
fi

print "jonerix-tailscale-update example tests: $checks checks, $failures failures"
[ "$failures" = 0 ]
