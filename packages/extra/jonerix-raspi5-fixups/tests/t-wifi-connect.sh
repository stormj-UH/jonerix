#!/bin/sh
# pi5-wifi-connect: exact SSID matching, passphrase never on a command
# line, config stays private. Every external command is a stub that logs
# its arguments; the "radio" is a directory.
. "$(dirname "$0")/lib.sh"
MK=${MKSH:-mksh}
R=$T/root
CONF=$R/etc/wpa_supplicant/wpa_supplicant-wlan0.conf
export ARGV_LOG=$T/argv.log STDIN_LOG=$T/stdin.log FAKE_UID=0
logargs='echo "$(basename "$0") $*" >> "$ARGV_LOG"'
for c in wpa_supplicant rc-service dhcpcd ip sleep stty; do
    stub $c <<S
$logargs
exit 0
S
done
# tripwires: were the script to hand the passphrase to an external printf
# or echo, it would show up in the log
for c in printf echo; do
    stub $c <<S
$logargs
exec /bin/$c "\$@"
S
done
stub id <<'S'
echo "$FAKE_UID"
S
stub wpa_cli <<'S'
echo "wpa_cli $*" >> "$ARGV_LOG"
case "$*" in
    *scan_results) printf 'bssid / frequency / signal level / flags / ssid\n'
        printf 'aa:bb:cc:dd:ee:01\t2437\t-40\t[WPA2-PSK-CCMP][ESS]\tCafe del Mar\n'
        printf 'aa:bb:cc:dd:ee:02\t5180\t-60\t[WPA2-PSK-CCMP][ESS]\tHome\n'
        printf 'aa:bb:cc:dd:ee:03\t5180\t-70\t[ESS]\t\n' ;;
    *status) echo wpa_state=COMPLETED ;;
    *ping) echo PONG ;;
