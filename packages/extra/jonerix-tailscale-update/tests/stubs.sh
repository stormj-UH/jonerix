# Stub Tailscale world for tests/run.sh (sourced, mksh).
#
# mkpair DIR VERSION [PAD_KB] writes a fake tailscale CLI and tailscaled
# of VERSION into DIR.  The fake daemon lives in files under $W/daemon:
#   up        present while the daemon "runs" and answers
#   version   the version it runs
#   state     the backend state it keeps across restarts (like its state dir)
#   key       its node key
# and per-version behaviour, keyed by the version the daemon runs:
#   $W/no-start-V        a restart leaves the daemon down
#   $W/lose-state-V      starting V turns the kept state into NeedsLogin
#   $W/override-state-V  V reports this state (nothing kept)
#   $W/override-key-V    V reports this node key (nothing kept)
# The CLI's `update --yes` follows $W/update-mode: ok, half, fail, hang,
# slow, same.  Every CLI call is appended to $W/cli-calls.

mkpair() { # DIR VERSION [PAD_KB]
    _dir=$1
    _v=$2
    _pad=${3:-0}
    mkdir -p "$_dir"
    {
        print '#!/bin/mksh'
        print "# stub tailscale CLI $_v"
        print "V=$_v"
        cat <<'EOF'
W=${TSU_TEST_WORLD:?}
print -r -- "$V $*" >> "$W/cli-calls"
sock=
while :; do
    case ${1-} in
        --socket=*) sock=${1#--socket=}; shift ;;
        *) break ;;
    esac
done
replace() { # NAME: install $W/new/NAME next to this script as NAME.new, then rename
    cp "$W/new/$1" "${0%/*}/$1.new" && chmod 755 "${0%/*}/$1.new" &&
        mv -f "${0%/*}/$1.new" "${0%/*}/$1"
}
partial() { # NAME: leave half of NAME.new behind, as an interrupted extraction does
    head -c 2048 "$W/new/$1" > "${0%/*}/$1.new"
}
case "$*" in
version)
    print "$V"
    print "  long version: $V-tstub"
    ;;
"version --upstream --json")
    if [ -e "$W/upstream-slow" ]; then
        : > "$W/upstream-started"
        sleep 2
    fi
    if [ -e "$W/upstream-fail" ]; then
        print -u2 "fetching upstream version: network is down"
        exit 1
    fi
    printf '{\n\t"majorMinorPatch": "%s",\n\t"short": "%s",\n\t"long": "%s-tstub",\n\t"upstream": "%s"\n}\n' \
        "$V" "$V" "$V" "$(cat "$W/upstream")"
    ;;
"status --json --peers=false")
    if [ ! -e "$W/daemon/up" ] || [ "$sock" != "$W/sock" ]; then
        print -u2 "failed to connect to local tailscaled; it doesn't appear to be running"
        exit 1
    fi
    dv=$(cat "$W/daemon/version")
    [ -e "$W/status-hang-$dv" ] && sleep "$(cat "$W/status-hang-$dv")"
    st=$(cat "$W/daemon/state")
    key=$(cat "$W/daemon/key")
    [ -e "$W/override-state-$dv" ] && st=$(cat "$W/override-state-$dv")
    [ -e "$W/override-key-$dv" ] && key=$(cat "$W/override-key-$dv")
    printf '{\n  "Version": "%s-tstub",\n  "TUN": false,\n  "BackendState": "%s",\n' "$dv" "$st"
    printf '  "HaveNodeKey": true,\n  "AuthURL": "",\n  "TailscaleIPs": null,\n'
    printf '  "Self": {\n    "ID": "n1",\n    "PublicKey": "%s",\n    "HostName": "stub",\n' "$key"
    printf '    "Capabilities": {\n      "x": true\n    },\n    "Online": true\n  },\n'
    printf '  "Health": [],\n  "MagicDNSSuffix": "",\n  "Peer": null,\n  "User": null\n}\n'
    ;;
