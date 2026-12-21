#!/bin/sh
# Two jcarp nodes on a veth pair, each in a network namespace of its own.
#
#   sh tools/failover-test.sh /path/to/jcarp
#
# Checks, with real advertisements between the two:
#   1. a node alone becomes MASTER and puts the address on its interface;
#   2. a better node that starts later preempts it, and it backs off, and
#      announces the address with a gratuitous ARP from the virtual MAC;
#   3. the backup keeps following the master (no second MASTER);
#   4. the master is killed: the backup takes over within the timeout;
#   5. the master comes back (with a new cookie) and is followed again;
#   6. the master is stopped cleanly: the backup takes over at once and the
#      master removes its address;
#   7. a node with another passphrase is not believed;
#   8. link_mode=macvlan-bridge: a MASTER that is preempted stays up as
#      BACKUP on its child link and takes over again later;
#   9. unicast peers (peer=ADDRESS on both nodes);
#  10. an IPv6 address alone, with advertisements to ff02::12, announced
#      with an unsolicited Neighbor Advertisement;
#  11. the master's link goes down: it gives the address up and keeps
#      running, and masters again when the link is back;
#  12. link_mode=ipvlan-l2: mac=virtual is refused, and without a mac line
#      the node runs on the child link with the MAC of its parent.
#
# Needs root, unshare(1) and an ip(8) that creates veth pairs and macvlan
# and ipvlan links (iproute2).  It runs in network and mount namespaces it
# makes for itself, each with its own view of /sys/class/net, and does not
# touch the interfaces of the host; the kernel must have veth, and for check
# 8 macvlan and for check 12 ipvlan (each is skipped when the link cannot be
# made).  The announcements
# are looked for with tcpdump(1) on node B's side, and not checked when
# there is no tcpdump.
set -u

VIP=10.253.0.42
VIP6=fd00:253::42
PASS=failover-test

# ---- used by both sides ----------------------------------------------------

DAEMON=

start() { # config name
    "$BIN" --config "$DIR/$1" run >>"$DIR/$SIDE.err" 2>&1 &
    DAEMON=$!
}

stop() { # signal; leaves the exit status in RC
    RC=none
    [ -n "$DAEMON" ] || return 0
    kill "-$1" "$DAEMON" 2>/dev/null
    wait "$DAEMON" 2>/dev/null
    RC=$?
    DAEMON=
}

state() { # interface -> MASTER or BACKUP, by the address being on it
    if ip -o addr show dev "$1" 2>/dev/null | grep -q -e "inet $VIP/" -e "inet6 $VIP6/"; then
        echo MASTER
    else
        echo BACKUP
    fi
}

alive() {
    [ -n "$DAEMON" ] && kill -0 "$DAEMON" 2>/dev/null
}

own_sys() { # jcarp reads /sys/class/net, which shows the namespace it was mounted in
    mount --make-rprivate / || exit 2
    mount -t sysfs sysfs /sys || exit 2
}

# ---- the peer: node B, in the second namespace -----------------------------

if [ "${1:-}" = --peer ]; then
    DIR=$2 BIN=$3 SIDE=b IF=jcfb RC=none
    own_sys
    echo $$ >"$DIR/b.pid"
    n=0
    until ip link show jcfb >/dev/null 2>&1; do
        n=$((n + 1))
        [ "$n" -lt 100 ] || exit 1
        sleep 0.1
    done
    ip link set lo up
    ip link set jcfb up
    ip addr add 10.253.0.2/24 dev jcfb
    if command -v tcpdump >/dev/null 2>&1; then
        tcpdump -l -n -e -i jcfb 'arp or icmp6' >"$DIR/b.wire" 2>/dev/null &
        echo $! >"$DIR/b.tcpdump"
    fi
    while :; do
        if [ -f "$DIR/b.cmd" ]; then
            . "$DIR/b.cmd"
            rm -f "$DIR/b.cmd"
        fi
        if alive; then up=alive; else up=gone; fi
        echo "$(state "$IF") $up $RC" >"$DIR/b.state.new"
        mv "$DIR/b.state.new" "$DIR/b.state"
        sleep 0.1
    done
fi

# ---- the test: node A, in the first namespace ------------------------------

