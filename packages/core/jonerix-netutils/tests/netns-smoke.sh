#!/bin/sh
# netns-smoke.sh [BINDIR]
#
# Runs the eleven jonerix-netutils tools (from BINDIR, default /bin) and
# compares what they did with the kernel's own tables under /proc/net.
#
# Everything happens in a network namespace this script creates with
# unshare(1): the namespace it is started in is never configured.  Where
# it may not create one (no CAP_SYS_ADMIN, as in an unprivileged CI
# container) it says so and exits 0.  It does not make the kernel load
# modules either: veth, bridge, tun and the tunnel drivers are used only
# when they are already there (NETNS_SMOKE_LOAD=1 lifts that).  The
# interface the tools work on is a veth pair whose far end, in a second
# namespace, answers ARP; without veth it is a TAP device and the checks
# that need an answer are skipped.  NETNS_SMOKE_ONLY=lo stops after the
# loopback and socket checks, which need no driver at all: that is what
# the package build runs.
#
# Exit status: 0 when no check failed, 1 otherwise.

BIN=${1:-/bin}
export BIN

if [ "${NETNS_SMOKE_STAGE:-}" != inner ]; then
    for t in ip brctl netstat arp arping ifconfig route iptunnel tunctl ss ethtool; do
        [ -x "$BIN/$t" ] || { echo "netns-smoke: $BIN/$t is missing" >&2; exit 1; }
    done
    if ! command -v unshare >/dev/null 2>&1; then
        echo "netns-smoke: SKIPPED: no unshare(1)"
        exit 0
    fi
    if ! unshare -n true 2>/dev/null; then
        echo "netns-smoke: SKIPPED: may not create a network namespace here"
        exit 0
    fi
    NETNS_SMOKE_STAGE=inner
    export NETNS_SMOKE_STAGE
    exec unshare -n sh "$0" "$BIN"
fi

# A namespace that was just created has no routes and an unused loopback.
routes=$(sed 1d /proc/net/route | wc -l)
lo_rx=$(sed -n 's/^ *lo: *[0-9]* *\([0-9]*\) .*/\1/p' /proc/net/dev)
if [ "$routes" -ne 0 ] || [ "${lo_rx:-1}" -ne 0 ]; then
    echo "netns-smoke: refusing to run: not a fresh network namespace" >&2
    exit 1
fi

pass=0
fail=0
skip=0
peer=
listener=
cleanup() {
    [ -z "$listener" ] || kill "$listener" 2>/dev/null
    [ -z "$peer" ] || kill "$peer" 2>/dev/null
}
trap cleanup EXIT

ok() { pass=$((pass + 1)); echo "ok   - $1"; }
bad() {
    fail=$((fail + 1))
    echo "FAIL - $1"
    [ -z "${2:-}" ] || printf '%s\n' "$2" | sed 's/^/         /'
}
skp() { skip=$((skip + 1)); echo "skip - $1"; }

# run DESC CMD...: CMD must succeed.
run() {
    d=$1
    shift
    if out=$("$@" 2>&1); then ok "$d"; else bad "$d" "$out"; fi
}
# says DESC TEXT CMD...: CMD must succeed and print TEXT.
says() {
    d=$1
    want=$2
    shift 2
    if out=$("$@" 2>&1) && printf '%s\n' "$out" | grep -qF -- "$want"; then
        ok "$d"
    else
        bad "$d" "$out"
    fi
}
# fact DESC CMD...: a statement about kernel state must hold.
fact() {
    d=$1
    shift
    if "$@"; then ok "$d"; else bad "$d"; fi
}
never() { ! "$@" >/dev/null 2>&1; }

# Kernel state, read without the tools under test.
kdev() { grep -q "^ *$1:" /proc/net/dev; }
# kroute IFACE DEST GATEWAY MASK; /proc/net/route prints little-endian hex.
kroute() {
    tr '\t' ' ' < /proc/net/route |
        grep -q "^$1 $2 $3 [0-9A-F]* [0-9]* [0-9]* [0-9]* $4 "
}
klocal() { grep -qF -- "$1" /proc/net/fib_trie; }
# kneigh ADDR MAC: a permanent (0x6) neighbour entry.
kneigh() { grep -q "^$1 .* 0x6 .*$2" /proc/net/arp; }
klisten() { grep -q " $1 00000000:0000 0A " /proc/net/tcp; }
# A driver is used only when it is already loaded or built in.
have() {
    [ -n "${NETNS_SMOKE_LOAD:-}" ] || grep -q "^$1 " /proc/modules 2>/dev/null ||
        [ -d "/sys/module/$1" ]
}