esac
S
# Behaves like wpa_passphrase(8): passphrase from stdin when not given.
# It runs with the real PATH: where /bin/sh has no printf builtin (mksh),
# its own printf calls would otherwise trip the wire above.
stub wpa_passphrase <<'S'
PATH=$REAL_PATH
echo "wpa_passphrase $*" >> "$ARGV_LOG"
ssid=$1
if [ $# -ge 2 ]; then pass=$2; else echo "# reading passphrase from stdin"; IFS= read -r pass; fi
printf '%s\n' "$pass" >> "$STDIN_LOG"
[ ${#pass} -ge 8 ] && [ ${#pass} -le 63 ] || { echo "Passphrase must be 8..63 characters"; exit 1; }
printf 'network={\n\tssid="%s"\n\t#psk="%s"\n\tpsk=%s\n}\n' "$ssid" "$pass" "$(printf '%s%s' "$ssid" "$pass" | cksum | tr -d ' ')"
S
REAL_PATH=$PATH
PATH=$T/stub:$PATH
export PATH REAL_PATH
fresh() { rm -rf "$R"; mkdir -p "$R/sys/class/net/wlan0" "$R/etc"; : > "$ARGV_LOG"; : > "$STDIN_LOG"; }
wc_() { PI5_WIFI_ROOT=$R "$MK" "$PKG/bin/pi5-wifi-connect" "$@" >"$T/out" 2>"$T/err"; }
# the test's own printf must not trip the wire (no builtin under mksh)
add() { (PATH=$REAL_PATH; printf '%s\n' "$2") | wc_ "$1"; }
ssids() { sed -n 's/^[[:space:]]*ssid="\(.*\)"$/\1/p' "$CONF" | tr '\n' '|'; }
SECRET='correct horse battery staple'

# 1. add: block written, passphrase only on stdin, never in any argv, never on disk
fresh
add 'My Net (5G) [x].*' "$SECRET"; eq "add status" 0 $?
eq "ssid stored verbatim" 'My Net (5G) [x].*|' "$(ssids)"
eq "passphrase reached wpa_passphrase on stdin" "$SECRET" "$(cat "$STDIN_LOG")"
eq "wpa_passphrase got the SSID only" 'wpa_passphrase My Net (5G) [x].*' "$(grep '^wpa_passphrase' "$ARGV_LOG")"
check "passphrase in no command line" sh -c '! grep -qF "$1" "$2"' sh "$SECRET" "$ARGV_LOG"
check "passphrase not in the config" sh -c '! grep -rqF "$1" "$2"' sh "$SECRET" "$R/etc"
check "derived key stored" grep -q '^[[:space:]]*psk=[0-9]' "$CONF"
eq "config is private" "-rw-------" "$(ls -l "$CONF" | cut -c1-10)"
eq "no leftovers" "wpa_supplicant-wlan0.conf" "$(ls "$R/etc/wpa_supplicant")"
check "header kept" grep -q '^ctrl_interface=' "$CONF"
check "service started" grep -q '^rc-service wpa_supplicant_wlan0' "$ARGV_LOG"

# 2. exact matching: neighbours with similar names are different networks
for n in 'Home' 'Home2' 'My Home' 'Home.Net' 'HomeXNet' 'a+b' 'aab'; do add "$n" "password-$n"; done
eq "all networks present" 'My Net (5G) [x].*|Home|Home2|My Home|Home.Net|HomeXNet|a+b|aab|' "$(ssids)"
wc_ --remove Home; eq "remove Home status" 0 $?
eq "only Home removed" 'My Net (5G) [x].*|Home2|My Home|Home.Net|HomeXNet|a+b|aab|' "$(ssids)"
wc_ --remove Home.Net; eq "remove Home.Net status" 0 $?
eq "dot is not a wildcard" 'My Net (5G) [x].*|Home2|My Home|HomeXNet|a+b|aab|' "$(ssids)"
wc_ --remove 'a+b'
eq "plus is not a repetition" 'My Net (5G) [x].*|Home2|My Home|HomeXNet|aab|' "$(ssids)"
wc_ --remove 'My Home'
eq "names with spaces can be removed" 'My Net (5G) [x].*|Home2|HomeXNet|aab|' "$(ssids)"
wc_ --remove 'My Net (5G) [x].*'
eq "punctuation is literal" 'Home2|HomeXNet|aab|' "$(ssids)"
before=$(cksum < "$CONF")
wc_ --remove Home; eq "removing an unknown network fails" 1 $?
eq "and changes nothing" "$before" "$(cksum < "$CONF")"
eq "blocks stay well formed" "$(grep -c '^network={' "$CONF")" "$(grep -c '^}' "$CONF")"
eq "config still private" "-rw-------" "$(ls -l "$CONF" | cut -c1-10)"

# 3. adding a known network replaces its block, others untouched
k1=$(grep -A2 'ssid="Home2"' "$CONF" | grep psk=)
add 'Home2' 'a-new-password'; eq "re-add status" 0 $?
eq "no duplicate block" 1 "$(grep -c 'ssid="Home2"' "$CONF")"
check "key replaced" [ "$k1" != "$(grep -A2 'ssid="Home2"' "$CONF" | grep psk=)" ]
eq "other networks kept" 'HomeXNet|aab|Home2|' "$(ssids)"

# 4. --list shows names with spaces, configured and visible
wc_ --list; eq "--list status" 0 $?
check "configured network listed" grep -q '^  HomeXNet$' "$T/out"
check "visible network with spaces listed whole" grep -q '^  Cafe del Mar  (signal -40' "$T/out"
check "hidden network skipped" sh -c '! grep -q "ee:03" "$1"' sh "$T/out"

# 5. refusals leave the config alone
before=$(cksum < "$CONF")
no() { d=$1; shift; "$@"; rc=$?; eq "$d: status" 1 "$rc"; eq "$d: config unchanged" "$before" "$(cksum < "$CONF")"; }
no "short passphrase" add Net 1234567
no "long passphrase" add Net 1234567890123456789012345678901234567890123456789012345678901234
no "empty passphrase" add Net ''
no "33-byte SSID" add 123456789012345678901234567890123 password1
no "SSID with newline" add "$(printf 'Net"\n}\nnetwork={\nssid="evil')" password1
no "SSID with tab" add "$(printf 'a\tb')" password1
no "two SSIDs" wc_ Net Other
no "unknown option" wc_ --frobnicate
rmdir "$R/sys/class/net/wlan0"; no "no wlan0" add Net password1; mkdir "$R/sys/class/net/wlan0"
FAKE_UID=1000 no "not root" add Net password1
eq "still no leftovers" "wpa_supplicant-wlan0.conf" "$(ls "$R/etc/wpa_supplicant")"
rm "$T/stub/wpa_passphrase"
if command -v wpa_passphrase >/dev/null 2>&1; then ok; else no "no wpa_passphrase: no cleartext fallback" add Net password1; fi

# 6. the script has no awk and does not put $PSK on a command line
check "no awk" sh -c '! grep -v "^#" "$1" | grep -qw awk' sh "$PKG/bin/pi5-wifi-connect"
check "wpa_passphrase is called with the SSID only" sh -c '! grep -q "wpa_passphrase.*PSK" "$1"' sh "$PKG/bin/pi5-wifi-connect"
finish