if [ "${1:-}" != --inner ]; then
    [ $# -eq 1 ] || { echo "usage: $0 /path/to/jcarp" >&2; exit 2; }
    [ "$(id -u)" = 0 ] || { echo "$0: needs root" >&2; exit 2; }
    case $1 in /*) ;; *) echo "$0: give the full path of jcarp" >&2; exit 2 ;; esac
    exec unshare -n -m sh "$0" --inner "$1"
fi

BIN=$2 SIDE=a IF=jcfa RC=none
own_sys
DIR=$(mktemp -d "${TMPDIR:-/tmp}/jcarp-failover.XXXXXX") || exit 2
FAILED=0
PEER=

finish() {
    stop KILL
    [ -z "$PEER" ] || kill "$PEER" 2>/dev/null
    [ -s "$DIR/b.tcpdump" ] && kill "$(cat "$DIR/b.tcpdump")" 2>/dev/null
    rm -rf "$DIR"
}
trap finish 0
trap 'exit 2' 1 2 15

ok() { echo "ok: $1"; }
bad() {
    echo "FAILED: $1"
    FAILED=$((FAILED + 1))
}

peer() { # shell text for node B to run
    echo "$1" >"$DIR/b.cmd.new"
    mv "$DIR/b.cmd.new" "$DIR/b.cmd"
    n=0
    while [ -f "$DIR/b.cmd" ]; do
        n=$((n + 1))
        [ "$n" -lt 100 ] || { echo "node B does not answer" >&2; exit 2; }
        sleep 0.1
    done
    sleep 0.3
}

announced() { # what it shows, two strings one line of node B's capture must hold
    if [ ! -e "$DIR/b.wire" ]; then
        echo "not checked: $1 (no tcpdump)"
        return 0
    fi
    n=10
    while [ "$n" -gt 0 ]; do
        if grep -F -e "$2" "$DIR/b.wire" | grep -q -F -e "$3"; then
            ok "$1"
            return 0
        fi
        n=$((n - 1))
        sleep 0.2
    done
    bad "$1 (no line with '$2' and '$3' in node B's capture)"
}

b_state() { cut -d' ' -f1 "$DIR/b.state"; }
b_alive() { [ "$(cut -d' ' -f2 "$DIR/b.state")" = alive ]; }
b_rc() { cut -d' ' -f3 "$DIR/b.state"; }

both() { # state of A, state of B
    [ "$(state "$IF")" = "$1" ] && [ "$(b_state)" = "$2" ]
}

within() { # seconds, wanted state of A, wanted state of B, what it shows
    n=$(($1 * 5))
    while [ "$n" -gt 0 ]; do
        if both "$2" "$3"; then
            ok "$4"
            return 0
        fi
        n=$((n - 1))
        sleep 0.2
    done
    bad "$4 (after $1 s: A $(state "$IF"), B $(b_state))"
    return 1
}

holds() { # seconds, wanted state of A, wanted state of B, what it shows
    n=$(($1 * 5))
    while [ "$n" -gt 0 ]; do
        if ! both "$2" "$3"; then
            bad "$4 (A $(state "$IF"), B $(b_state))"
            return 1
        fi
        n=$((n - 1))
        sleep 0.2
    done
    ok "$4"
}

config() { # file, interface, advskew, preempt, passphrase, further lines
    printf 'interface=%s\nvhid=42\nadvbase=1\nadvskew=%s\npreempt=%s\nvip=%s/24\npassphrase=%s\n%s\n' \
        "$2" "$3" "$4" "$VIP" "$5" "${6:-}" >"$DIR/$1"
    chmod 600 "$DIR/$1"
}

config6() { # file, interface, advskew, preempt
    printf 'interface=%s\nvhid=42\nadvskew=%s\npreempt=%s\nvip6=%s/64\npassphrase=%s\nmac=interface\n' \
        "$2" "$3" "$4" "$VIP6" "$PASS" >"$DIR/$1"
    chmod 600 "$DIR/$1"
}

config a.conf jcfa 0 true "$PASS"
config a-other.conf jcfa 0 true another-pass
config a-child.conf jcfa 200 false "$PASS" "link_mode=macvlan-bridge
link_name=jcfm"
config a-unicast.conf jcfa 0 true "$PASS" "peer=10.253.0.2"
config a-ipvlan.conf jcfa 200 false "$PASS" "link_mode=ipvlan-l2
link_name=jcfi"
config a-ipvlan-virtual.conf jcfa 200 false "$PASS" "link_mode=ipvlan-l2
link_name=jcfi
mac=virtual"
config b.conf jcfb 100 false "$PASS" "mac=interface"
config b-best.conf jcfb 0 true "$PASS" "mac=interface"
config b-unicast.conf jcfb 100 false "$PASS" "mac=interface
peer=10.253.0.1"
config6 a-v6.conf jcfa 0 true
config6 b-v6.conf jcfb 100 false

unshare -n -m sh "$0" --peer "$DIR" "$BIN" &
PEER=$!
n=0
until [ -s "$DIR/b.pid" ]; do
    n=$((n + 1))
    [ "$n" -lt 50 ] || { echo "node B did not start" >&2; exit 2; }
    sleep 0.1
done
ip link set lo up
ip link add jcfa type veth peer name jcfb || { echo "cannot create a veth pair" >&2; exit 2; }
ip link set jcfb netns "$(cat "$DIR/b.pid")" || { echo "cannot move jcfb to node B" >&2; exit 2; }
ip link set jcfa up
ip addr add 10.253.0.1/24 dev jcfa
n=0
until [ -s "$DIR/b.state" ]; do
    n=$((n + 1))
    [ "$n" -lt 100 ] || { echo "node B has no interface" >&2; exit 2; }
    sleep 0.1
done
REAL_MAC=$(cat /sys/class/net/jcfa/address)

echo "== 1. a node alone"
peer 'start b.conf'
within 7 BACKUP MASTER "B, alone, becomes MASTER and holds the address"

echo "== 2. a better node arrives"
start a.conf
within 5 MASTER BACKUP "A preempts and B backs off"
[ "$(cat /sys/class/net/jcfa/address)" = 00:00:5e:00:01:2a ] &&
    ok "A, as MASTER, has the virtual MAC of vhid 42" ||
    bad "A's MAC as MASTER is $(cat /sys/class/net/jcfa/address)"
announced "A announces the address with a gratuitous ARP from the virtual MAC" \
    "00:00:5e:00:01:2a > ff:ff:ff:ff:ff:ff, ethertype ARP" "$VIP"

echo "== 3. the backup follows"
holds 8 MASTER BACKUP "for 8 s A stays MASTER and B stays BACKUP"

echo "== 4. the master is killed"
stop KILL
# What a killed daemon leaves on its interface.
ip addr del "$VIP/24" dev jcfa 2>/dev/null
ip link set jcfa address "$REAL_MAC"
within 5 BACKUP MASTER "B takes over within 5 s"

echo "== 5. the master comes back"
start a.conf
within 5 MASTER BACKUP "A, restarted, is MASTER again and B backs off"
holds 5 MASTER BACKUP "and B follows it for 5 s"

echo "== 6. the master is stopped"
stop TERM
[ "$RC" = 0 ] && ok "A exits with status 0" || bad "A exits with status $RC"
within 2 BACKUP MASTER "A has removed the address and B takes over within 2 s"
[ "$(cat /sys/class/net/jcfa/address)" = "$REAL_MAC" ] &&
    ok "A's interface has its own MAC again" ||
    bad "A's interface is left with MAC $(cat /sys/class/net/jcfa/address)"

echo "== 7. a node with another passphrase"
start a-other.conf
within 7 MASTER MASTER "it is not believed: B stays MASTER, and it masters too"
holds 3 MASTER MASTER "and neither gives way"
stop TERM

echo "== 8. child link mode"
peer 'stop TERM'
[ "$(b_rc)" = 0 ] && ok "B exits with status 0" || bad "B exits with status $(b_rc)"
if ip link add link jcfa name jcfprobe type macvlan mode bridge 2>/dev/null; then
    ip link del jcfprobe
    IF=jcfm
    start a-child.conf
    within 8 MASTER BACKUP "A, alone on a macvlan child link, becomes MASTER"
    peer 'start b-best.conf'
    within 5 BACKUP MASTER "B preempts and A backs off"
    sleep 2
    alive && ok "A is still running as BACKUP" || bad "A has exited: $(cat "$DIR/a.err")"
    ip link show jcfm >/dev/null 2>&1 && ok "its child link is still there" ||
        bad "its child link is gone"
    peer 'stop TERM'
    within 3 MASTER BACKUP "B stops and A takes over again"
    stop TERM
    [ "$RC" = 0 ] && ok "A exits with status 0" || bad "A exits with status $RC"
    ip link show jcfm >/dev/null 2>&1 && bad "the child link is left behind" ||
        ok "A has removed its child link"
else
    echo "skipped: this kernel or ip cannot make a macvlan link"
fi

IF=jcfa

echo "== 9. unicast peers"
peer 'start b-unicast.conf'
within 7 BACKUP MASTER "B, alone, becomes MASTER"
start a-unicast.conf
within 5 MASTER BACKUP "A preempts and B backs off"
holds 5 MASTER BACKUP "for 5 s A stays MASTER and B stays BACKUP"
stop TERM
within 2 BACKUP MASTER "A stops and B takes over within 2 s"
peer 'stop TERM'

echo "== 10. IPv6"
if [ -e /proc/sys/net/ipv6/conf/jcfa/disable_ipv6 ] &&
    [ "$(cat /proc/sys/net/ipv6/conf/jcfa/disable_ipv6)" = 0 ]; then
    peer 'start b-v6.conf'
    within 7 BACKUP MASTER "B, alone, becomes MASTER and holds the IPv6 address"
    start a-v6.conf
    within 5 MASTER BACKUP "A preempts and B backs off"
    announced "A announces the address with an unsolicited Neighbor Advertisement" \
        "$REAL_MAC > 33:33:00:00:00:01" "neighbor advertisement, tgt is $VIP6"
    holds 5 MASTER BACKUP "for 5 s A stays MASTER and B stays BACKUP"
    stop TERM
    within 2 BACKUP MASTER "A stops and B takes over within 2 s"
    peer 'stop TERM'
else
    echo "skipped: IPv6 is off on the test interface"
fi

echo "== 11. the link goes down"
peer 'start b.conf'
start a.conf
within 8 MASTER BACKUP "A is MASTER and B BACKUP"
ip link set jcfa down
# B loses its carrier with A's end of the veth pair, so neither may hold
# the address while the link is down.
within 3 BACKUP BACKUP "with its link down A gives the address up"
sleep 2
alive && ok "A keeps running while the link is down" || bad "A has exited"
ip link set jcfa up
within 8 MASTER BACKUP "with the link back A is MASTER again and B BACKUP"
stop TERM
[ "$RC" = 0 ] && ok "A exits with status 0" || bad "A exits with status $RC"
peer 'stop TERM'

echo "== 12. ipvlan child link"
if ip link add link jcfa name jcfprobe type ipvlan mode l2 2>/dev/null; then
    ip link del jcfprobe
    if "$BIN" --config "$DIR/a-ipvlan-virtual.conf" check >"$DIR/check.out" 2>&1; then
        bad "check accepts mac=virtual with ipvlan-l2"
    elif grep -q 'mac=interface' "$DIR/check.out"; then
        ok "check refuses mac=virtual with ipvlan-l2 and names mac=interface"
    else
        bad "check refuses mac=virtual with ipvlan-l2 but says: $(cat "$DIR/check.out")"
    fi
    IF=jcfi
    start a-ipvlan.conf
    within 8 MASTER BACKUP "A, alone on an ipvlan child link, becomes MASTER"
    [ "$(cat /sys/class/net/jcfi/address 2>/dev/null)" = "$REAL_MAC" ] &&
        ok "the child link has the MAC of its parent" ||
        bad "the child link has MAC $(cat /sys/class/net/jcfi/address 2>/dev/null)"
    announced "A announces the address with a gratuitous ARP from the parent's MAC" \
        "$REAL_MAC > ff:ff:ff:ff:ff:ff, ethertype ARP" "$VIP is-at $REAL_MAC"
    peer 'start b-best.conf'
    within 5 BACKUP MASTER "B preempts and A backs off"
    sleep 2
    alive && ok "A is still running as BACKUP" || bad "A has exited: $(cat "$DIR/a.err")"
    peer 'stop TERM'
    within 3 MASTER BACKUP "B stops and A takes over again"
    stop TERM
    [ "$RC" = 0 ] && ok "A exits with status 0" || bad "A exits with status $RC"
    ip link show jcfi >/dev/null 2>&1 && bad "the child link is left behind" ||
        ok "A has removed its child link"
    IF=jcfa
else
    echo "skipped: this kernel or ip cannot make an ipvlan link"
fi

for side in a b; do
    if [ -s "$DIR/$side.err" ]; then
        bad "node $side wrote messages:"
        sed 's/^/    /' "$DIR/$side.err"
    fi
done

if [ "$FAILED" -eq 0 ]; then
    echo "failover test: all checks passed"
    exit 0
fi
echo "failover test: $FAILED checks failed"
exit 1
