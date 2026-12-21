#!/bin/sh
# docker29-replay-iptables.sh - what Docker Engine 29 does to the firewall
# through iptables and ip6tables (its default "iptables" firewall backend).
#
# The command sequences are those of Moby at tag docker-v29.10.2
# (Apache-2.0), files daemon/libnetwork/iptables/iptables.go,
# daemon/libnetwork/drivers/bridge/internal/iptabler/*.go,
# daemon/libnetwork/firewall_linux.go and daemon/libnetwork/resolver_unix.go.
# Each shell function below carries the name of the Go function it
# follows. Like dockerd, every call passes --wait, probes with -C before
# it adds or deletes, and treats any output from a change as an error.
#
# Replayed, in this order:
#   1. daemon start: old chains removed, DOCKER* chains, nat jump rules,
#      FORWARD policy DROP, DOCKER-USER, the default bridge docker0
#   2. a user-defined IPv4+IPv6 network with inter-container
#      communication disabled, and an --internal network
#   3. container start on docker0 with -p 8080:80, -p 127.0.0.1:8081:80
#      and -p 5353:53/udp; container start on the user-defined network
#      with -p 8443:443 on IPv4 and IPv6; the embedded DNS rules
#   4. container stop (ports and endpoints removed) and network removal
#   5. daemon restart over its own rules
#
# The script keeps a model of the rules and chains that must exist. A
# finding is: a change dockerd needs that fails or prints something, a -C
# probe whose answer disagrees with the model, a -D of an absent rule
# that does not fail with iptables' "Bad rule" message, a rule count
# from -S that differs from the model at a checkpoint, or a FORWARD
# policy that is no longer DROP at a checkpoint.
#
# Needs root and nf_tables. It flushes nothing itself, but it creates and
# removes Docker's chains: run it in a scratch network namespace.
#
#   IPTABLES, IP6TABLES   binaries under test (default: from PATH)
#   REPLAY_LOG            file that receives every command, status, output
#   REPLAY_IPV6=0         skip everything that needs ip6tables
#
# Exit status: 0 when there is no finding, 1 otherwise.
set -u

IPT4=${IPTABLES:-iptables}
IPT6=${IP6TABLES:-ip6tables}
LOG=${REPLAY_LOG:-/dev/null}
WANT6=${REPLAY_IPV6:-1}

TMP=${TMPDIR:-/tmp}/docker29-ipt.$$
mkdir -p "$TMP" || exit 2
trap 'rm -rf "$TMP"' EXIT
RULES=$TMP/rules      # one line per rule the kernel must hold: V|table|chain|spec
CHAINS=$TMP/chains    # one line per user chain: V|table|name
: > "$RULES"; : > "$CHAINS"; : > "$LOG"

V=4
NCMD=0
NFIND=0
RC=0
OUT=

finding() {
    NFIND=$((NFIND + 1))
    printf 'FINDING %s\n' "$*"
    printf 'FINDING %s\n' "$*" >> "$LOG"
}

bin() { if [ "$V" = 6 ]; then printf '%s' "$IPT6"; else printf '%s' "$IPT4"; fi; }
name() { if [ "$V" = 6 ]; then printf ip6tables; else printf iptables; fi; }

# IPTable.raw
raw() {
    NCMD=$((NCMD + 1))
    OUT=$("$(bin)" --wait "$@" 2>&1); RC=$?
    printf '%s --wait %s\n    rc=%s %s\n' "$(name)" "$*" "$RC" "$OUT" >> "$LOG"
}

# IPTable.RawCombinedOutput: an error when the command fails or prints.
must() {
    raw "$@"
    if [ "$RC" -ne 0 ] || [ -n "$OUT" ]; then
        finding "$(name) $* : exit $RC, output: ${OUT:-<none>} (dockerd needs exit 0 and no output)"
        return 1
    fi
    return 0
}

in_model() { grep -Fxq -- "$1" "$RULES"; }
model_add_tail() { printf '%s\n' "$1" >> "$RULES"; }
model_add_head() { { printf '%s\n' "$1"; cat "$RULES"; } > "$RULES.n" && mv "$RULES.n" "$RULES"; }
model_del() { grep -Fxv -- "$1" "$RULES" > "$RULES.n"; mv "$RULES.n" "$RULES"; }
chain_known() { grep -Fxq -- "$V|$1|$2" "$CHAINS"; }
is_builtin() {
    case $1 in INPUT|FORWARD|OUTPUT|PREROUTING|POSTROUTING) return 0 ;; esac
    return 1
}

