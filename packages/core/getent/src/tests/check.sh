#!/bin/sh
# Copyright (c) 2026 Jon-Erik G. Storm, Inc., a California Corporation,
# doing business as LAVA GOAT SOFTWARE. All rights reserved.
# SPDX-License-Identifier: MIT
#
# Tests for getent.
#
#   check.sh GETENT
#       Read-only checks against the databases of the running system.
#       Safe anywhere; the package build runs them.
#
#   check.sh GETENT --scratch-root FAKEDNS
#       Everything above, then checks that need known file contents and a
#       DNS server under test control.  THIS OVERWRITES /etc/hosts,
#       /etc/services and /etc/resolv.conf and appends to /etc/passwd and
#       /etc/group: run it as root inside a throwaway root or container
#       with a private network namespace, never on a real system.
#       FAKEDNS is the program built from fakedns.c.

G=$1
[ -x "$G" ] || { echo "usage: check.sh GETENT [--scratch-root FAKEDNS]" >&2; exit 2; }
T=${TMPDIR:-/tmp}/getent-check.$$
mkdir -p "$T" || exit 2
trap 'rm -rf "$T"; [ -z "$dnspid" ] || kill "$dnspid" 2>/dev/null' EXIT
dnspid=
fails=0
count=0

# run ARGS...: stdout to $T/out, stderr to $T/err, status to $rc.
run() {
    "$G" "$@" >"$T/out" 2>"$T/err"
    rc=$?
}

ok() {
    count=$((count + 1))
}

fail() {
    fails=$((fails + 1))
    count=$((count + 1))
    echo "FAIL: $*"
    sed 's/^/    stdout: /' "$T/out"
    sed 's/^/    stderr: /' "$T/err"
}

# expect STATUS 'EXACT STDOUT' ARGS...
expect() {
    want_rc=$1 want_out=$2
    shift 2
    run "$@"
    if [ "$rc" -eq "$want_rc" ] && [ "$(cat "$T/out")" = "$want_out" ]; then
        ok
    else
        fail "getent $* (status $rc, wanted $want_rc with '$want_out')"
    fi
}

# expect_status STATUS ARGS...
expect_status() {
    want_rc=$1
    shift
    run "$@"
    if [ "$rc" -eq "$want_rc" ]; then ok; else fail "getent $* (status $rc, wanted $want_rc)"; fi
}

# The last run printed nothing on stdout / mentions PATTERN on stderr.
silent() {
    if [ -s "$T/out" ]; then fail "$1: unexpected output"; else ok; fi
}
stderr_has() {
    if grep -q -- "$1" "$T/err"; then ok; else fail "stderr lacks '$1'"; fi
}
stdout_has() {
    if grep -q -- "$1" "$T/out"; then ok; else fail "stdout lacks '$1'"; fi
}

# --- options ------------------------------------------------------------

expect 0 "getent (jonerix) 1.0.1" -V
expect 0 "getent (jonerix) 1.0.1" --version
for opt in -h --help '-?'; do
    expect_status 0 "$opt"
    for db in ahosts ahostsv4 ahostsv6 group hosts initgroups passwd protocols services shadow \
              aliases ethers gshadow netgroup networks rpc; do
        stdout_has " $db"
    done
    stdout_has "Not supported"
done
expect 0 "usage: getent [-i] [-s SERVICE] DATABASE [KEY ...]" --usage
expect_status 1;                        silent "no arguments"; stderr_has "usage: getent"
expect_status 1 --bogus passwd;         silent "--bogus";      stderr_has "unknown option"
expect_status 1 -s;                     silent "-s";           stderr_has "requires an argument"
expect_status 1 --service;              silent "--service";    stderr_has "requires an argument"

# --- databases the manual lists and this getent cannot serve --------------

for db in aliases ethers gshadow netgroup networks rpc; do
    expect_status 1 "$db";          silent "$db"; stderr_has "database '$db' is not supported"
    expect_status 1 "$db" somekey;  silent "$db"; stderr_has "database '$db' is not supported"
done
expect_status 1 nosuchdb;           silent nosuchdb; stderr_has "Unknown database: nosuchdb"
expect_status 1 nosuchdb key;       silent nosuchdb; stderr_has "Unknown database: nosuchdb"

# --- passwd and group, against the files ----------------------------------

