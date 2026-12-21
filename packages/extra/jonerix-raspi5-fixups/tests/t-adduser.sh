#!/bin/sh
# adduser-safe / addgroup-safe: input validation, no partial writes, no
# duplicate ids. Works on a private etc/ through -R; chown is a stub.
. "$(dirname "$0")/lib.sh"
MK=${MKSH:-mksh}
R=$T/root
stub chown <<'S'
echo "chown $*" >> "$CHOWN_LOG"
S
export CHOWN_LOG=$T/chown.log
# Without a real flock (macOS), a stand-in that fails, as flock does,
# when the descriptor it is given is not open in its process.
if ! command -v flock >/dev/null 2>&1; then
    stub flock <<'S'
[ "$1" = -x ] && [ $# -eq 2 ] || exit 2
{ : >&"$2"; } 2>/dev/null || { echo "flock: bad fd $2" >&2; exit 1; }
S
fi
PATH=$T/stub:$PATH
export PATH
fresh() {
    rm -rf "$R"; mkdir -p "$R/etc" "$R/home"
    printf 'root:x:0:0:root:/root:/bin/mksh\nnobody:x:65534:65534:nobody:/:/bin/false\nalice:x:1000:1000:alice:/home/alice:/bin/mksh\n' > "$R/etc/passwd"
    printf 'root:*:0:0:99999:7:::\nalice:!:0:0:99999:7:::\n' > "$R/etc/shadow"
    printf 'root:x:0:\nwheel:x:10:alice\nalice:x:1000:\nmedia:x:1001:\nsys:x:999:\nnogroup:x:65534:\n' > "$R/etc/group"
    : > "$CHOWN_LOG"
}
state() { cat "$R/etc/passwd" "$R/etc/shadow" "$R/etc/group" | cksum; ls "$R/home"; }
au() { "$MK" "$PKG/bin/adduser-safe" -R "$R" "$@" >"$T/out" 2>"$T/err"; }
ag() { "$MK" "$PKG/bin/addgroup-safe" -R "$R" "$@" >"$T/out" 2>"$T/err"; }

# --- adduser-safe: refusals change nothing ---
fresh; before=$(state)
refuse() { # expected-status args...
    want=$1; shift
    au "$@"; rc=$?
    eq "adduser-safe $* status" "$want" "$rc"
    eq "adduser-safe $* writes nothing" "$before" "$(state)"
    check "adduser-safe $* says why" [ -s "$T/err" ]
}
refuse 2
refuse 2 -D bob
refuse 2 -S -G wheel bob
refuse 2 --system bob
refuse 2 bob 1500 extra
refuse 1 'bob:x:0:0::/root:/bin/sh'
refuse 1 'bo b'
refuse 1 '9bob'
refuse 1 'bob/../x'
refuse 1 "$(printf 'bob\nroot2:x:0:0::/:/bin/sh')"
refuse 1 abcdefghijklmnopqrstuvwxyzabcdefg
refuse 1 alice
refuse 1 bob 0
refuse 1 bob 999
refuse 1 bob 65534
refuse 1 bob 70000
refuse 1 bob 99999999999999999999
refuse 1 bob 1500x
refuse 1 bob '0:0:root:/root:/bin/sh'
refuse 1 bob -5
refuse 1 bob ''
refuse 1 bob 1000          # alice's uid
refuse 1 bob 1001          # free as a uid, but group media has that id
# -- is honoured: the name is then checked as a name
refuse 1 -- -bob
"$MK" "$PKG/bin/adduser-safe" --help >"$T/out" 2>&1; eq "--help status" 0 $?
check "--help prints usage" grep -q '^usage: adduser-safe' "$T/out"

# --- adduser-safe: creation ---
fresh
au bob; eq "create bob status" 0 $?
# 1000 is alice, 1001 is group media: the lowest free pair is 1002
eq "bob passwd line" "bob:x:1002:1002:bob:/home/bob:/bin/mksh" "$(grep '^bob:' "$R/etc/passwd")"
eq "bob shadow line (locked)" "bob:!:0:0:99999:7:::" "$(grep '^bob:' "$R/etc/shadow")"
eq "bob group line" "bob:x:1002:" "$(grep '^bob:' "$R/etc/group")"
check "home directory made" [ -d "$R/home/bob" ]
eq "home is private" "drwx------" "$(ls -ld "$R/home/bob" | cut -c1-10)"
eq "home handed over" "chown 1002:1002 $R/home/bob" "$(cat "$CHOWN_LOG")"
eq "old entries intact" 3 "$(grep -c -e '^root:x:0:0' -e '^alice:x:1000' -e '^nobody:x:65534' "$R/etc/passwd")"
eq "passwd grew by one line" 4 "$(wc -l < "$R/etc/passwd" | tr -d ' ')"
check "backup taken" grep -q '^alice:' "$R/etc/passwd.bak"
check "backup predates the change" sh -c '! grep -q "^bob:" "$1"' sh "$R/etc/passwd.bak"
au bob; eq "second bob refused" 1 $?
eq "still one bob" 1 "$(grep -c '^bob:' "$R/etc/passwd")"
au carol 2000; eq "explicit uid status" 0 $?
eq "carol line" "carol:x:2000:2000:carol:/home/carol:/bin/mksh" "$(grep '^carol:' "$R/etc/passwd")"
au dave 02001; eq "leading zero is decimal" "dave:x:2001:2001:dave:/home/dave:/bin/mksh" "$(grep '^dave:' "$R/etc/passwd")"
# existing group of the same name is joined, not duplicated
au media; eq "user for existing group status" 0 $?
eq "media uses the group's id" "media:x:1001:1001:media:/home/media:/bin/mksh" "$(grep '^media:' "$R/etc/passwd")"
eq "media group not duplicated" 1 "$(grep -c '^media:' "$R/etc/group")"
# a file without a final newline does not swallow the new entry
fresh; printf 'root:x:0:0:root:/root:/bin/mksh\nlast:x:1000:1000::/home/last:/bin/mksh' > "$R/etc/passwd"
printf 'root:x:0:\nlast:x:1000:' > "$R/etc/group"
au erin; eq "unterminated file status" 0 $?
eq "previous last line intact" "last:x:1000:1000::/home/last:/bin/mksh" "$(grep '^last:' "$R/etc/passwd")"
eq "new line separate" "erin:x:1001:1001:erin:/home/erin:/bin/mksh" "$(grep '^erin:' "$R/etc/passwd")"
eq "group lines separate" "last:x:1000: erin:x:1001: " "$(sed -n '2,3p' "$R/etc/group" | tr '\n' ' ')"
# damaged databases are left alone
fresh; : > "$R/etc/passwd"; au bob; eq "empty passwd refused" 1 $?
check "empty passwd stays empty" [ ! -s "$R/etc/passwd" ]
fresh; printf 'alice:x:1000:1000::/:/bin/sh\n' > "$R/etc/passwd"; au bob; eq "passwd without root refused" 1 $?
fresh; : > "$R/etc/group"; au bob; eq "empty group refused" 1 $?
eq "passwd untouched when group is bad" 3 "$(wc -l < "$R/etc/passwd" | tr -d ' ')"

# --- addgroup-safe ---
fresh; before=$(state)
grefuse() { want=$1; shift; ag "$@"; rc=$?
    eq "addgroup-safe $* status" "$want" "$rc"
    eq "addgroup-safe $* writes nothing" "$before" "$(state)"; }
grefuse 2
grefuse 2 -x staff
grefuse 2 -g
grefuse 2 alice wheel          # "add user to group" is not silently a new group
grefuse 2 staff 1500
grefuse 1 'st aff'
grefuse 1 '1500'
grefuse 1 'staff:x:0:root'
grefuse 1 -g 10 staff          # wheel has 10
grefuse 1 -g 1x staff
grefuse 1 -g 70000 staff
grefuse 1 -g 010 staff         # decimal 10, taken
ag wheel; eq "existing group is a quiet no-op" 0 $?
eq "no-op writes nothing" "$before" "$(state)"
ag staff; eq "regular group status" 0 $?
eq "regular group gets highest+1" "staff:x:1002:" "$(tail -n 1 "$R/etc/group")"
ag -S daemon2; eq "system group status" 0 $?
eq "system group scans down from 999" "daemon2:x:998:" "$(tail -n 1 "$R/etc/group")"
ag -S -g 150 svc; eq "explicit system gid" "svc:x:150:" "$(tail -n 1 "$R/etc/group")"
ag -g 3000 big; eq "explicit gid" "big:x:3000:" "$(tail -n 1 "$R/etc/group")"
ag next; eq "next regular gid follows the highest" "next:x:3001:" "$(tail -n 1 "$R/etc/group")"
eq "earlier groups intact" "root:x:0: wheel:x:10:alice " "$(sed -n '1,2p' "$R/etc/group" | tr '\n' ' ')"
check "group backup refreshed" grep -q '^big:' "$R/etc/group.bak"
fresh; printf 'root:x:0:\nlast:x:1000:' > "$R/etc/group"
ag tail1; eq "unterminated group file" "last:x:1000: tail1:x:1001: " "$(sed -n '2,3p' "$R/etc/group" | tr '\n' ' ')"
fresh; : > "$R/etc/group"; ag staff; eq "empty group file refused" 1 $?
check "empty group file stays empty" [ ! -s "$R/etc/group" ]
"$MK" "$PKG/bin/addgroup-safe" --help >"$T/out" 2>&1; eq "addgroup --help status" 0 $?

# neither script uses awk
check "no awk" sh -c '! grep -v "^#" "$1" "$2" | grep -qw awk' sh "$PKG/bin/adduser-safe" "$PKG/bin/addgroup-safe"
finish