# IPTable.Exists: true when -C exits 0. The answer must agree with the model.
exists() {
    _et=$1; _ec=$2; shift 2
    raw -t "$_et" -C "$_ec" "$@"
    if in_model "$V|$_et|$_ec|$*"; then
        [ "$RC" -eq 0 ] || finding "$(name) -t $_et -C $_ec $* : exit $RC ($OUT) but the rule was added and never deleted"
    else
        [ "$RC" -ne 0 ] || finding "$(name) -t $_et -C $_ec $* : exit 0 but no such rule was added"
    fi
    [ "$RC" -eq 0 ]
}

# Rule.Append / Rule.Insert / Rule.Delete
rule_append() {
    _rt=$1; _rc=$2; shift 2
    exists "$_rt" "$_rc" "$@" && return 0
    must -t "$_rt" -A "$_rc" "$@" && model_add_tail "$V|$_rt|$_rc|$*"
}
rule_insert() {
    _rt=$1; _rc=$2; shift 2
    exists "$_rt" "$_rc" "$@" && return 0
    must -t "$_rt" -I "$_rc" "$@" && model_add_head "$V|$_rt|$_rc|$*"
}
rule_delete() {
    _rt=$1; _rc=$2; shift 2
    exists "$_rt" "$_rc" "$@" || return 0
    must -t "$_rt" -D "$_rc" "$@" && model_del "$V|$_rt|$_rc|$*"
}
# programChainRule / appendOrDelChainRule (iptabler.go); first argument 1 = enable
program_chain_rule() { _pe=$1; shift; if [ "$_pe" = 1 ]; then rule_insert "$@"; else rule_delete "$@"; fi; }
append_or_del()      { _ae=$1; shift; if [ "$_ae" = 1 ]; then rule_append "$@"; else rule_delete "$@"; fi; }

# A -D whose rule is absent: dockerd's isRuleNotFoundError looks for this text.
delete_absent() {
    _dt=$1; _dc=$2; shift 2
    raw -t "$_dt" -D "$_dc" "$@"
    if [ "$RC" -eq 0 ]; then
        finding "$(name) -t $_dt -D $_dc $* : exit 0 for a rule that does not exist"
    else
        case $OUT in
        *"Bad rule (does a matching rule exist in that chain?)"*) ;;
        *) finding "$(name) -t $_dt -D $_dc $* : message is not iptables' 'Bad rule (does a matching rule exist in that chain?)': $OUT" ;;
        esac
    fi
}

# IPTable.NewChain
new_chain() {
    _nc=$1; _nt=$2
    raw -t "$_nt" -n -L "$_nc"
    if chain_known "$_nt" "$_nc"; then
        [ "$RC" -eq 0 ] || finding "$(name) -t $_nt -n -L $_nc : exit $RC but the chain exists"
    else
        [ "$RC" -ne 0 ] || finding "$(name) -t $_nt -n -L $_nc : exit 0 but the chain was never created"
    fi
    if [ "$RC" -ne 0 ]; then
        must -t "$_nt" -N "$_nc" && printf '%s\n' "$V|$_nt|$_nc" >> "$CHAINS"
    fi
}