# The first user with uid 0 and the first group with gid 0.
root_line=$(grep '^[^:#]*:[^:]*:0:' /etc/passwd | head -n 1)
root_name=${root_line%%:*}
if [ -n "$root_name" ]; then
    expect 0 "$root_line" passwd "$root_name"
    expect 0 "$root_line" passwd 0
    expect 0 "$root_line" -s files passwd "$root_name"
    expect 0 "$root_line" --service=files passwd "$root_name"
    expect 0 "$root_line" passwd -s files "$root_name"
    expect 0 "$root_line" passwd "$root_name" -i
    expect 0 "$root_line" passwd -- "$root_name"
    expect_status 0 passwd; stdout_has "^$root_name:"
    # Found keys are printed even when another key is missing: status 2.
    expect 2 "$root_line" passwd "$root_name" jonerix-no-such-user
    expect_status 0 initgroups "$root_name"; stdout_has "^$root_name  *[0-9]"
else
    echo "SKIP: no uid 0 in /etc/passwd"
fi
expect 2 "" passwd jonerix-no-such-user
expect 2 "" passwd 4294967000
expect 2 "" passwd -- -x

grp_line=$(grep '^[^:#]*:[^:]*:0:' /etc/group | head -n 1)
grp_name=${grp_line%%:*}
if [ -n "$grp_name" ]; then
    expect 0 "$grp_line" group "$grp_name"
    expect 0 "$grp_line" group 0
    expect_status 0 group; stdout_has "^$grp_name:"
else
    echo "SKIP: no gid 0 in /etc/group"
fi
expect 2 "" group jonerix-no-such-group

expect_status 3 initgroups; silent initgroups; stderr_has "Enumeration not supported on initgroups"
expect 2 "" initgroups jonerix-no-such-user

# shadow: an unknown name is status 2 for everyone.
expect 2 "" shadow jonerix-no-such-user

# --- protocols (musl's built-in table) --------------------------------------

expect 0 "tcp                   6" protocols tcp
expect 0 "tcp                   6" protocols 6
expect 0 "udp                   17" protocols 17
expect 0 "ipv6-icmp             58" protocols ipv6-icmp
expect 2 "" protocols jonerix-no-such-protocol
expect 2 "" protocols 999
expect_status 0 protocols; stdout_has "^tcp  *6$"; stdout_has "^udp  *17$"

if [ "$2" != --scratch-root ]; then
    echo "getent: $count checks, $fails failed (read-only set)"
    [ "$fails" -eq 0 ]
    exit
fi

# =========================================================================
# From here on the system files are rewritten.
# =========================================================================
FAKEDNS=$3
[ -x "$FAKEDNS" ] || { echo "check.sh: --scratch-root needs the fakedns program" >&2; exit 2; }
[ "$(id -u)" -eq 0 ] || { echo "check.sh: --scratch-root must run as root" >&2; exit 2; }

cat > /etc/hosts <<'HOSTS'
127.0.0.1	localhost localhost.localdomain
::1		localhost6
10.9.8.7	filehost.example.test filehost   # a comment
10.9.8.6	bad;name
HOSTS
cat > /etc/services <<'SERVICES'
# name  port/protocol  aliases
ssh		22/tcp
domain		53/tcp
domain		53/udp		nameserver
http		80/tcp		www www-http
SERVICES
echo "nameserver 127.0.0.1" > /etc/resolv.conf
echo 'getenttest:x:54321:54322:Getent Test,,,:/home/getenttest:/bin/sh' >> /etc/passwd
echo 'getentgrp:x:54322:' >> /etc/group
echo 'getentsup:x:54323:getenttest,nobody' >> /etc/group

"$FAKEDNS" > "$T/dns" &
dnspid=$!
n=0
until grep -q ready "$T/dns" 2>/dev/null; do
    n=$((n + 1))
    [ "$n" -lt 50 ] || { echo "check.sh: fakedns did not start" >&2; exit 2; }
    sleep 0.1
done

# --- passwd, group, initgroups with known entries ---------------------------

expect 0 "getenttest:x:54321:54322:Getent Test,,,:/home/getenttest:/bin/sh" passwd getenttest
expect 0 "getenttest:x:54321:54322:Getent Test,,,:/home/getenttest:/bin/sh" passwd 54321
expect 0 "getentsup:x:54323:getenttest,nobody" group getentsup
expect 0 "getentsup:x:54323:getenttest,nobody" group 54323
expect 0 "getenttest            54322 54323" initgroups getenttest
# The hook idiom this package exists for.
if "$G" passwd getenttest >/dev/null && ! "$G" passwd getent-absent >/dev/null; then ok; else fail "passwd as an existence test"; fi

# --- services ----------------------------------------------------------------

