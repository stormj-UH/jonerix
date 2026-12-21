#!/bin/sh
# docker29-replay-nftables.sh - what Docker Engine 29 does to the firewall
# with "firewall-backend": "nftables".
#
# In that mode dockerd keeps its own model of two tables, ip and ip6
# "docker-bridges", and after every change renders the changed part
# through one template and pipes the text to `nft -f -`. The texts below
# are that rendering for a fixed scenario, derived from Moby at tag
# docker-v29.10.2 (Apache-2.0): daemon/libnetwork/internal/nftables/
# nftables_linux.go and incremental_update.nft.gotmpl,
# daemon/libnetwork/drivers/bridge/internal/nftabler/*.go and
# daemon/libnetwork/resolver_unix.go. They keep the template's habits that
# an nft implementation has to accept: a table and its maps declared again
# on every update, "; " between chain declarations, "@ name" with a space,
# runs of blanks, a prefix with host bits (127.0.0.1/8), numeric
# priorities, element lists and anonymous sets that end in a comma, and
# comments with and without quotes.
#
# Scenario, the same as docker29-replay-iptables.sh:
#   1. daemon start: both tables, the default bridge docker0
#   2. a user-defined IPv4+IPv6 network with inter-container
#      communication disabled, and an --internal network
#   3. container start on docker0 with -p 8080:80, -p 127.0.0.1:8081:80
#      and -p 5353:53/udp; container start on the user-defined network
#      with -p 8443:443 on IPv4 and IPv6; the embedded DNS table
#   4. container stop and network removal
#   5. daemon restart over its own tables
#
# A finding is an `nft -f -` that fails, or a chain that does not hold
# the number of rules dockerd wrote into it at a checkpoint.
#
# Needs root and nf_tables; run it in a scratch network namespace.
#
#   NFT           binary under test (default: nft from PATH)
#   LIST_NFT      binary used to read the ruleset back (default: $NFT)
#   REPLAY_LOG    file that receives every failing input and its error
#   REPLAY_DUMP   directory that receives the ruleset at each checkpoint
#
# Exit status: 0 when there is no finding, 1 otherwise.
set -u
command -v awk >/dev/null 2>&1 || {
    printf '%s\n' 'docker29-replay-nftables requires awk to count rules' >&2
    exit 2
}

NFT=${NFT:-nft}
LIST_NFT=${LIST_NFT:-$NFT}
LOG=${REPLAY_LOG:-/dev/null}
DUMP=${REPLAY_DUMP:-}
TMP=${TMPDIR:-/tmp}/docker29-nft.$$
mkdir -p "$TMP" || exit 2
trap 'rm -rf "$TMP"' EXIT
: > "$LOG"
NAPPLY=0
NFIND=0

finding() {
    NFIND=$((NFIND + 1))
    printf 'FINDING %s\n' "$*"
    printf 'FINDING %s\n' "$*" >> "$LOG"
}

# nftCtx.Apply: the text on stdin goes to `nft -f -`; a non-zero exit is an error.
apply() {
    NAPPLY=$((NAPPLY + 1))
    cat > "$TMP/in"
    if "$NFT" -f - < "$TMP/in" > "$TMP/out" 2>&1; then
        return 0
    fi
    finding "nft -f - failed at '$1': $(sed -n 1,3p "$TMP/out" | tr '\n' ' ')"
    { printf -- '--- input of: %s\n' "$1"; cat -n "$TMP/in"; printf -- '--- output:\n'; cat "$TMP/out"; } >> "$LOG"
    return 1
}

# Number of rules a chain holds, as listed.
rules_in() {
    "$LIST_NFT" list chain "$1" "$2" "$3" 2>/dev/null | awk '
        /^[ \t]*chain / { inside = 1; next }
        /^[ \t]*}/ { inside = 0 }
        inside && !/^[ \t]*type / && !/^[ \t]*$/ { n++ }
        END { print n + 0 }'
}