# IPTable.EnsureJumpRule / IPTable.DeleteJumpRule
delete_jump_rule() {
    _jt=$1; _jf=$2; _jto=$3; shift 3
    if [ $# -gt 0 ]; then _jspec="$* -j $_jto"; else _jspec="-j $_jto"; fi
    if exists "$_jt" "$_jf" "$@" -j "$_jto"; then
        must -t "$_jt" -D "$_jf" "$@" -j "$_jto" && model_del "$V|$_jt|$_jf|$_jspec"
    fi
}
ensure_jump_rule() {
    _et2=$1; _ef2=$2; _eto2=$3; shift 3
    delete_jump_rule "$_et2" "$_ef2" "$_eto2" "$@"
    if [ $# -gt 0 ]; then _espec="$* -j $_eto2"; else _espec="-j $_eto2"; fi
    must -t "$_et2" -I "$_ef2" "$@" -j "$_eto2" && model_add_head "$V|$_et2|$_ef2|$_espec"
}

# One of the unconditional deletes in ChainInfo.Remove. Errors are ignored
# by dockerd; the status must still say what happened. MODEL_SPEC, when
# set, is the spelling under which the same rule was added.
MODEL_SPEC=
try_delete() {
    _tt=$1; _tc=$2; shift 2
    raw -t "$_tt" -D "$_tc" "$@"
    _tk="$V|$_tt|$_tc|${MODEL_SPEC:-$*}"; MODEL_SPEC=
    if [ $# -gt 0 ] && in_model "$_tk"; then
        if [ "$RC" -eq 0 ]; then model_del "$_tk"
        else finding "$(name) -t $_tt -D $_tc $* : exit $RC ($OUT) but the rule exists"; fi
    else
        [ "$RC" -ne 0 ] || finding "$(name) -t $_tt -D $_tc $* : exit 0, nothing should have been deleted"
    fi
}

loopback() { if [ "$V" = 6 ]; then printf '::1/128'; else printf '127.0.0.0/8'; fi; }

# ChainInfo.Remove
chain_remove() {
    _xc=$1; _xt=$2
    if [ "$_xt" = nat ]; then
        try_delete nat PREROUTING -m addrtype --dst-type LOCAL -j "$_xc"
        MODEL_SPEC="-m addrtype --dst-type LOCAL -j $_xc ! --dst $(loopback)"
        try_delete nat OUTPUT -m addrtype --dst-type LOCAL ! --dst "$(loopback)" -j "$_xc"
        try_delete nat OUTPUT -m addrtype --dst-type LOCAL -j "$_xc"
        try_delete nat PREROUTING
        try_delete nat OUTPUT
    fi
    flush_and_delete_chain "$_xc" "$_xt"
}

# -F then -X of one chain, both checked against the model.
flush_and_delete_chain() {
    _fc=$1; _ft=$2
    raw -t "$_ft" -F "$_fc"
    if chain_known "$_ft" "$_fc"; then
        [ "$RC" -eq 0 ] || finding "$(name) -t $_ft -F $_fc : exit $RC ($OUT) but the chain exists"
        grep -Fv -- "$V|$_ft|$_fc|" "$RULES" > "$RULES.n"; mv "$RULES.n" "$RULES"
    else
        [ "$RC" -ne 0 ] || finding "$(name) -t $_ft -F $_fc : exit 0 for a chain that does not exist"
    fi
    raw -t "$_ft" -X "$_fc"
    if chain_known "$_ft" "$_fc"; then
        if grep -F -- "$V|$_ft|" "$RULES" | grep -Eq -- "-j $_fc( |\$)"; then
            [ "$RC" -ne 0 ] || finding "$(name) -t $_ft -X $_fc : exit 0 although a rule still jumps to the chain"
        else
            [ "$RC" -eq 0 ] || finding "$(name) -t $_ft -X $_fc : exit $RC ($OUT) but the chain exists and is unused"
        fi
        if [ "$RC" -eq 0 ]; then
            grep -Fxv -- "$V|$_ft|$_fc" "$CHAINS" > "$CHAINS.n"; mv "$CHAINS.n" "$CHAINS"
        fi
    else
        [ "$RC" -ne 0 ] || finding "$(name) -t $_ft -X $_fc : exit 0 for a chain that does not exist"
    fi
}

# removeIPChains (network.go)
remove_ip_chains() {
    rule_delete filter FORWARD -j DOCKER-ISOLATION        # IPTable.ProgramRule, action Delete
    rule_delete filter FORWARD -j DOCKER-INGRESS
    chain_remove DOCKER nat
    chain_remove DOCKER-FORWARD filter
    chain_remove DOCKER-BRIDGE filter
    chain_remove DOCKER filter
    chain_remove DOCKER-CT filter
    chain_remove DOCKER-INTERNAL filter
    chain_remove DOCKER-ISOLATION-STAGE-1 filter
    chain_remove DOCKER-ISOLATION-STAGE-2 filter
    chain_remove DOCKER-ISOLATION filter
    chain_remove DOCKER-INGRESS filter
    chain_remove DOCKER-INGRESS nat
}

# addNATJumpRules (network.go); $1 = hairpin, $2 = enable
add_nat_jump_rules() {
    if [ "$2" = 1 ]; then op=rule_append; else op=rule_delete; fi
    $op nat PREROUTING -m addrtype --dst-type LOCAL -j DOCKER
    if [ "$1" = 1 ]; then
        $op nat OUTPUT -m addrtype --dst-type LOCAL -j DOCKER
    else
        $op nat OUTPUT -m addrtype --dst-type LOCAL -j DOCKER ! --dst "$(loopback)"
    fi
}

# deleteLegacyTopLevelRules (iptabler.go)
delete_legacy_top_level_rules() {
    set4=docker-ext-bridges-v4; [ "$V" = 6 ] && set4=docker-ext-bridges-v6
    delete_jump_rule filter FORWARD DOCKER -m set --match-set "$set4" dst
    delete_jump_rule filter FORWARD DOCKER-ISOLATION-STAGE-1
    delete_jump_rule filter FORWARD ACCEPT -m set --match-set "$set4" dst -m conntrack --ctstate RELATED,ESTABLISHED
}

# setupIPChains (iptabler.go); $1 = hairpin
setup_ip_chains() {
    new_chain DOCKER nat
    new_chain DOCKER filter
    new_chain DOCKER-FORWARD filter
    new_chain DOCKER-BRIDGE filter
    new_chain DOCKER-CT filter
    new_chain DOCKER-INTERNAL filter
    add_nat_jump_rules "$1" 1
    ensure_jump_rule filter FORWARD DOCKER-FORWARD
    ensure_jump_rule filter DOCKER-FORWARD DOCKER-BRIDGE
    ensure_jump_rule filter DOCKER-FORWARD DOCKER-INTERNAL
    ensure_jump_rule filter DOCKER-FORWARD DOCKER-CT
    delete_legacy_top_level_rules
}

# NewIptabler (iptabler.go); $1 = hairpin
new_iptabler() {
    V=4
    remove_ip_chains
    setup_ip_chains "$1"
    if [ "$WANT6" = 1 ]; then
        V=6
        raw -t filter -n -L FORWARD
        [ "$RC" -eq 0 ] || finding "ip6tables -t filter -n -L FORWARD : exit $RC ($OUT); dockerd takes this as 'ip6_tables is missing'"
        remove_ip_chains
        setup_ip_chains "$1"
    fi
    V=4
}

# IPTable.HasPolicy, as the cleaner reads it; $1 says when
forward_policy_is_drop() {
    raw -t filter -L FORWARD
    case $(printf '%s\n' "$OUT" | sed -n 1p) in
    *"policy DROP"*) ;;
    *) finding "$1: $(name) -t filter -L FORWARD : first line does not say 'policy DROP': $(printf '%s\n' "$OUT" | sed -n 1p)" ;;
    esac
}

# Iptabler.FilterForwardDrop
DROP4=0
DROP6=0
filter_forward_drop() {
    must -t filter -P FORWARD DROP && eval "DROP$V=1"
    forward_policy_is_drop "right after -P FORWARD DROP"
}

# setupUserChain (firewall_linux.go)
setup_user_chain() {
    new_chain DOCKER-USER filter
    ensure_jump_rule filter FORWARD DOCKER-USER
}

# deleteLegacyFilterRules (network.go); $1 = bridge
delete_legacy_filter_rules() {
    rule_delete filter FORWARD -o "$1" -j DOCKER
    rule_delete filter FORWARD -o "$1" -m conntrack --ctstate RELATED,ESTABLISHED -j ACCEPT
    rule_delete filter FORWARD -i "$1" ! -o "$1" -j ACCEPT
    rule_delete filter FORWARD -i "$1" -j ACCEPT
    rule_delete filter FORWARD -i "$1" -o "$1" -j ACCEPT
    rule_delete filter FORWARD -i "$1" -o "$1" -j DROP
}

# setIcc (network.go); bridge, icc, internal, insert
set_icc() {
    if [ "$4" = 1 ] && [ "$2" = 1 ] && [ "$3" = 1 ]; then
        rule_append filter DOCKER-FORWARD -i "$1" -o "$1" -j ACCEPT
    else
        rule_delete filter DOCKER-FORWARD -i "$1" -o "$1" -j ACCEPT
    fi
    if [ "$4" = 1 ] && [ "$2" = 0 ]; then
        rule_append filter DOCKER-FORWARD -i "$1" -o "$1" -j DROP
    else
        rule_delete filter DOCKER-FORWARD -i "$1" -o "$1" -j DROP
    fi
}

# setICMPv6ND (network.go); bridge, enable
set_icmpv6_nd() {
    for ty in 135 136; do
        append_or_del "$2" filter DOCKER -i "$1" -o "$1" -p icmpv6 --icmpv6-type "$ty" -j ACCEPT
    done
}

# setupNonInternalNetworkRules (network.go); bridge, prefix, icc, hairpin, enable
setup_non_internal_network_rules() {
    br=$1; prefix=$2; icc=$3; hp=$4; en=$5
    # config.Masquerade is true and the gateway mode is nat
    program_chain_rule "$en" nat POSTROUTING -s "$prefix" ! -o "$br" -j MASQUERADE
    if [ "$en" = 1 ] && [ "$hp" = 1 ]; then hpen=1; else hpen=0; fi
    program_chain_rule "$hpen" nat POSTROUTING -m addrtype --src-type LOCAL -o "$br" -j MASQUERADE
    set_icc "$br" "$icc" 0 "$en"
    if [ "$V" = 6 ]; then
        if [ "$en" = 1 ] && [ "$icc" = 0 ]; then nd=1; else nd=0; fi
        set_icmpv6_nd "$br" "$nd"
    fi
    if [ "$icc" = 1 ]; then
        append_or_del "$en" filter DOCKER-FORWARD -i "$br" -j ACCEPT
    else
        append_or_del "$en" filter DOCKER-FORWARD -i "$br" ! -o "$br" -j ACCEPT
    fi
}

# setupInternalNetworkRules (network.go); bridge, prefix, icc, insert
setup_internal_network_rules() {
    if [ "$V" = 4 ]; then
        program_chain_rule "$4" filter DOCKER-INTERNAL -i "$1" ! -d "$2" -j DROP
        program_chain_rule "$4" filter DOCKER-INTERNAL -o "$1" ! -s "$2" -j DROP
    else
        program_chain_rule "$4" filter DOCKER-INTERNAL -i "$1" ! -o "$1" ! -d "$2" -j DROP
        program_chain_rule "$4" filter DOCKER-INTERNAL ! -i "$1" -o "$1" ! -s "$2" -j DROP
    fi
    set_icc "$1" "$3" 1 "$4"
}

# network.setupIPTables for one address family (network.go);
# bridge, prefix, icc, internal, hairpin
network_setup() {
    br=$1; prefix=$2; icc=$3; internal=$4; hp=$5
    if [ "$internal" = 1 ]; then
        setup_internal_network_rules "$br" "$prefix" "$icc" 1
        delete_legacy_filter_rules "$br"
    else
        setup_non_internal_network_rules "$br" "$prefix" "$icc" "$hp" 1
        delete_legacy_filter_rules "$br"
        rule_append filter DOCKER ! -i "$br" -o "$br" -j DROP                 # setDefaultForwardRule
        rule_append filter DOCKER-CT -o "$br" -m conntrack --ctstate RELATED,ESTABLISHED -j ACCEPT
        rule_append filter DOCKER-BRIDGE -o "$br" -j DOCKER
    fi
}

# network.DelNetworkLevelRules: the clean-up functions, in registration order
network_teardown() {
    br=$1; prefix=$2; icc=$3; internal=$4; hp=$5
    if [ "$internal" = 1 ]; then
        setup_internal_network_rules "$br" "$prefix" "$icc" 0
    else
        setup_non_internal_network_rules "$br" "$prefix" "$icc" "$hp" 0
        rule_delete filter DOCKER ! -i "$br" -o "$br" -j DROP
        rule_delete filter DOCKER-CT -o "$br" -m conntrack --ctstate RELATED,ESTABLISHED -j ACCEPT
        rule_delete filter DOCKER-BRIDGE -o "$br" -j DOCKER
    fi
}

# network.filterDirectAccess (endpoint.go); bridge, endpoint address, enable
filter_direct_access() {
    append_or_del "$3" raw PREROUTING -d "$2" ! -i "$1" -j DROP
}

# network.setPerPortIptables (port.go);
# bridge, icc, hairpin, proto, host address, host port, container address, container port, enable
set_per_port() {
    br=$1; icc=$2; hp=$3; proto=$4; hostip=$5; hport=$6; cip=$7; cport=$8; en=$9
    # filterPortMappedOnLoopback: IPv4 loopback host addresses only
    case $hostip in
    127.*)
        append_or_del 0 raw PREROUTING -p "$proto" -d "$hostip" --dport "$hport" -i loopback0 -j ACCEPT
        append_or_del "$en" raw PREROUTING -p "$proto" -d "$hostip" --dport "$hport" ! -i lo -j DROP
        ;;
    esac
    # dropLegacyFilterDirectAccess
    append_or_del 0 raw PREROUTING -p "$proto" -d "$cip" --dport "$cport" ! -i "$br" -j DROP
    # setPerPortNAT
    case $hostip in 0.0.0.0|::) dst=0/0 ;; *) dst=$hostip ;; esac
    case $cip in *:*) to="[$cip]:$cport" ;; *) to="$cip:$cport" ;; esac
    set -- -p "$proto" -d "$dst" --dport "$hport" -j DNAT --to-destination "$to"
    [ "$hp" = 1 ] || set -- "$@" ! -i "$br"
    [ "$V" = 6 ] && set -- "$@" ! -s fe80::/10
    append_or_del "$en" nat DOCKER "$@"
    if [ "$hp" = 1 ] && [ "$en" = 1 ]; then mq=1; else mq=0; fi
    append_or_del "$mq" nat POSTROUTING -p "$proto" -s "$cip" -d "$cip" --dport "$cport" -j MASQUERADE
    # setPerPortForwarding
    program_chain_rule "$en" filter DOCKER ! -i "$br" -o "$br" -p "$proto" -d "$cip" --dport "$cport" -j ACCEPT
    # setPerPortHairpinForwarding
    if [ "$icc" = 0 ]; then
        program_chain_rule "$en" filter DOCKER -i "$br" -o "$br" -p "$proto" -d "$cip" --dport "$cport" \
            -m conntrack ! --ctorigdst "$cip" -j ACCEPT
    fi
}