expect 0 "ssh                   22/tcp" services ssh
expect 0 "ssh                   22/tcp" services 22
expect 0 "ssh                   22/tcp" services 22/tcp
expect 0 "domain                53/udp nameserver" services 53/udp
expect 0 "domain                53/udp nameserver" services nameserver
expect 0 "domain                53/tcp" services domain
expect 0 "http                  80/tcp www www-http" services www
expect 2 "" services 22/udp
expect 2 "" services jonerix-no-such-service
expect 0 "ssh                   22/tcp
domain                53/tcp
domain                53/udp nameserver
http                  80/tcp www www-http" services

# --- hosts from /etc/hosts ------------------------------------------------------

expect 0 "127.0.0.1       localhost localhost.localdomain
::1             localhost6
10.9.8.7        filehost.example.test filehost
10.9.8.6        bad;name" hosts
expect 0 "127.0.0.1       localhost" hosts 127.0.0.1
expect 0 "::1             localhost6" hosts ::1
expect 0 "10.9.8.7        filehost.example.test" hosts 10.9.8.7
expect 0 "10.9.8.7        filehost.example.test filehost" hosts filehost
expect 0 "10.9.8.7        STREAM filehost.example.test
10.9.8.7        DGRAM  " ahostsv4 filehost
# A name in /etc/hosts that is not a host name is not printed for its address.
expect 2 "" hosts 10.9.8.6
stderr_has "10.9.8.6: the name recorded for this address is not a valid host name"

# --- hosts from DNS: honest answers ----------------------------------------------

expect 0 "192.0.2.1       good-host.example.test" hosts 192.0.2.1
expect 0 "192.0.2.2       under_score.example.test" hosts 192.0.2.2
expect 0 "192.0.2.11      9lives.example.test" hosts 192.0.2.11
expect 0 "2001:db8::1     good6.example.test" hosts 2001:db8::1
expect 2 "" hosts 192.0.2.77
# IPv6 addresses if the name has any, else IPv4.
expect 0 "2001:db8::20    plain.example.test" hosts plain.example.test
expect 0 "192.0.2.21      v4only.example.test" hosts v4only.example.test
expect 0 "192.0.2.22      canon-name.example.test alias.example.test" hosts alias.example.test
expect 2 "" hosts nosuch.example.test
expect 2 "192.0.2.21      v4only.example.test" hosts v4only.example.test nosuch.example.test
expect 0 "192.0.2.20      STREAM plain.example.test
192.0.2.20      DGRAM  " ahostsv4 plain.example.test
expect 0 "2001:db8::20    STREAM plain.example.test
2001:db8::20    DGRAM  " ahostsv6 plain.example.test
expect 0 "::ffff:192.0.2.21 STREAM v4only.example.test
::ffff:192.0.2.21 DGRAM  " ahostsv6 v4only.example.test
expect 2 "" ahosts nosuch.example.test
# A key that inet_pton does not accept as an address is a name.
expect 0 "127.0.0.1       127.1" hosts 127.1

# --- hosts from DNS: names a hostile server sends ---------------------------------
# 192.0.2.3 evil$(id)   .4 a;reboot   .5 newline + forged line   .6 ESC [31m
# .7 C1 control   .8 -rf   .9 blank   .10 backticks   2001:db8::2 evil6|x

for addr in 192.0.2.3 192.0.2.4 192.0.2.5 192.0.2.6 192.0.2.7 192.0.2.8 192.0.2.9 192.0.2.10 2001:db8::2; do
    expect 2 "" hosts "$addr"
    stderr_has "$addr: the name recorded for this address is not a valid host name"
done
# The good answers still come through beside a bad one.
expect 2 "192.0.2.1       good-host.example.test" hosts 192.0.2.3 192.0.2.1
# A CNAME target with a C1 control in it is not printed; the addresses are.
expect 0 "192.0.2.23      badcname.example.test" hosts badcname.example.test
expect 0 "192.0.2.23      STREAM badcname.example.test
192.0.2.23      DGRAM  " ahosts badcname.example.test
expect 0 "192.0.2.24      shcname.example.test" hosts shcname.example.test

# No byte outside printable ASCII and newline reached stdout in any of it.
for addr in 192.0.2.3 192.0.2.4 192.0.2.5 192.0.2.6 192.0.2.7 192.0.2.8 192.0.2.9 192.0.2.10 2001:db8::2; do
    "$G" hosts "$addr" 2>/dev/null
done > "$T/all"
"$G" hosts badcname.example.test shcname.example.test >> "$T/all" 2>/dev/null
"$G" ahosts badcname.example.test shcname.example.test >> "$T/all" 2>/dev/null
if LC_ALL=C grep -q '[^ -~]' "$T/all"; then cp "$T/all" "$T/out"; : > "$T/err"; fail "non-printable byte in output"; else ok; fi

echo "getent: $count checks, $fails failed (read-only and scratch-root sets)"
[ "$fails" -eq 0 ]