"update --yes")
    read -r _st < /proc/$$/stat 2> /dev/null && set -- ${_st##*") "} && print -r -- "$4" > "$W/updater-sid"
    print -r -- "${XDG_CACHE_HOME:-unset} ${HOME:-unset}" > "$W/updater-env"
    mkdir -p "$XDG_CACHE_HOME/tailscale-update" && : > "$XDG_CACHE_HOME/tailscale-update/download.tgz"
    mode=$(cat "$W/update-mode" 2> /dev/null)
    case ${mode:-ok} in
        ok) replace tailscale && replace tailscaled && print "Updated ${0%/*}/tailscale" ;;
        half) replace tailscale; partial tailscaled; print -u2 "extracting tailscaled: unexpected EOF"; exit 1 ;;
        fail) print -u2 "download failed: connection reset"; exit 1 ;;
        hang) replace tailscale; partial tailscaled; sleep 30 ;;
        slow) replace tailscale; : > "$W/updater-started"; sleep 3; replace tailscaled ;;
        same) print "already running stable version $V; no update needed" ;;
    esac
    ;;
*)
    print -u2 "stub tailscale: unexpected arguments: $*"
    exit 64
    ;;
esac
EOF
        _i=0
        while [ "$_i" -lt "$_pad" ]; do
            # 1 KiB of comment per line
            printf '#%01023d\n' 0
            _i=$((_i + 1))
        done
    } > "$_dir/tailscale"
    {
        print '#!/bin/mksh'
        print "# stub tailscaled $_v"
        print "V=$_v"
        cat <<'EOF'
case ${1-} in
--version) print "$V"; print "  long version: $V-tstub" ;;
*) print -u2 "stub tailscaled: unexpected arguments: $*"; exit 64 ;;
esac
EOF
        _i=0
        while [ "$_i" -lt "$_pad" ]; do
            printf '#%01023d\n' 0
            _i=$((_i + 1))
        done
    } > "$_dir/tailscaled"
    chmod 755 "$_dir/tailscale" "$_dir/tailscaled"
}

# The restart seam: "restarts" the fake daemon from TSU_BINDIR/tailscaled.
mkrestart() { # FILE
    cat > "$1" <<'EOF'
#!/bin/mksh
W=${TSU_TEST_WORLD:?}
print restart >> "$W/calls"
rm -f "$W/daemon/up"
v=$("$TSU_BINDIR/tailscaled" --version 2> /dev/null | head -n 1)
[ -n "$v" ] || exit 1
# Like rc-service: the start can "succeed" and the daemon die at once.
[ -e "$W/no-start-$v" ] && exit 0
print -r -- "$v" > "$W/daemon/version"
[ -e "$W/lose-state-$v" ] && print NeedsLogin > "$W/daemon/state"
: > "$W/daemon/up"
EOF
    chmod 755 "$1"
}

# A TSU_HEALTH seam over the same fake daemon: "STATE NODEKEY VERSION".
mkhealth() { # FILE
    cat > "$1" <<'EOF'
#!/bin/mksh
W=${TSU_TEST_WORLD:?}
print health >> "$W/calls"
[ -e "$W/daemon/up" ] || exit 1
dv=$(cat "$W/daemon/version")
st=$(cat "$W/daemon/state")
key=$(cat "$W/daemon/key")
[ -e "$W/override-state-$dv" ] && st=$(cat "$W/override-state-$dv")
[ -e "$W/override-key-$dv" ] && key=$(cat "$W/override-key-$dv")
print -r -- "$st $key $dv-tstub"
EOF
    chmod 755 "$1"
}

mklogger() { # FILE: records what would go to syslog
    cat > "$1" <<'EOF'
#!/bin/mksh
print -r -- "$*" >> "${TSU_TEST_WORLD:?}/syslog"
EOF
    chmod 755 "$1"
}