# Resolver.setupIptablesNAT (resolver_unix.go): run by dockerd inside the
# container's network namespace, with the host's iptables binary.
resolver_setup() {
    rip=127.0.0.11
    if exists nat OUTPUT -d "$rip" -j DOCKER_OUTPUT; then
        must -t nat -F DOCKER_OUTPUT
    else
        must -t nat -N DOCKER_OUTPUT && printf '%s\n' "$V|nat|DOCKER_OUTPUT" >> "$CHAINS"
        must -t nat -I OUTPUT -d "$rip" -j DOCKER_OUTPUT && model_add_head "$V|nat|OUTPUT|-d $rip -j DOCKER_OUTPUT"
    fi
    if exists nat POSTROUTING -d "$rip" -j DOCKER_POSTROUTING; then
        must -t nat -F DOCKER_POSTROUTING
    else
        must -t nat -N DOCKER_POSTROUTING && printf '%s\n' "$V|nat|DOCKER_POSTROUTING" >> "$CHAINS"
        must -t nat -I POSTROUTING -d "$rip" -j DOCKER_POSTROUTING && model_add_head "$V|nat|POSTROUTING|-d $rip -j DOCKER_POSTROUTING"
    fi
    must -t nat -I DOCKER_OUTPUT -d "$rip" -p udp --dport 53 -j DNAT --to-destination "$rip:41053" \
        && model_add_head "$V|nat|DOCKER_OUTPUT|-d $rip -p udp --dport 53 -j DNAT --to-destination $rip:41053"
    must -t nat -I DOCKER_POSTROUTING -s "$rip" -p udp --sport 41053 -j SNAT --to-source :53 \
        && model_add_head "$V|nat|DOCKER_POSTROUTING|-s $rip -p udp --sport 41053 -j SNAT --to-source :53"
    must -t nat -I DOCKER_OUTPUT -d "$rip" -p tcp --dport 53 -j DNAT --to-destination "$rip:37011" \
        && model_add_head "$V|nat|DOCKER_OUTPUT|-d $rip -p tcp --dport 53 -j DNAT --to-destination $rip:37011"
    must -t nat -I DOCKER_POSTROUTING -s "$rip" -p tcp --sport 37011 -j SNAT --to-source :53 \
        && model_add_head "$V|nat|DOCKER_POSTROUTING|-s $rip -p tcp --sport 37011 -j SNAT --to-source :53"
}