# checkpoint LABEL "family/table/chain=count ..."
checkpoint() {
    _nchk=0
    for _spec in $2; do
        _path=${_spec%=*}; _want=${_spec##*=}
        _fam=${_path%%/*}; _rest=${_path#*/}; _tab=${_rest%%/*}; _chain=${_rest#*/}
        _nchk=$((_nchk + 1))
        if ! "$LIST_NFT" list chain "$_fam" "$_tab" "$_chain" > /dev/null 2>&1; then
            finding "checkpoint $1: chain $_fam $_tab $_chain does not exist"
            continue
        fi
        _got=$(rules_in "$_fam" "$_tab" "$_chain")
        [ "$_got" -eq "$_want" ] || finding "checkpoint $1: chain $_fam $_tab $_chain holds $_got rules, dockerd wrote $_want"
    done
    if [ -n "$DUMP" ]; then
        mkdir -p "$DUMP"
        "$LIST_NFT" list ruleset > "$DUMP/$(printf '%s' "$1" | tr ' ' '-').nft" 2>&1
    fi
    printf 'checkpoint %-24s %2d chains checked\n' "$1:" "$_nchk"
}

# nftabler.Cleanup, which the iptables backend runs at start: deleting a
# table that is not there must fail, and must not disturb anything.
echo "--- delete of a table that does not exist must fail"
if printf 'delete table ip docker-bridges-absent\n' | "$NFT" -f - > /dev/null 2>&1; then
    finding "nft -f - exited 0 for 'delete table' of a table that does not exist"
fi

echo "--- daemon start: table ip docker-bridges"
apply "daemon start: table ip docker-bridges" <<'NFT'
table ip docker-bridges {
	map filter-forward-in-jumps {
		type ifname : verdict
	}
	map filter-forward-out-jumps {
		type ifname : verdict
	}
	map nat-postrouting-in-jumps {
		type ifname : verdict
	}
	map nat-postrouting-out-jumps {
		type ifname : verdict
	}
	chain filter-FORWARD {
		type filter hook forward priority 0; policy accept;
	} ; chain nat-OUTPUT {
		type nat hook output priority -100; policy accept;
	} ; chain nat-POSTROUTING {
		type nat hook postrouting priority 100; policy accept;
	} ; chain nat-PREROUTING {
		type nat hook prerouting priority -100; policy accept;
	} ; chain nat-prerouting-and-output {
		
	} ; chain raw-PREROUTING {
		type filter hook prerouting priority -300; policy accept;
	} ;
}
flush table ip docker-bridges
flush map ip docker-bridges filter-forward-in-jumps
flush map ip docker-bridges filter-forward-out-jumps
flush map ip docker-bridges nat-postrouting-in-jumps
flush map ip docker-bridges nat-postrouting-out-jumps
flush chain ip docker-bridges filter-FORWARD
flush chain ip docker-bridges nat-OUTPUT
flush chain ip docker-bridges nat-POSTROUTING
flush chain ip docker-bridges nat-PREROUTING
flush chain ip docker-bridges nat-prerouting-and-output
flush chain ip docker-bridges raw-PREROUTING
table ip docker-bridges {
	chain filter-FORWARD {
		type filter hook forward priority 0; policy accept;
		oifname vmap @ filter-forward-in-jumps
		iifname vmap @ filter-forward-out-jumps
	}
	chain nat-OUTPUT {
		type nat hook output priority -100; policy accept;
		ip daddr != 127.0.0.1/8  fib daddr type local counter jump nat-prerouting-and-output
	}
	chain nat-POSTROUTING {
		type nat hook postrouting priority 100; policy accept;
		iifname vmap @ nat-postrouting-out-jumps
		oifname vmap @ nat-postrouting-in-jumps
	}
	chain nat-PREROUTING {
		type nat hook prerouting priority -100; policy accept;
		fib daddr type local counter jump nat-prerouting-and-output
	}
	chain nat-prerouting-and-output {
		
	}
	chain raw-PREROUTING {
		type filter hook prerouting priority -300; policy accept;
	}
}
NFT
echo "--- daemon start: table ip6 docker-bridges"
apply "daemon start: table ip6 docker-bridges" <<'NFT'
table ip6 docker-bridges {
	map filter-forward-in-jumps {
		type ifname : verdict
	}
	map filter-forward-out-jumps {
		type ifname : verdict
	}
	map nat-postrouting-in-jumps {
		type ifname : verdict
	}
	map nat-postrouting-out-jumps {
		type ifname : verdict
	}
	chain filter-FORWARD {
		type filter hook forward priority 0; policy accept;
	} ; chain nat-OUTPUT {
		type nat hook output priority -100; policy accept;
	} ; chain nat-POSTROUTING {
		type nat hook postrouting priority 100; policy accept;
	} ; chain nat-PREROUTING {
		type nat hook prerouting priority -100; policy accept;
	} ; chain nat-prerouting-and-output {
		
	} ; chain raw-PREROUTING {
		type filter hook prerouting priority -300; policy accept;
	} ;
}
flush table ip6 docker-bridges
flush map ip6 docker-bridges filter-forward-in-jumps
flush map ip6 docker-bridges filter-forward-out-jumps
flush map ip6 docker-bridges nat-postrouting-in-jumps
flush map ip6 docker-bridges nat-postrouting-out-jumps
flush chain ip6 docker-bridges filter-FORWARD
flush chain ip6 docker-bridges nat-OUTPUT
flush chain ip6 docker-bridges nat-POSTROUTING
flush chain ip6 docker-bridges nat-PREROUTING
flush chain ip6 docker-bridges nat-prerouting-and-output
flush chain ip6 docker-bridges raw-PREROUTING
table ip6 docker-bridges {
	chain filter-FORWARD {
		type filter hook forward priority 0; policy accept;
		oifname vmap @ filter-forward-in-jumps
		iifname vmap @ filter-forward-out-jumps
	}
	chain nat-OUTPUT {
		type nat hook output priority -100; policy accept;
		ip6 daddr != ::1  fib daddr type local counter jump nat-prerouting-and-output
	}
	chain nat-POSTROUTING {
		type nat hook postrouting priority 100; policy accept;
		iifname vmap @ nat-postrouting-out-jumps
		oifname vmap @ nat-postrouting-in-jumps
	}
	chain nat-PREROUTING {
		type nat hook prerouting priority -100; policy accept;
		fib daddr type local counter jump nat-prerouting-and-output
	}
	chain nat-prerouting-and-output {
		
	}
	chain raw-PREROUTING {
		type filter hook prerouting priority -300; policy accept;
	}
}
NFT
echo "--- daemon start: default bridge docker0"
apply "daemon start: default bridge docker0" <<'NFT'
table ip docker-bridges {
	map filter-forward-in-jumps {
		type ifname : verdict
	}
	map filter-forward-out-jumps {
		type ifname : verdict
	}
	map nat-postrouting-in-jumps {
		type ifname : verdict
	}
	map nat-postrouting-out-jumps {
		type ifname : verdict
	}
	chain filter-forward-in__docker0 {
		
	} ; chain filter-forward-out__docker0 {
		
	} ; chain nat-postrouting-in__docker0 {
		
	} ; chain nat-postrouting-out__docker0 {
		
	} ;
}
flush chain ip docker-bridges filter-forward-in__docker0
flush chain ip docker-bridges filter-forward-out__docker0
flush chain ip docker-bridges nat-postrouting-in__docker0
flush chain ip docker-bridges nat-postrouting-out__docker0
table ip docker-bridges {
	chain filter-forward-in__docker0 {
		
		ct state established,related counter accept
		iifname == docker0 counter accept comment ICC
		counter drop comment "UNPUBLISHED PORT DROP"
	}
	chain filter-forward-out__docker0 {
		
		ct state established,related counter accept
		counter accept comment OUTGOING
	}
	chain nat-postrouting-in__docker0 {
		
	}
	chain nat-postrouting-out__docker0 {
		
		oifname != docker0 ip saddr 172.17.0.0/16 counter masquerade comment MASQUERADE
	}
}
add element ip docker-bridges filter-forward-in-jumps { docker0 : jump filter-forward-in__docker0,  }
add element ip docker-bridges filter-forward-out-jumps { docker0 : jump filter-forward-out__docker0,  }
add element ip docker-bridges nat-postrouting-in-jumps { docker0 : jump nat-postrouting-in__docker0,  }
add element ip docker-bridges nat-postrouting-out-jumps { docker0 : jump nat-postrouting-out__docker0,  }
NFT
checkpoint "after daemon start" "ip/docker-bridges/filter-FORWARD=2 ip/docker-bridges/filter-forward-in__docker0=3 ip/docker-bridges/filter-forward-out__docker0=2 ip/docker-bridges/nat-OUTPUT=1 ip/docker-bridges/nat-POSTROUTING=2 ip/docker-bridges/nat-PREROUTING=1 ip/docker-bridges/nat-postrouting-in__docker0=0 ip/docker-bridges/nat-postrouting-out__docker0=1 ip/docker-bridges/nat-prerouting-and-output=0 ip/docker-bridges/raw-PREROUTING=0 ip6/docker-bridges/filter-FORWARD=2 ip6/docker-bridges/nat-OUTPUT=1 ip6/docker-bridges/nat-POSTROUTING=2 ip6/docker-bridges/nat-PREROUTING=1 ip6/docker-bridges/nat-prerouting-and-output=0 ip6/docker-bridges/raw-PREROUTING=0"

echo "--- network create (icc=false): ip"
apply "network create (icc=false): ip" <<'NFT'
table ip docker-bridges {
	map filter-forward-in-jumps {
		type ifname : verdict
	}
	map filter-forward-out-jumps {
		type ifname : verdict
	}
	map nat-postrouting-in-jumps {
		type ifname : verdict
	}
	map nat-postrouting-out-jumps {
		type ifname : verdict
	}
	chain filter-forward-in__br-0a1b2c3d4e5f {
		
	} ; chain filter-forward-out__br-0a1b2c3d4e5f {
		
	} ; chain nat-postrouting-in__br-0a1b2c3d4e5f {
		
	} ; chain nat-postrouting-out__br-0a1b2c3d4e5f {
		
	} ;
}
flush chain ip docker-bridges filter-forward-in__br-0a1b2c3d4e5f
flush chain ip docker-bridges filter-forward-out__br-0a1b2c3d4e5f
flush chain ip docker-bridges nat-postrouting-in__br-0a1b2c3d4e5f
flush chain ip docker-bridges nat-postrouting-out__br-0a1b2c3d4e5f
table ip docker-bridges {
	chain filter-forward-in__br-0a1b2c3d4e5f {
		
		ct state established,related counter accept
		iifname == br-0a1b2c3d4e5f counter drop comment ICC
		counter drop comment "UNPUBLISHED PORT DROP"
	}
	chain filter-forward-out__br-0a1b2c3d4e5f {
		
		ct state established,related counter accept
		counter accept comment OUTGOING
	}
	chain nat-postrouting-in__br-0a1b2c3d4e5f {
		
	}
	chain nat-postrouting-out__br-0a1b2c3d4e5f {
		
		oifname != br-0a1b2c3d4e5f ip saddr 172.18.0.0/16 counter masquerade comment MASQUERADE
	}
}
add element ip docker-bridges filter-forward-in-jumps { br-0a1b2c3d4e5f : jump filter-forward-in__br-0a1b2c3d4e5f,  }
add element ip docker-bridges filter-forward-out-jumps { br-0a1b2c3d4e5f : jump filter-forward-out__br-0a1b2c3d4e5f,  }
add element ip docker-bridges nat-postrouting-in-jumps { br-0a1b2c3d4e5f : jump nat-postrouting-in__br-0a1b2c3d4e5f,  }
add element ip docker-bridges nat-postrouting-out-jumps { br-0a1b2c3d4e5f : jump nat-postrouting-out__br-0a1b2c3d4e5f,  }
NFT
echo "--- network create (icc=false): ip6"
apply "network create (icc=false): ip6" <<'NFT'
table ip6 docker-bridges {
	map filter-forward-in-jumps {
		type ifname : verdict
	}
	map filter-forward-out-jumps {
		type ifname : verdict
	}
	map nat-postrouting-in-jumps {
		type ifname : verdict
	}
	map nat-postrouting-out-jumps {
		type ifname : verdict
	}
	chain filter-forward-in__br-0a1b2c3d4e5f {
		
	} ; chain filter-forward-out__br-0a1b2c3d4e5f {
		
	} ; chain nat-postrouting-in__br-0a1b2c3d4e5f {
		
	} ; chain nat-postrouting-out__br-0a1b2c3d4e5f {
		
	} ;
}
flush chain ip6 docker-bridges filter-forward-in__br-0a1b2c3d4e5f
flush chain ip6 docker-bridges filter-forward-out__br-0a1b2c3d4e5f
flush chain ip6 docker-bridges nat-postrouting-in__br-0a1b2c3d4e5f
flush chain ip6 docker-bridges nat-postrouting-out__br-0a1b2c3d4e5f
table ip6 docker-bridges {
	chain filter-forward-in__br-0a1b2c3d4e5f {
		
		ct state established,related counter accept
		iifname == br-0a1b2c3d4e5f icmpv6 type { nd-neighbor-solicit, nd-neighbor-advert } counter accept comment "ICMPv6 ND"
		iifname == br-0a1b2c3d4e5f counter drop comment ICC
		counter drop comment "UNPUBLISHED PORT DROP"
	}
	chain filter-forward-out__br-0a1b2c3d4e5f {
		
		ct state established,related counter accept
		counter accept comment OUTGOING
	}
	chain nat-postrouting-in__br-0a1b2c3d4e5f {
		
	}
	chain nat-postrouting-out__br-0a1b2c3d4e5f {
		
		oifname != br-0a1b2c3d4e5f ip6 saddr fd00:0:0:1::/64 counter masquerade comment MASQUERADE
	}
}
add element ip6 docker-bridges filter-forward-in-jumps { br-0a1b2c3d4e5f : jump filter-forward-in__br-0a1b2c3d4e5f,  }
add element ip6 docker-bridges filter-forward-out-jumps { br-0a1b2c3d4e5f : jump filter-forward-out__br-0a1b2c3d4e5f,  }
add element ip6 docker-bridges nat-postrouting-in-jumps { br-0a1b2c3d4e5f : jump nat-postrouting-in__br-0a1b2c3d4e5f,  }
add element ip6 docker-bridges nat-postrouting-out-jumps { br-0a1b2c3d4e5f : jump nat-postrouting-out__br-0a1b2c3d4e5f,  }
NFT
echo "--- network create --internal"
apply "network create --internal" <<'NFT'
table ip docker-bridges {
	map filter-forward-in-jumps {
		type ifname : verdict
	}
	map filter-forward-out-jumps {
		type ifname : verdict
	}
	map nat-postrouting-in-jumps {
		type ifname : verdict
	}
	map nat-postrouting-out-jumps {
		type ifname : verdict
	}
	chain filter-forward-in__br-f5e4d3c2b1a0 {
		
	} ; chain filter-forward-out__br-f5e4d3c2b1a0 {
		
	} ; chain nat-postrouting-in__br-f5e4d3c2b1a0 {
		
	} ; chain nat-postrouting-out__br-f5e4d3c2b1a0 {
		
	} ;
}
flush chain ip docker-bridges filter-forward-in__br-f5e4d3c2b1a0
flush chain ip docker-bridges filter-forward-out__br-f5e4d3c2b1a0
flush chain ip docker-bridges nat-postrouting-in__br-f5e4d3c2b1a0
flush chain ip docker-bridges nat-postrouting-out__br-f5e4d3c2b1a0
table ip docker-bridges {
	chain filter-forward-in__br-f5e4d3c2b1a0 {
		
		ct state established,related counter accept
		iifname !=  br-f5e4d3c2b1a0 counter drop comment "INTERNAL NETWORK INGRESS"
		counter accept comment ICC
	}
	chain filter-forward-out__br-f5e4d3c2b1a0 {
		
		ct state established,related counter accept
		oifname !=  br-f5e4d3c2b1a0 counter drop comment "INTERNAL NETWORK EGRESS"
	}
	chain nat-postrouting-in__br-f5e4d3c2b1a0 {
		
	}
	chain nat-postrouting-out__br-f5e4d3c2b1a0 {
		
	}
}
add element ip docker-bridges filter-forward-in-jumps { br-f5e4d3c2b1a0 : jump filter-forward-in__br-f5e4d3c2b1a0,  }
add element ip docker-bridges filter-forward-out-jumps { br-f5e4d3c2b1a0 : jump filter-forward-out__br-f5e4d3c2b1a0,  }
add element ip docker-bridges nat-postrouting-in-jumps { br-f5e4d3c2b1a0 : jump nat-postrouting-in__br-f5e4d3c2b1a0,  }
add element ip docker-bridges nat-postrouting-out-jumps { br-f5e4d3c2b1a0 : jump nat-postrouting-out__br-f5e4d3c2b1a0,  }
NFT
checkpoint "after network create" "ip/docker-bridges/filter-FORWARD=2 ip/docker-bridges/filter-forward-in__br-0a1b2c3d4e5f=3 ip/docker-bridges/filter-forward-in__br-f5e4d3c2b1a0=3 ip/docker-bridges/filter-forward-in__docker0=3 ip/docker-bridges/filter-forward-out__br-0a1b2c3d4e5f=2 ip/docker-bridges/filter-forward-out__br-f5e4d3c2b1a0=2 ip/docker-bridges/filter-forward-out__docker0=2 ip/docker-bridges/nat-OUTPUT=1 ip/docker-bridges/nat-POSTROUTING=2 ip/docker-bridges/nat-PREROUTING=1 ip/docker-bridges/nat-postrouting-in__br-0a1b2c3d4e5f=0 ip/docker-bridges/nat-postrouting-in__br-f5e4d3c2b1a0=0 ip/docker-bridges/nat-postrouting-in__docker0=0 ip/docker-bridges/nat-postrouting-out__br-0a1b2c3d4e5f=1 ip/docker-bridges/nat-postrouting-out__br-f5e4d3c2b1a0=0 ip/docker-bridges/nat-postrouting-out__docker0=1 ip/docker-bridges/nat-prerouting-and-output=0 ip/docker-bridges/raw-PREROUTING=0 ip6/docker-bridges/filter-FORWARD=2 ip6/docker-bridges/filter-forward-in__br-0a1b2c3d4e5f=4 ip6/docker-bridges/filter-forward-out__br-0a1b2c3d4e5f=2 ip6/docker-bridges/nat-OUTPUT=1 ip6/docker-bridges/nat-POSTROUTING=2 ip6/docker-bridges/nat-PREROUTING=1 ip6/docker-bridges/nat-postrouting-in__br-0a1b2c3d4e5f=0 ip6/docker-bridges/nat-postrouting-out__br-0a1b2c3d4e5f=1 ip6/docker-bridges/nat-prerouting-and-output=0 ip6/docker-bridges/raw-PREROUTING=0"

echo "--- container start: endpoint on docker0"
apply "container start: endpoint on docker0" <<'NFT'
table ip docker-bridges {
	map filter-forward-in-jumps {
		type ifname : verdict
	}
	map filter-forward-out-jumps {
		type ifname : verdict
	}
	map nat-postrouting-in-jumps {
		type ifname : verdict
	}
	map nat-postrouting-out-jumps {
		type ifname : verdict
	}
	chain raw-PREROUTING {
		type filter hook prerouting priority -300; policy accept;
	} ;
}
flush chain ip docker-bridges raw-PREROUTING
table ip docker-bridges {
	chain raw-PREROUTING {
		type filter hook prerouting priority -300; policy accept;
		ip daddr 172.17.0.2 iifname != { docker0 ,  } counter drop comment "DROP DIRECT ACCESS"
	}
}
NFT
echo "--- container start: -p 8080:80 -p 127.0.0.1:8081:80 -p 5353:53/udp"
apply "container start: -p 8080:80 -p 127.0.0.1:8081:80 -p 5353:53/udp" <<'NFT'
table ip docker-bridges {
	map filter-forward-in-jumps {
		type ifname : verdict
	}
	map filter-forward-out-jumps {
		type ifname : verdict
	}
	map nat-postrouting-in-jumps {
		type ifname : verdict
	}
	map nat-postrouting-out-jumps {
		type ifname : verdict
	}
	chain filter-forward-in__docker0 {
		
	} ; chain nat-prerouting-and-output {
		
	} ; chain raw-PREROUTING {
		type filter hook prerouting priority -300; policy accept;
	} ;
}
flush chain ip docker-bridges filter-forward-in__docker0
flush chain ip docker-bridges nat-prerouting-and-output
flush chain ip docker-bridges raw-PREROUTING
table ip docker-bridges {
	chain filter-forward-in__docker0 {
		
		ct state established,related counter accept
		iifname == docker0 counter accept comment ICC
		ip daddr 172.17.0.2 tcp dport 80 counter accept
		ip daddr 172.17.0.2 udp dport 53 counter accept
		counter drop comment "UNPUBLISHED PORT DROP"
	}
	chain nat-prerouting-and-output {
		
		iifname != docker0    tcp dport 8080 counter dnat to 172.17.0.2:80 comment DNAT
		iifname != docker0   ip daddr 127.0.0.1  tcp dport 8081 counter dnat to 172.17.0.2:80 comment DNAT
		iifname != docker0    udp dport 5353 counter dnat to 172.17.0.2:53 comment DNAT
	}
	chain raw-PREROUTING {
		type filter hook prerouting priority -300; policy accept;
		ip daddr 172.17.0.2 iifname != { docker0 ,  } counter drop comment "DROP DIRECT ACCESS"
		iifname != lo ip daddr 127.0.0.1 tcp dport 8081 counter drop comment "DROP REMOTE LOOPBACK"
	}
}
NFT
echo "--- container start: endpoint on the user-defined network"
apply "container start: endpoint on the user-defined network" <<'NFT'
table ip docker-bridges {
	map filter-forward-in-jumps {
		type ifname : verdict
	}
	map filter-forward-out-jumps {
		type ifname : verdict
	}
	map nat-postrouting-in-jumps {
		type ifname : verdict
	}
	map nat-postrouting-out-jumps {
		type ifname : verdict
	}
	chain raw-PREROUTING {
		type filter hook prerouting priority -300; policy accept;
	} ;
}
flush chain ip docker-bridges raw-PREROUTING
table ip docker-bridges {
	chain raw-PREROUTING {
		type filter hook prerouting priority -300; policy accept;
		ip daddr 172.17.0.2 iifname != { docker0 ,  } counter drop comment "DROP DIRECT ACCESS"
		iifname != lo ip daddr 127.0.0.1 tcp dport 8081 counter drop comment "DROP REMOTE LOOPBACK"
		ip daddr 172.18.0.2 iifname != { br-0a1b2c3d4e5f ,  } counter drop comment "DROP DIRECT ACCESS"
	}
}
NFT
echo "--- container start: IPv6 endpoint"
apply "container start: IPv6 endpoint" <<'NFT'
table ip6 docker-bridges {
	map filter-forward-in-jumps {
		type ifname : verdict
	}
	map filter-forward-out-jumps {
		type ifname : verdict
	}
	map nat-postrouting-in-jumps {
		type ifname : verdict
	}
	map nat-postrouting-out-jumps {
		type ifname : verdict
	}
	chain raw-PREROUTING {
		type filter hook prerouting priority -300; policy accept;
	} ;
}
flush chain ip6 docker-bridges raw-PREROUTING
table ip6 docker-bridges {
	chain raw-PREROUTING {
		type filter hook prerouting priority -300; policy accept;
		ip6 daddr fd00:0:0:1::2 iifname != { br-0a1b2c3d4e5f ,  } counter drop comment "DROP DIRECT ACCESS"
	}
}
NFT
echo "--- container start: -p 8443:443 (ip)"
apply "container start: -p 8443:443 (ip)" <<'NFT'
table ip docker-bridges {
	map filter-forward-in-jumps {
		type ifname : verdict
	}
	map filter-forward-out-jumps {
		type ifname : verdict
	}
	map nat-postrouting-in-jumps {
		type ifname : verdict
	}
	map nat-postrouting-out-jumps {
		type ifname : verdict
	}
	chain filter-forward-in__br-0a1b2c3d4e5f {
		
	} ; chain nat-prerouting-and-output {
		
	} ;
}
flush chain ip docker-bridges filter-forward-in__br-0a1b2c3d4e5f
flush chain ip docker-bridges nat-prerouting-and-output
table ip docker-bridges {
	chain filter-forward-in__br-0a1b2c3d4e5f {
		
		ct state established,related counter accept
		iifname == br-0a1b2c3d4e5f ip daddr 172.18.0.2 tcp dport 443 ct original ip daddr != 172.18.0.2 counter accept
		iifname == br-0a1b2c3d4e5f counter drop comment ICC
		ip daddr 172.18.0.2 tcp dport 443 counter accept
		counter drop comment "UNPUBLISHED PORT DROP"
	}
	chain nat-prerouting-and-output {
		
		iifname != docker0    tcp dport 8080 counter dnat to 172.17.0.2:80 comment DNAT
		iifname != docker0   ip daddr 127.0.0.1  tcp dport 8081 counter dnat to 172.17.0.2:80 comment DNAT
		iifname != docker0    udp dport 5353 counter dnat to 172.17.0.2:53 comment DNAT
		iifname != br-0a1b2c3d4e5f    tcp dport 8443 counter dnat to 172.18.0.2:443 comment DNAT
	}
}
NFT
echo "--- container start: -p 8443:443 (ip6)"
apply "container start: -p 8443:443 (ip6)" <<'NFT'
table ip6 docker-bridges {
	map filter-forward-in-jumps {
		type ifname : verdict
	}
	map filter-forward-out-jumps {
		type ifname : verdict
	}
	map nat-postrouting-in-jumps {
		type ifname : verdict
	}
	map nat-postrouting-out-jumps {
		type ifname : verdict
	}
	chain filter-forward-in__br-0a1b2c3d4e5f {
		
	} ; chain nat-prerouting-and-output {
		
	} ;
}
flush chain ip6 docker-bridges filter-forward-in__br-0a1b2c3d4e5f
flush chain ip6 docker-bridges nat-prerouting-and-output
table ip6 docker-bridges {
	chain filter-forward-in__br-0a1b2c3d4e5f {
		
		ct state established,related counter accept
		iifname == br-0a1b2c3d4e5f icmpv6 type { nd-neighbor-solicit, nd-neighbor-advert } counter accept comment "ICMPv6 ND"
		iifname == br-0a1b2c3d4e5f ip6 daddr fd00:0:0:1::2 tcp dport 443 ct original ip6 daddr != fd00:0:0:1::2 counter accept
		iifname == br-0a1b2c3d4e5f counter drop comment ICC
		ip6 daddr fd00:0:0:1::2 tcp dport 443 counter accept
		counter drop comment "UNPUBLISHED PORT DROP"
	}
	chain nat-prerouting-and-output {
		
		iifname != br-0a1b2c3d4e5f  ip6 saddr != fe80::/10   tcp dport 8443 counter dnat to [fd00:0:0:1::2]:443 comment DNAT
	}
}
NFT
echo "--- container start: embedded DNS (table ip docker-dns)"
apply "container start: embedded DNS (table ip docker-dns)" <<'NFT'
table ip docker-dns {
	chain dns-dnat {
		type nat hook output priority -100; policy accept;
	} ; chain dns-snat {
		type nat hook postrouting priority 100; policy accept;
	} ;
}
flush table ip docker-dns
flush chain ip docker-dns dns-dnat
flush chain ip docker-dns dns-snat
table ip docker-dns {
	chain dns-dnat {
		type nat hook output priority -100; policy accept;
		ip daddr 127.0.0.11 udp dport 53 counter dnat to 127.0.0.11:41053
		ip daddr 127.0.0.11 tcp dport 53 counter dnat to 127.0.0.11:37011
	}
	chain dns-snat {
		type nat hook postrouting priority 100; policy accept;
		ip saddr 127.0.0.11 udp sport 41053 counter snat to :53
		ip saddr 127.0.0.11 tcp sport 37011 counter snat to :53
	}
}
NFT
checkpoint "after container start" "ip/docker-bridges/filter-FORWARD=2 ip/docker-bridges/filter-forward-in__br-0a1b2c3d4e5f=5 ip/docker-bridges/filter-forward-in__br-f5e4d3c2b1a0=3 ip/docker-bridges/filter-forward-in__docker0=5 ip/docker-bridges/filter-forward-out__br-0a1b2c3d4e5f=2 ip/docker-bridges/filter-forward-out__br-f5e4d3c2b1a0=2 ip/docker-bridges/filter-forward-out__docker0=2 ip/docker-bridges/nat-OUTPUT=1 ip/docker-bridges/nat-POSTROUTING=2 ip/docker-bridges/nat-PREROUTING=1 ip/docker-bridges/nat-postrouting-in__br-0a1b2c3d4e5f=0 ip/docker-bridges/nat-postrouting-in__br-f5e4d3c2b1a0=0 ip/docker-bridges/nat-postrouting-in__docker0=0 ip/docker-bridges/nat-postrouting-out__br-0a1b2c3d4e5f=1 ip/docker-bridges/nat-postrouting-out__br-f5e4d3c2b1a0=0 ip/docker-bridges/nat-postrouting-out__docker0=1 ip/docker-bridges/nat-prerouting-and-output=4 ip/docker-bridges/raw-PREROUTING=3 ip/docker-dns/dns-dnat=2 ip/docker-dns/dns-snat=2 ip6/docker-bridges/filter-FORWARD=2 ip6/docker-bridges/filter-forward-in__br-0a1b2c3d4e5f=6 ip6/docker-bridges/filter-forward-out__br-0a1b2c3d4e5f=2 ip6/docker-bridges/nat-OUTPUT=1 ip6/docker-bridges/nat-POSTROUTING=2 ip6/docker-bridges/nat-PREROUTING=1 ip6/docker-bridges/nat-postrouting-in__br-0a1b2c3d4e5f=0 ip6/docker-bridges/nat-postrouting-out__br-0a1b2c3d4e5f=1 ip6/docker-bridges/nat-prerouting-and-output=1 ip6/docker-bridges/raw-PREROUTING=1"

echo "--- container stop: ports on docker0"
apply "container stop: ports on docker0" <<'NFT'
table ip docker-bridges {
	map filter-forward-in-jumps {
		type ifname : verdict
	}
	map filter-forward-out-jumps {
		type ifname : verdict
	}
	map nat-postrouting-in-jumps {
		type ifname : verdict
	}
	map nat-postrouting-out-jumps {
		type ifname : verdict
	}
	chain filter-forward-in__docker0 {
		
	} ; chain nat-prerouting-and-output {
		
	} ; chain raw-PREROUTING {
		type filter hook prerouting priority -300; policy accept;
	} ;
}
flush chain ip docker-bridges filter-forward-in__docker0
flush chain ip docker-bridges nat-prerouting-and-output
flush chain ip docker-bridges raw-PREROUTING
table ip docker-bridges {
	chain filter-forward-in__docker0 {
		
		ct state established,related counter accept
		iifname == docker0 counter accept comment ICC
		counter drop comment "UNPUBLISHED PORT DROP"
	}
	chain nat-prerouting-and-output {
		
		iifname != br-0a1b2c3d4e5f    tcp dport 8443 counter dnat to 172.18.0.2:443 comment DNAT
	}
	chain raw-PREROUTING {
		type filter hook prerouting priority -300; policy accept;
		ip daddr 172.17.0.2 iifname != { docker0 ,  } counter drop comment "DROP DIRECT ACCESS"
		ip daddr 172.18.0.2 iifname != { br-0a1b2c3d4e5f ,  } counter drop comment "DROP DIRECT ACCESS"
	}
}
NFT
echo "--- container stop: endpoint on docker0"
apply "container stop: endpoint on docker0" <<'NFT'
table ip docker-bridges {
	map filter-forward-in-jumps {
		type ifname : verdict
	}
	map filter-forward-out-jumps {
		type ifname : verdict
	}
	map nat-postrouting-in-jumps {
		type ifname : verdict
	}
	map nat-postrouting-out-jumps {
		type ifname : verdict
	}
	chain raw-PREROUTING {
		type filter hook prerouting priority -300; policy accept;
	} ;
}
flush chain ip docker-bridges raw-PREROUTING
table ip docker-bridges {
	chain raw-PREROUTING {
		type filter hook prerouting priority -300; policy accept;
		ip daddr 172.18.0.2 iifname != { br-0a1b2c3d4e5f ,  } counter drop comment "DROP DIRECT ACCESS"
	}
}
NFT
echo "--- container stop: ports (ip)"
apply "container stop: ports (ip)" <<'NFT'
table ip docker-bridges {
	map filter-forward-in-jumps {
		type ifname : verdict
	}
	map filter-forward-out-jumps {
		type ifname : verdict
	}
	map nat-postrouting-in-jumps {
		type ifname : verdict
	}
	map nat-postrouting-out-jumps {
		type ifname : verdict
	}
	chain filter-forward-in__br-0a1b2c3d4e5f {
		
	} ; chain nat-prerouting-and-output {
		
	} ;
}
flush chain ip docker-bridges filter-forward-in__br-0a1b2c3d4e5f
flush chain ip docker-bridges nat-prerouting-and-output
table ip docker-bridges {
	chain filter-forward-in__br-0a1b2c3d4e5f {
		
		ct state established,related counter accept
		iifname == br-0a1b2c3d4e5f counter drop comment ICC
		counter drop comment "UNPUBLISHED PORT DROP"
	}
	chain nat-prerouting-and-output {
		
	}
}
NFT
echo "--- container stop: ports (ip6)"
apply "container stop: ports (ip6)" <<'NFT'
table ip6 docker-bridges {
	map filter-forward-in-jumps {
		type ifname : verdict
	}
	map filter-forward-out-jumps {
		type ifname : verdict
	}
	map nat-postrouting-in-jumps {
		type ifname : verdict
	}
	map nat-postrouting-out-jumps {
		type ifname : verdict
	}
	chain filter-forward-in__br-0a1b2c3d4e5f {
		
	} ; chain nat-prerouting-and-output {
		
	} ;
}
flush chain ip6 docker-bridges filter-forward-in__br-0a1b2c3d4e5f
flush chain ip6 docker-bridges nat-prerouting-and-output
table ip6 docker-bridges {
	chain filter-forward-in__br-0a1b2c3d4e5f {
		
		ct state established,related counter accept
		iifname == br-0a1b2c3d4e5f icmpv6 type { nd-neighbor-solicit, nd-neighbor-advert } counter accept comment "ICMPv6 ND"
		iifname == br-0a1b2c3d4e5f counter drop comment ICC
		counter drop comment "UNPUBLISHED PORT DROP"
	}
	chain nat-prerouting-and-output {
		
	}
}
NFT
echo "--- container stop: endpoint (ip)"
apply "container stop: endpoint (ip)" <<'NFT'
table ip docker-bridges {
	map filter-forward-in-jumps {
		type ifname : verdict
	}
	map filter-forward-out-jumps {
		type ifname : verdict
	}
	map nat-postrouting-in-jumps {
		type ifname : verdict
	}
	map nat-postrouting-out-jumps {
		type ifname : verdict
	}
	chain raw-PREROUTING {
		type filter hook prerouting priority -300; policy accept;
	} ;
}
flush chain ip docker-bridges raw-PREROUTING
table ip docker-bridges {
	chain raw-PREROUTING {
		type filter hook prerouting priority -300; policy accept;
	}
}
NFT
echo "--- container stop: endpoint (ip6)"
apply "container stop: endpoint (ip6)" <<'NFT'
table ip6 docker-bridges {
	map filter-forward-in-jumps {
		type ifname : verdict
	}
	map filter-forward-out-jumps {
		type ifname : verdict
	}
	map nat-postrouting-in-jumps {
		type ifname : verdict
	}
	map nat-postrouting-out-jumps {
		type ifname : verdict
	}
	chain raw-PREROUTING {
		type filter hook prerouting priority -300; policy accept;
	} ;
}
flush chain ip6 docker-bridges raw-PREROUTING
table ip6 docker-bridges {
	chain raw-PREROUTING {
		type filter hook prerouting priority -300; policy accept;
	}
}
NFT
echo "--- the container namespace is gone: remove its DNS table"
apply "the container namespace is gone: remove its DNS table" <<'NFT'
delete table ip docker-dns
NFT
checkpoint "after container stop" "ip/docker-bridges/filter-FORWARD=2 ip/docker-bridges/filter-forward-in__br-0a1b2c3d4e5f=3 ip/docker-bridges/filter-forward-in__br-f5e4d3c2b1a0=3 ip/docker-bridges/filter-forward-in__docker0=3 ip/docker-bridges/filter-forward-out__br-0a1b2c3d4e5f=2 ip/docker-bridges/filter-forward-out__br-f5e4d3c2b1a0=2 ip/docker-bridges/filter-forward-out__docker0=2 ip/docker-bridges/nat-OUTPUT=1 ip/docker-bridges/nat-POSTROUTING=2 ip/docker-bridges/nat-PREROUTING=1 ip/docker-bridges/nat-postrouting-in__br-0a1b2c3d4e5f=0 ip/docker-bridges/nat-postrouting-in__br-f5e4d3c2b1a0=0 ip/docker-bridges/nat-postrouting-in__docker0=0 ip/docker-bridges/nat-postrouting-out__br-0a1b2c3d4e5f=1 ip/docker-bridges/nat-postrouting-out__br-f5e4d3c2b1a0=0 ip/docker-bridges/nat-postrouting-out__docker0=1 ip/docker-bridges/nat-prerouting-and-output=0 ip/docker-bridges/raw-PREROUTING=0 ip6/docker-bridges/filter-FORWARD=2 ip6/docker-bridges/filter-forward-in__br-0a1b2c3d4e5f=4 ip6/docker-bridges/filter-forward-out__br-0a1b2c3d4e5f=2 ip6/docker-bridges/nat-OUTPUT=1 ip6/docker-bridges/nat-POSTROUTING=2 ip6/docker-bridges/nat-PREROUTING=1 ip6/docker-bridges/nat-postrouting-in__br-0a1b2c3d4e5f=0 ip6/docker-bridges/nat-postrouting-out__br-0a1b2c3d4e5f=1 ip6/docker-bridges/nat-prerouting-and-output=0 ip6/docker-bridges/raw-PREROUTING=0"

echo "--- network rm (ip)"
apply "network rm (ip)" <<'NFT'
table ip docker-bridges {
	map filter-forward-in-jumps {
		type ifname : verdict
	}
	map filter-forward-out-jumps {
		type ifname : verdict
	}
	map nat-postrouting-in-jumps {
		type ifname : verdict
	}
	map nat-postrouting-out-jumps {
		type ifname : verdict
	}

}
delete element ip docker-bridges filter-forward-in-jumps { br-0a1b2c3d4e5f,  }
delete element ip docker-bridges filter-forward-out-jumps { br-0a1b2c3d4e5f,  }
delete element ip docker-bridges nat-postrouting-in-jumps { br-0a1b2c3d4e5f,  }
delete element ip docker-bridges nat-postrouting-out-jumps { br-0a1b2c3d4e5f,  }
delete chain ip docker-bridges nat-postrouting-out__br-0a1b2c3d4e5f
delete chain ip docker-bridges nat-postrouting-in__br-0a1b2c3d4e5f
delete chain ip docker-bridges filter-forward-out__br-0a1b2c3d4e5f
delete chain ip docker-bridges filter-forward-in__br-0a1b2c3d4e5f
table ip docker-bridges {
}
NFT
echo "--- network rm (ip6)"
apply "network rm (ip6)" <<'NFT'
table ip6 docker-bridges {
	map filter-forward-in-jumps {
		type ifname : verdict
	}
	map filter-forward-out-jumps {
		type ifname : verdict
	}
	map nat-postrouting-in-jumps {
		type ifname : verdict
	}
	map nat-postrouting-out-jumps {
		type ifname : verdict
	}

}
delete element ip6 docker-bridges filter-forward-in-jumps { br-0a1b2c3d4e5f,  }
delete element ip6 docker-bridges filter-forward-out-jumps { br-0a1b2c3d4e5f,  }
delete element ip6 docker-bridges nat-postrouting-in-jumps { br-0a1b2c3d4e5f,  }
delete element ip6 docker-bridges nat-postrouting-out-jumps { br-0a1b2c3d4e5f,  }
delete chain ip6 docker-bridges nat-postrouting-out__br-0a1b2c3d4e5f
delete chain ip6 docker-bridges nat-postrouting-in__br-0a1b2c3d4e5f
delete chain ip6 docker-bridges filter-forward-out__br-0a1b2c3d4e5f
delete chain ip6 docker-bridges filter-forward-in__br-0a1b2c3d4e5f
table ip6 docker-bridges {
}
NFT
echo "--- network rm --internal"
apply "network rm --internal" <<'NFT'
table ip docker-bridges {
	map filter-forward-in-jumps {
		type ifname : verdict
	}
	map filter-forward-out-jumps {
		type ifname : verdict
	}
	map nat-postrouting-in-jumps {
		type ifname : verdict
	}
	map nat-postrouting-out-jumps {
		type ifname : verdict
	}

}
delete element ip docker-bridges filter-forward-in-jumps { br-f5e4d3c2b1a0,  }
delete element ip docker-bridges filter-forward-out-jumps { br-f5e4d3c2b1a0,  }
delete element ip docker-bridges nat-postrouting-in-jumps { br-f5e4d3c2b1a0,  }
delete element ip docker-bridges nat-postrouting-out-jumps { br-f5e4d3c2b1a0,  }
delete chain ip docker-bridges nat-postrouting-out__br-f5e4d3c2b1a0
delete chain ip docker-bridges nat-postrouting-in__br-f5e4d3c2b1a0
delete chain ip docker-bridges filter-forward-out__br-f5e4d3c2b1a0
delete chain ip docker-bridges filter-forward-in__br-f5e4d3c2b1a0
table ip docker-bridges {
}
NFT
checkpoint "after network rm" "ip/docker-bridges/filter-FORWARD=2 ip/docker-bridges/filter-forward-in__docker0=3 ip/docker-bridges/filter-forward-out__docker0=2 ip/docker-bridges/nat-OUTPUT=1 ip/docker-bridges/nat-POSTROUTING=2 ip/docker-bridges/nat-PREROUTING=1 ip/docker-bridges/nat-postrouting-in__docker0=0 ip/docker-bridges/nat-postrouting-out__docker0=1 ip/docker-bridges/nat-prerouting-and-output=0 ip/docker-bridges/raw-PREROUTING=0 ip6/docker-bridges/filter-FORWARD=2 ip6/docker-bridges/nat-OUTPUT=1 ip6/docker-bridges/nat-POSTROUTING=2 ip6/docker-bridges/nat-PREROUTING=1 ip6/docker-bridges/nat-prerouting-and-output=0 ip6/docker-bridges/raw-PREROUTING=0"

echo "--- daemon start: table ip docker-bridges"
apply "daemon start: table ip docker-bridges" <<'NFT'
table ip docker-bridges {
	map filter-forward-in-jumps {
		type ifname : verdict
	}
	map filter-forward-out-jumps {
		type ifname : verdict
	}
	map nat-postrouting-in-jumps {
		type ifname : verdict
	}
	map nat-postrouting-out-jumps {
		type ifname : verdict
	}
	chain filter-FORWARD {
		type filter hook forward priority 0; policy accept;
	} ; chain nat-OUTPUT {
		type nat hook output priority -100; policy accept;
	} ; chain nat-POSTROUTING {
		type nat hook postrouting priority 100; policy accept;
	} ; chain nat-PREROUTING {
		type nat hook prerouting priority -100; policy accept;
	} ; chain nat-prerouting-and-output {
		
	} ; chain raw-PREROUTING {
		type filter hook prerouting priority -300; policy accept;
	} ;
}
flush table ip docker-bridges
flush map ip docker-bridges filter-forward-in-jumps
flush map ip docker-bridges filter-forward-out-jumps
flush map ip docker-bridges nat-postrouting-in-jumps
flush map ip docker-bridges nat-postrouting-out-jumps
flush chain ip docker-bridges filter-FORWARD
flush chain ip docker-bridges nat-OUTPUT
flush chain ip docker-bridges nat-POSTROUTING
flush chain ip docker-bridges nat-PREROUTING
flush chain ip docker-bridges nat-prerouting-and-output
flush chain ip docker-bridges raw-PREROUTING
table ip docker-bridges {
	chain filter-FORWARD {
		type filter hook forward priority 0; policy accept;
		oifname vmap @ filter-forward-in-jumps
		iifname vmap @ filter-forward-out-jumps
	}
	chain nat-OUTPUT {
		type nat hook output priority -100; policy accept;
		ip daddr != 127.0.0.1/8  fib daddr type local counter jump nat-prerouting-and-output
	}
	chain nat-POSTROUTING {
		type nat hook postrouting priority 100; policy accept;
		iifname vmap @ nat-postrouting-out-jumps
		oifname vmap @ nat-postrouting-in-jumps
	}
	chain nat-PREROUTING {
		type nat hook prerouting priority -100; policy accept;
		fib daddr type local counter jump nat-prerouting-and-output
	}
	chain nat-prerouting-and-output {
		
	}
	chain raw-PREROUTING {
		type filter hook prerouting priority -300; policy accept;
	}
}
NFT
echo "--- daemon start: table ip6 docker-bridges"
apply "daemon start: table ip6 docker-bridges" <<'NFT'
table ip6 docker-bridges {
	map filter-forward-in-jumps {
		type ifname : verdict
	}
	map filter-forward-out-jumps {
		type ifname : verdict
	}
	map nat-postrouting-in-jumps {
		type ifname : verdict
	}
	map nat-postrouting-out-jumps {
		type ifname : verdict
	}
	chain filter-FORWARD {
		type filter hook forward priority 0; policy accept;
	} ; chain nat-OUTPUT {
		type nat hook output priority -100; policy accept;
	} ; chain nat-POSTROUTING {
		type nat hook postrouting priority 100; policy accept;
	} ; chain nat-PREROUTING {
		type nat hook prerouting priority -100; policy accept;
	} ; chain nat-prerouting-and-output {
		
	} ; chain raw-PREROUTING {
		type filter hook prerouting priority -300; policy accept;
	} ;
}
flush table ip6 docker-bridges
flush map ip6 docker-bridges filter-forward-in-jumps
flush map ip6 docker-bridges filter-forward-out-jumps
flush map ip6 docker-bridges nat-postrouting-in-jumps
flush map ip6 docker-bridges nat-postrouting-out-jumps
flush chain ip6 docker-bridges filter-FORWARD
flush chain ip6 docker-bridges nat-OUTPUT
flush chain ip6 docker-bridges nat-POSTROUTING
flush chain ip6 docker-bridges nat-PREROUTING
flush chain ip6 docker-bridges nat-prerouting-and-output
flush chain ip6 docker-bridges raw-PREROUTING
table ip6 docker-bridges {
	chain filter-FORWARD {
		type filter hook forward priority 0; policy accept;
		oifname vmap @ filter-forward-in-jumps
		iifname vmap @ filter-forward-out-jumps
	}
	chain nat-OUTPUT {
		type nat hook output priority -100; policy accept;
		ip6 daddr != ::1  fib daddr type local counter jump nat-prerouting-and-output
	}
	chain nat-POSTROUTING {
		type nat hook postrouting priority 100; policy accept;
		iifname vmap @ nat-postrouting-out-jumps
		oifname vmap @ nat-postrouting-in-jumps
	}
	chain nat-PREROUTING {
		type nat hook prerouting priority -100; policy accept;
		fib daddr type local counter jump nat-prerouting-and-output
	}
	chain nat-prerouting-and-output {
		
	}
	chain raw-PREROUTING {
		type filter hook prerouting priority -300; policy accept;
	}
}
NFT
echo "--- daemon start: default bridge docker0"
apply "daemon start: default bridge docker0" <<'NFT'
table ip docker-bridges {
	map filter-forward-in-jumps {
		type ifname : verdict
	}
	map filter-forward-out-jumps {
		type ifname : verdict
	}
	map nat-postrouting-in-jumps {
		type ifname : verdict
	}
	map nat-postrouting-out-jumps {
		type ifname : verdict
	}
	chain filter-forward-in__docker0 {
		
	} ; chain filter-forward-out__docker0 {
		
	} ; chain nat-postrouting-in__docker0 {
		
	} ; chain nat-postrouting-out__docker0 {
		
	} ;
}
flush chain ip docker-bridges filter-forward-in__docker0
flush chain ip docker-bridges filter-forward-out__docker0
flush chain ip docker-bridges nat-postrouting-in__docker0
flush chain ip docker-bridges nat-postrouting-out__docker0
table ip docker-bridges {
	chain filter-forward-in__docker0 {
		
		ct state established,related counter accept
		iifname == docker0 counter accept comment ICC
		counter drop comment "UNPUBLISHED PORT DROP"
	}
	chain filter-forward-out__docker0 {
		
		ct state established,related counter accept
		counter accept comment OUTGOING
	}
	chain nat-postrouting-in__docker0 {
		
	}
	chain nat-postrouting-out__docker0 {
		
		oifname != docker0 ip saddr 172.17.0.0/16 counter masquerade comment MASQUERADE
	}
}
add element ip docker-bridges filter-forward-in-jumps { docker0 : jump filter-forward-in__docker0,  }
add element ip docker-bridges filter-forward-out-jumps { docker0 : jump filter-forward-out__docker0,  }
add element ip docker-bridges nat-postrouting-in-jumps { docker0 : jump nat-postrouting-in__docker0,  }
add element ip docker-bridges nat-postrouting-out-jumps { docker0 : jump nat-postrouting-out__docker0,  }
NFT
checkpoint "after daemon restart" "ip/docker-bridges/filter-FORWARD=2 ip/docker-bridges/filter-forward-in__docker0=3 ip/docker-bridges/filter-forward-out__docker0=2 ip/docker-bridges/nat-OUTPUT=1 ip/docker-bridges/nat-POSTROUTING=2 ip/docker-bridges/nat-PREROUTING=1 ip/docker-bridges/nat-postrouting-in__docker0=0 ip/docker-bridges/nat-postrouting-out__docker0=1 ip/docker-bridges/nat-prerouting-and-output=0 ip/docker-bridges/raw-PREROUTING=0 ip6/docker-bridges/filter-FORWARD=2 ip6/docker-bridges/nat-OUTPUT=1 ip6/docker-bridges/nat-POSTROUTING=2 ip6/docker-bridges/nat-PREROUTING=1 ip6/docker-bridges/nat-prerouting-and-output=0 ip6/docker-bridges/raw-PREROUTING=0"

echo "docker29-replay-nftables: $NAPPLY nft -f - calls, $NFIND findings"
[ "$NFIND" -eq 0 ]