says "ip -V names the package" jonerix-netutils "$BIN/ip" -V
says "ss -V names the package" jonerix-netutils "$BIN/ss" -V

run "ip link set lo up" "$BIN/ip" link set lo up
fact "kernel: 127.0.0.1 is local once lo is up" klocal 127.0.0.1
says "ifconfig lo shows the loopback address" "inet 127.0.0.1" "$BIN/ifconfig" lo
says "ifconfig -a lists lo" "lo:" "$BIN/ifconfig" -a
run "ip -br addr" "$BIN/ip" -br addr
run "ip -c=auto route" "$BIN/ip" -c=auto route

# ── sockets: a TCP listener on 127.0.0.1:12345 in this namespace ──────────
if command -v nc >/dev/null 2>&1; then
    nc -l -s 127.0.0.1 -p 12345 >/dev/null 2>&1 </dev/null &
    listener=$!
    n=0
    until klisten 0100007F:3039 || [ "$n" -ge 30 ]; do
        n=$((n + 1))
        sleep 0.1
    done
fi
if klisten 0100007F:3039; then
    says "ss -Htln shows the listener" "127.0.0.1:12345" "$BIN/ss" -Htln
    says "netstat -tln shows the listener" "127.0.0.1:12345" "$BIN/netstat" -tln
else
    skp "ss/netstat listener checks: no nc(1) listener on 127.0.0.1:12345"
fi
run "ss -tulpn" "$BIN/ss" -tulpn
run "ss -x" "$BIN/ss" -x
run "netstat -tulpn" "$BIN/netstat" -tulpn
run "netstat -rn" "$BIN/netstat" -rn

finish() {
    echo "netns-smoke: $pass passed, $fail failed, $skip skipped"
    [ "$fail" -eq 0 ]
    exit
}
if [ "${NETNS_SMOKE_ONLY:-}" = lo ]; then
    skp "interface, bridge, tunnel and TUN/TAP checks: NETNS_SMOKE_ONLY=lo"
    finish
fi

# ── the interface under test ──────────────────────────────────────────────
DEV=
DRV=
peer_ok=
if have veth; then
    # A veth pair, the far end in a second namespace as 10.9.0.2.
    unshare -n sh -c '
        n=0
        until grep -q "^ *veth1:" /proc/net/dev; do
            n=$((n + 1))
            [ "$n" -lt 100 ] || exit 1
            sleep 0.1
        done
        "$BIN/ip" link set lo up
        "$BIN/ip" addr add 10.9.0.2/24 dev veth1
        "$BIN/ip" link set veth1 up
        exec sleep 120
    ' &
    peer=$!
    mine=$(readlink /proc/self/ns/net)
    n=0
    while theirs=$(readlink "/proc/$peer/ns/net" 2>/dev/null) &&
        [ "$theirs" = "$mine" ] && [ "$n" -lt 50 ]; do
        n=$((n + 1))
        sleep 0.1
    done
    if [ -z "$theirs" ] || [ "$theirs" = "$mine" ]; then
        bad "second namespace for the far end of the veth pair"
    else
        run "ip link add veth0 type veth peer name veth1" \
            "$BIN/ip" link add veth0 type veth peer name veth1
        fact "kernel: veth0 exists" kdev veth0
        run "ip link set veth1 netns PID" "$BIN/ip" link set veth1 netns "$peer"
        fact "kernel: veth1 left this namespace" never kdev veth1
        DEV=veth0
        DRV=veth
        peer_ok=1
    fi
elif [ -c /dev/net/tun ] && have tun; then
    skp "checks that need an ARP answer: veth is not loaded and is not being loaded"
    run "tunctl -t tap0 (interface under test)" "$BIN/tunctl" -t tap0
    fact "kernel: tap0 exists" kdev tap0
    DEV=tap0
    DRV=tun
else
    skp "interface checks: neither veth nor /dev/net/tun with tun loaded"
fi