# Compare what -S reports with the model: same number of rules in every
# table, and every user chain of the model declared.
checkpoint() {
    label=$1
    for V in 4 6; do
        [ "$V" = 6 ] && [ "$WANT6" != 1 ] && continue
        for t in filter nat raw; do
            raw -t "$t" -S
            if [ "$RC" -ne 0 ]; then
                # A table nothing was ever added to may not exist yet.
                want=$(grep -c -F -- "$V|$t|" "$RULES")
                [ "$want" -eq 0 ] || finding "checkpoint $label: $(name) -t $t -S : exit $RC ($OUT)"
                continue
            fi
            got=$(printf '%s\n' "$OUT" | grep -c '^-A ')
            want=$(grep -c -F -- "$V|$t|" "$RULES")
            [ "$got" -eq "$want" ] || finding "checkpoint $label: $(name) -t $t -S lists $got rules, the model has $want"
            grep -F -- "$V|$t|" "$CHAINS" | while IFS='|' read -r _v _t cname; do
                printf '%s\n' "$OUT" | grep -Fxq -- "-N $cname" \
                    || echo "checkpoint $label: $(name) -t $t -S does not declare chain $cname"
            done > "$TMP/missing"
            while IFS= read -r m; do finding "$m"; done < "$TMP/missing"
        done
    done
    # The FORWARD policy dockerd set must survive every later rule change.
    if [ "$DROP4" = 1 ]; then V=4; forward_policy_is_drop "checkpoint $label"; fi
    if [ "$DROP6" = 1 ]; then V=6; forward_policy_is_drop "checkpoint $label"; fi
    V=4
    printf '%-34s %3d rules, %2d user chains in the model\n' "checkpoint $label:" \
        "$(wc -l < "$RULES" | tr -d ' ')" "$(wc -l < "$CHAINS" | tr -d ' ')"
}

HAIRPIN=0            # userland-proxy is on by default
BR0=docker0;   NET0=172.17.0.0/16;  C0=172.17.0.2
BR1=br-0a1b2c3d4e5f; NET1=172.18.0.0/16; C1=172.18.0.2
NET1V6=fd00:0:0:1::/64; C1V6=fd00:0:0:1::2
BR2=br-f5e4d3c2b1a0; NET2=172.19.0.0/16

# $1 = 1 when the daemon had to turn IP forwarding on (first start)
daemon_start() {
    new_iptabler "$HAIRPIN"
    if [ "$1" = 1 ]; then
        V=4; filter_forward_drop              # setupIPv4Forwarding
        if [ "$WANT6" = 1 ]; then V=6; filter_forward_drop; fi
    fi
    V=4; setup_user_chain                     # setupPlatformFirewall
    if [ "$WANT6" = 1 ]; then V=6; setup_user_chain; fi
    V=4; network_setup "$BR0" "$NET0" 1 0 "$HAIRPIN"   # the default bridge has no IPv6 prefix
}

echo "=== 1. daemon start ==="
daemon_start 1
checkpoint "after daemon start"
cp "$RULES" "$TMP/rules.started"; cp "$CHAINS" "$TMP/chains.started"

echo "=== 2. docker network create (icc=false, IPv4+IPv6), and an --internal network ==="
V=4; network_setup "$BR1" "$NET1" 0 0 "$HAIRPIN"
if [ "$WANT6" = 1 ]; then V=6; network_setup "$BR1" "$NET1V6" 0 0 "$HAIRPIN"; fi
V=4; network_setup "$BR2" "$NET2" 1 1 "$HAIRPIN"
checkpoint "after network create"
cp "$RULES" "$TMP/rules.networks"