if [ -n "$DEV" ]; then
    run "ifconfig $DEV hw ether" "$BIN/ifconfig" $DEV hw ether 02:00:00:00:09:01
    says "ip link show: the new hardware address" 02:00:00:00:09:01 "$BIN/ip" link show $DEV
    run "ifconfig $DEV mtu 1400" "$BIN/ifconfig" $DEV mtu 1400
    says "ip link show: mtu 1400" "mtu 1400" "$BIN/ip" link show $DEV
    run "ifconfig $DEV 10.9.0.1/24 up" "$BIN/ifconfig" $DEV 10.9.0.1/24 up
    fact "kernel: 10.9.0.1 is local" klocal 10.9.0.1
    fact "kernel: 10.9.0.0/24 is on $DEV" kroute $DEV 0000090A 00000000 00FFFFFF
    says "ifconfig $DEV shows the address" "inet 10.9.0.1" "$BIN/ifconfig" $DEV
    says "ifconfig -a lists $DEV" "$DEV:" "$BIN/ifconfig" -a
    says "ip addr show dev $DEV" "10.9.0.1/24" "$BIN/ip" addr show dev $DEV
    says "ethtool -i $DEV" "driver: $DRV" "$BIN/ethtool" -i $DEV
    run "ethtool -k $DEV" "$BIN/ethtool" -k $DEV

    run "ifconfig $DEV ADDR netmask MASK" "$BIN/ifconfig" $DEV 10.9.0.1 netmask 255.255.255.0
    fact "kernel: still 10.9.0.0/24 on $DEV" kroute $DEV 0000090A 00000000 00FFFFFF

    # arping: the far end answers for 10.9.0.2 once it is configured.
    if [ -n "$peer_ok" ]; then
        n=0
        until "$BIN/arping" -q -c 1 -w 1 -I "$DEV" 10.9.0.2 2>/dev/null || [ "$n" -ge 15 ]; do
            n=$((n + 1))
            sleep 0.2
        done
        run "arping -c 2 -I $DEV: the far end answers" "$BIN/arping" -c 2 -w 3 -I "$DEV" 10.9.0.2
        run "arping -c1 -I$DEV (attached option values)" "$BIN/arping" -c1 -w3 "-I$DEV" 10.9.0.2
        fact "arping -D: an address in use fails" \
            never "$BIN/arping" -q -D -c 2 -w 2 -I "$DEV" 10.9.0.2
    fi
    fact "arping: no answer from an unused address is a failure" \
        never "$BIN/arping" -q -c 1 -w 1 -I "$DEV" 10.9.0.77
    run "arping -D: an unused address passes" "$BIN/arping" -q -D -c 1 -w 1 -I "$DEV" 10.9.0.77

    # arp and ip neigh
    run "arp -i $DEV -s" "$BIN/arp" -i $DEV -s 10.9.0.5 02:00:00:00:09:05
    fact "kernel: permanent neighbour 10.9.0.5" kneigh 10.9.0.5 02:00:00:00:09:05
    says "arp -n lists it" "10.9.0.5" "$BIN/arp" -n
    says "arp -an (clustered options) lists it" "10.9.0.5" "$BIN/arp" -an
    says "ip neigh show lists it" "10.9.0.5" "$BIN/ip" neigh show
    run "arp -i $DEV -d" "$BIN/arp" -i $DEV -d 10.9.0.5
    fact "kernel: permanent neighbour gone" never kneigh 10.9.0.5 02:00:00:00:09:05
    run "ip neigh add" "$BIN/ip" neigh add 10.9.0.6 lladdr 02:00:00:00:09:06 dev $DEV
    fact "kernel: permanent neighbour 10.9.0.6" kneigh 10.9.0.6 02:00:00:00:09:06
    run "ip neigh del" "$BIN/ip" neigh del 10.9.0.6 dev $DEV

    # route
    run "route add -net PREFIX gw" "$BIN/route" add -net 10.8.0.0/24 gw 10.9.0.2
    fact "kernel: 10.8.0.0/24 via 10.9.0.2" kroute $DEV 0000080A 0200090A 00FFFFFF
    says "route -n lists it" "10.8.0.0" "$BIN/route" -n
    run "route del -net PREFIX" "$BIN/route" del -net 10.8.0.0/24
    fact "kernel: 10.8.0.0/24 gone" never kroute $DEV 0000080A 0200090A 00FFFFFF
    run "route add -net ADDR netmask MASK gw" \
        "$BIN/route" add -net 10.7.0.0 netmask 255.255.0.0 gw 10.9.0.2
    fact "kernel: 10.7.0.0/16 via 10.9.0.2" kroute $DEV 0000070A 0200090A 0000FFFF
    run "route del -net 10.7.0.0/16" "$BIN/route" del -net 10.7.0.0/16
    run "route add -host" "$BIN/route" add -host 10.6.0.9 gw 10.9.0.2
    fact "kernel: 10.6.0.9/32 via 10.9.0.2" kroute $DEV 0900060A 0200090A FFFFFFFF
    run "route del -host" "$BIN/route" del -host 10.6.0.9
    run "route add default gw" "$BIN/route" add default gw 10.9.0.2
    fact "kernel: default via 10.9.0.2" kroute $DEV 00000000 0200090A 00000000

    # ip route
    says "ip route show default" "default via 10.9.0.2 dev $DEV" "$BIN/ip" route show default
    says "ip route get" "via 10.9.0.2" "$BIN/ip" route get 192.0.2.1
    run "ip route del default" "$BIN/ip" route del default
    fact "kernel: default route gone" never kroute $DEV 00000000 0200090A 00000000
    run "ip route add PREFIX via" "$BIN/ip" route add 10.5.0.0/24 via 10.9.0.2
    fact "kernel: 10.5.0.0/24 via 10.9.0.2" kroute $DEV 0000050A 0200090A 00FFFFFF
    says "ip route show lists it" "10.5.0.0/24 via 10.9.0.2 dev $DEV" "$BIN/ip" route show
    run "ip route del PREFIX" "$BIN/ip" route del 10.5.0.0/24
    run "ip addr add (a second address)" "$BIN/ip" addr add 10.9.5.1/24 dev $DEV
    fact "kernel: 10.9.5.1 is local" klocal 10.9.5.1
    run "ip addr del" "$BIN/ip" addr del 10.9.5.1/24 dev $DEV
    fact "kernel: 10.9.5.1 gone" never klocal 10.9.5.1

    run "ifconfig $DEV down" "$BIN/ifconfig" $DEV down
    fact "kernel: the connected route went with the link" \
        never kroute $DEV 0000090A 00000000 00FFFFFF
    run "ifconfig $DEV up" "$BIN/ifconfig" $DEV up

    # brctl, with a pair of its own
    if have bridge && have veth; then
        run "brctl addbr" "$BIN/brctl" addbr br9
        fact "kernel: br9 exists" kdev br9
        run "ip link add veth8/veth9" "$BIN/ip" link add veth8 type veth peer name veth9
        run "brctl addif" "$BIN/brctl" addif br9 veth8
        says "ip link show: veth8 has master br9" "master br9" "$BIN/ip" link show veth8
        says "brctl show lists the bridge" br9 "$BIN/brctl" show
        run "brctl delif" "$BIN/brctl" delif br9 veth8
        run "brctl delbr" "$BIN/brctl" delbr br9
        fact "kernel: br9 gone" never kdev br9
        run "ip link del veth8" "$BIN/ip" link del veth8
    else
        skp "brctl checks: bridge or veth is not loaded and is not being loaded"
    fi

    # iptunnel: only for drivers whose fallback device shows they are there
    for t in gre:gre0 ipip:tunl0 sit:sit0; do
        mode=${t%%:*}
        if kdev "${t##*:}"; then
            run "iptunnel add mode $mode" \
                "$BIN/iptunnel" add t9 mode "$mode" remote 10.9.0.2 local 10.9.0.1
            fact "kernel: $mode tunnel t9 exists" kdev t9
            says "iptunnel show lists it" t9 "$BIN/iptunnel" show
            run "iptunnel del" "$BIN/iptunnel" del t9
            fact "kernel: t9 gone" never kdev t9
        else
            skp "iptunnel mode $mode: no ${t##*:} here, driver absent"
        fi
    done
fi

# ── TUN/TAP ──────────────────────────────────────────────────────────────
if [ -c /dev/net/tun ] && have tun; then
    run "tunctl -t tap9" "$BIN/tunctl" -t tap9
    fact "kernel: tap9 exists" kdev tap9
    run "ip link show tap9" "$BIN/ip" link show tap9
    run "tunctl -d tap9" "$BIN/tunctl" -d tap9
    fact "kernel: tap9 gone" never kdev tap9
    run "tunctl -n -t tun9" "$BIN/tunctl" -n -t tun9
    fact "kernel: tun9 exists" kdev tun9
    run "tunctl -d tun9" "$BIN/tunctl" -d tun9
    run "ip tuntap add dev tun8 mode tun" "$BIN/ip" tuntap add dev tun8 mode tun
    fact "kernel: tun8 exists" kdev tun8
    run "ip link show tun8" "$BIN/ip" link show tun8
    run "ip link del tun8" "$BIN/ip" link del tun8
    fact "kernel: tun8 gone" never kdev tun8
else
    skp "tunctl and ip tuntap checks: no /dev/net/tun, or tun not loaded"
fi

finish