echo "=== 3. container start with published ports ==="
V=4
filter_direct_access "$BR0" "$C0" 1                                   # AddEndpoint
set_per_port "$BR0" 1 "$HAIRPIN" tcp 0.0.0.0 8080 "$C0" 80 1          # -p 8080:80
set_per_port "$BR0" 1 "$HAIRPIN" tcp 127.0.0.1 8081 "$C0" 80 1        # -p 127.0.0.1:8081:80
set_per_port "$BR0" 1 "$HAIRPIN" udp 0.0.0.0 5353 "$C0" 53 1          # -p 5353:53/udp
filter_direct_access "$BR1" "$C1" 1
set_per_port "$BR1" 0 "$HAIRPIN" tcp 0.0.0.0 8443 "$C1" 443 1         # -p 8443:443
resolver_setup                                                        # embedded DNS of the user-defined network
if [ "$WANT6" = 1 ]; then
    V=6
    filter_direct_access "$BR1" "$C1V6" 1
    set_per_port "$BR1" 0 "$HAIRPIN" tcp :: 8443 "$C1V6" 443 1
fi
V=4
checkpoint "after container start"

echo "=== 4. container stop, network rm ==="
V=4
set_per_port "$BR0" 1 "$HAIRPIN" tcp 0.0.0.0 8080 "$C0" 80 0
set_per_port "$BR0" 1 "$HAIRPIN" tcp 127.0.0.1 8081 "$C0" 80 0
set_per_port "$BR0" 1 "$HAIRPIN" udp 0.0.0.0 5353 "$C0" 53 0
filter_direct_access "$BR0" "$C0" 0                                   # DelEndpoint
set_per_port "$BR1" 0 "$HAIRPIN" tcp 0.0.0.0 8443 "$C1" 443 0
filter_direct_access "$BR1" "$C1" 0
if [ "$WANT6" = 1 ]; then
    V=6
    set_per_port "$BR1" 0 "$HAIRPIN" tcp :: 8443 "$C1V6" 443 0
    filter_direct_access "$BR1" "$C1V6" 0
fi
# The DNS chains lived in the container's namespace and go away with it;
# here they are taken out by hand.
V=4
try_delete nat OUTPUT -d 127.0.0.11 -j DOCKER_OUTPUT
try_delete nat POSTROUTING -d 127.0.0.11 -j DOCKER_POSTROUTING
flush_and_delete_chain DOCKER_OUTPUT nat
flush_and_delete_chain DOCKER_POSTROUTING nat
# A second delete of a rule that is gone, as two racing daemons would issue.
delete_absent nat DOCKER -p tcp -d 0/0 --dport 8080 -j DNAT --to-destination "$C0:80" ! -i "$BR0"
delete_absent filter DOCKER ! -i "$BR0" -o "$BR0" -p tcp -d "$C0" --dport 80 -j ACCEPT
sort "$RULES" > "$TMP/a"; sort "$TMP/rules.networks" > "$TMP/b"
cmp -s "$TMP/a" "$TMP/b" || finding "model: rules after container stop differ from the rules before container start"
checkpoint "after container stop"
V=4; network_teardown "$BR1" "$NET1" 0 0 "$HAIRPIN"
if [ "$WANT6" = 1 ]; then V=6; network_teardown "$BR1" "$NET1V6" 0 0 "$HAIRPIN"; fi
V=4; network_teardown "$BR2" "$NET2" 1 1 "$HAIRPIN"
sort "$RULES" > "$TMP/a"; sort "$TMP/rules.started" > "$TMP/b"
cmp -s "$TMP/a" "$TMP/b" || finding "model: rules after network rm differ from the rules after daemon start"
checkpoint "after network rm"

echo "=== 5. daemon restart ==="
daemon_start 0
sort "$RULES" > "$TMP/a"; sort "$TMP/rules.started" > "$TMP/b"
cmp -s "$TMP/a" "$TMP/b" || finding "model: rules after a restart differ from the rules after the first start"
checkpoint "after daemon restart"

echo "docker29-replay-iptables: $NCMD commands, $NFIND findings"
[ "$NFIND" -eq 0 ]
