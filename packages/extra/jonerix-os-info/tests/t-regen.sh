#!/bin/sh
# regen.sh and the hooks: fresh install, repeat runs, the upgrade that
# jpkg-conform performs (new os-release, then regen.sh), hand edits,
# files regen.sh never wrote, bad input, removal. Everything happens in a
# temporary DEST_ROOT; SH names the shell to test (default sh).
set -u
PKG=$(cd "$(dirname "$0")/.." && pwd)
SH=${SH:-sh}
T=$(mktemp -d "${TMPDIR:-/tmp}/os-info-test.XXXXXX")
trap 'rm -rf "$T"' EXIT
pass=0 failn=0
ok() { pass=$((pass + 1)); }
fail() { failn=$((failn + 1)); echo "FAIL [$SH]: $*" >&2; }
eq() { if [ "$2" = "$3" ]; then ok; else fail "$1: expected [$2] got [$3]"; fi; }
check() { _d=$1; shift; if "$@"; then ok; else fail "$_d"; fi; }

R=$T/root
setup() {
    rm -rf "$R"
    mkdir -p "$R/etc" "$R/share/jonerix-os-info"
    cp "$PKG"/*.tmpl "$PKG/regen.sh" "$R/share/jonerix-os-info/"
    osr "$1"
}
osr() { printf 'NAME="jonerix"\nID=jonerix\nVERSION_ID=%s\nPRETTY_NAME="jonerix %s"\n' "$1" "$1" > "$R/etc/os-release"; }
regen() { DEST_ROOT=$R "$SH" "$R/share/jonerix-os-info/regen.sh" >"$T/out" 2>"$T/err"; }
snap() { (cd "$R" && for f in etc/lsb-release etc/jonerix-release etc/system-release-cpe etc/issue etc/issue.net var/lib/jonerix-os-info/shipped.sha256; do
    [ -f "$f" ] && cksum < "$f"; done; ls -l etc/system-release 2>/dev/null | sed 's/.*-> //'); }

# 1. fresh install
setup 1.2.4e
regen; eq "fresh: status" 0 $?
eq "fresh: quiet" "" "$(cat "$T/err")"
eq "lsb-release" 'DISTRIB_ID=jonerix
DISTRIB_RELEASE=1.2.4e
DISTRIB_CODENAME=jonerix
DISTRIB_DESCRIPTION="jonerix 1.2.4e"' "$(cat "$R/etc/lsb-release")"
eq "jonerix-release" "jonerix release 1.2.4e" "$(cat "$R/etc/jonerix-release")"
eq "system-release-cpe" "cpe:/o:jonerix:jonerix:1.2.4e" "$(cat "$R/etc/system-release-cpe")"
eq "issue keeps the agetty escapes" 'jonerix 1.2.4e \r \l' "$(head -n 1 "$R/etc/issue")"
eq "issue.net has no agetty escape" 'jonerix 1.2.4e' "$(head -n 1 "$R/etc/issue.net")"
eq "system-release symlink" jonerix-release "$(readlink "$R/etc/system-release")"
eq "six records" 6 "$(wc -l < "$R/var/lib/jonerix-os-info/shipped.sha256" | tr -d ' ')"
for f in lsb-release jonerix-release system-release-cpe issue issue.net; do
    eq "$f mode" "-rw-r--r--" "$(ls -l "$R/etc/$f" | cut -c1-10)"
done

# 2. a repeat run changes nothing
before=$(snap)
regen; eq "repeat: status" 0 $?
eq "repeat: identical" "$before" "$(snap)"
eq "repeat: no leftovers" "" "$( (ls -a "$R/etc"; ls -a "$R/var/lib/jonerix-os-info") | grep '\.tmp\.' )"

# 3. the release upgrade: jpkg-conform installs the new os-release, then
#    runs regen.sh with /bin/sh; every file follows, under a caller's set -eu
osr 1.2.5
"$SH" -c 'set -eu; DEST_ROOT=$1 /bin/sh "$1/share/jonerix-os-info/regen.sh"; echo "caller went on"' sh "$R" >"$T/out" 2>"$T/err"
eq "upgrade: caller status" 0 $?
check "upgrade: caller went on" grep -q "caller went on" "$T/out"
eq "upgrade: lsb-release" "DISTRIB_RELEASE=1.2.5" "$(grep RELEASE= "$R/etc/lsb-release")"
eq "upgrade: jonerix-release" "jonerix release 1.2.5" "$(cat "$R/etc/jonerix-release")"
eq "upgrade: cpe" "cpe:/o:jonerix:jonerix:1.2.5" "$(cat "$R/etc/system-release-cpe")"
eq "upgrade: issue" 'jonerix 1.2.5 \r \l' "$(head -n 1 "$R/etc/issue")"
eq "upgrade: issue.net" 'jonerix 1.2.5' "$(head -n 1 "$R/etc/issue.net")"
eq "upgrade: still six records" 6 "$(wc -l < "$R/var/lib/jonerix-os-info/shipped.sha256" | tr -d ' ')"

# 3b. the same upgrade from 1.2.4e: the 1.2.4e jpkg-conform upgrades this
#     package (post_install runs regen.sh while os-release still says
#     1.2.4e), then writes the 1.2.5 os-release and never runs regen.sh.
#     The boot service catches up at the next boot.
# svc: the boot service's start(), with the openrc helpers stubbed and
# the absolute regen.sh path moved into the test root
svc() {
    sed "s#/share/jonerix-os-info/regen.sh#$R/share/jonerix-os-info/regen.sh#" \
        "$PKG/init.d/jonerix-os-info" > "$T/svc"
    DEST_ROOT=$R "$SH" -c '. "$1"; ebegin() { :; }; eend() { return "$1"; }; start' sh "$T/svc" \
        >"$T/out" 2>"$T/err"
}
setup 1.2.4e
regen; eq "1.2.4e: status" 0 $?
eq "1.2.4e: release recorded" 1.2.4e "$(cat "$R/var/lib/jonerix-os-info/release")"
osr 1.2.5
eq "1.2.4e conform: files still old before the boot" "jonerix release 1.2.4e" "$(cat "$R/etc/jonerix-release")"
svc; eq "boot service: status" 0 $?
eq "boot service: jonerix-release" "jonerix release 1.2.5" "$(cat "$R/etc/jonerix-release")"
eq "boot service: lsb-release" "DISTRIB_RELEASE=1.2.5" "$(grep RELEASE= "$R/etc/lsb-release")"
eq "boot service: cpe" "cpe:/o:jonerix:jonerix:1.2.5" "$(cat "$R/etc/system-release-cpe")"
eq "boot service: issue" 'jonerix 1.2.5 \r \l' "$(head -n 1 "$R/etc/issue")"
eq "boot service: issue.net" 'jonerix 1.2.5' "$(head -n 1 "$R/etc/issue.net")"
eq "boot service: release recorded" 1.2.5 "$(cat "$R/var/lib/jonerix-os-info/release")"
# next boot, same release: an issue.net the admin deleted stays deleted
rm "$R/etc/issue.net"
before=$(snap)
svc; eq "second boot: status" 0 $?
check "second boot: deleted file not recreated" [ ! -e "$R/etc/issue.net" ]
eq "second boot: nothing changed" "$before" "$(snap)"
# a plain run (install, jpkg conform, by hand) still recreates it
regen; eq "plain run: status" 0 $?
eq "plain run: issue.net back" 'jonerix 1.2.5' "$(head -n 1 "$R/etc/issue.net")"
# r1 left no release record: the first boot with r2 regenerates
rm "$R/var/lib/jonerix-os-info/release"
osr 1.2.6
svc; eq "no record: status" 0 $?
eq "no record: regenerated" "jonerix release 1.2.6" "$(cat "$R/etc/jonerix-release")"
# a failed run records nothing, so the next boot tries again
osr 1.2.7
mv "$R/share/jonerix-os-info/issue.tmpl" "$T/issue.tmpl"
svc; eq "failed run: service reports it" 1 $?
eq "failed run: release not recorded" 1.2.6 "$(cat "$R/var/lib/jonerix-os-info/release")"
mv "$T/issue.tmpl" "$R/share/jonerix-os-info/issue.tmpl"
svc; eq "retry: status" 0 $?
eq "retry: issue follows" 'jonerix 1.2.7 \r \l' "$(head -n 1 "$R/etc/issue")"
eq "retry: release recorded" 1.2.7 "$(cat "$R/var/lib/jonerix-os-info/release")"
DEST_ROOT=$R "$SH" "$R/share/jonerix-os-info/regen.sh" --bogus >"$T/out" 2>"$T/err"
eq "usage error: status" 2 $?

# 4. a hand-edited file is left alone, the rest still follow
echo "Welcome to the router" >> "$R/etc/issue"
edited=$(cksum < "$R/etc/issue")
osr '"1.2.6"'
regen; eq "hand edit: status" 0 $?
check "hand edit: named" grep -q "/etc/issue is hand-edited" "$T/err"
eq "hand edit: kept" "$edited" "$(cksum < "$R/etc/issue")"
eq "hand edit: quotes stripped, others follow" "jonerix release 1.2.6" "$(cat "$R/etc/jonerix-release")"
regen; eq "hand edit: kept on the next run too" "$edited" "$(cksum < "$R/etc/issue")"

# 5. files regen.sh never wrote are left alone
setup 1.2.5
echo "DISTRIB_ID=SomethingElse" > "$R/etc/lsb-release"
ln -s /etc/other-release "$R/etc/system-release"
regen; eq "foreign: status" 0 $?
eq "foreign file kept" "DISTRIB_ID=SomethingElse" "$(cat "$R/etc/lsb-release")"
eq "foreign symlink kept" /etc/other-release "$(readlink "$R/etc/system-release")"
check "foreign: named" grep -q "lsb-release exists and was not written by regen.sh" "$T/err"
eq "foreign: others written" "jonerix release 1.2.5" "$(cat "$R/etc/jonerix-release")"

# 6. bad input: nothing is written
for v in '' '1.2.5 x' '1.2.5$(id)' '1.2.5"' '`id`'; do
    setup "$v"
    regen; eq "VERSION_ID [$v]: status" 1 $?
    eq "VERSION_ID [$v]: nothing written" "" "$(ls "$R/etc" | grep -v os-release)"
done
setup 1.2.5; rm "$R/etc/os-release"
regen; eq "no os-release: status" 1 $?
check "no os-release: says so" grep -q "cannot read" "$T/err"
setup 1.2.5; rm "$R/share/jonerix-os-info/issue.tmpl"
regen; eq "missing template: status" 1 $?
eq "missing template: others written" "jonerix release 1.2.5" "$(cat "$R/etc/jonerix-release")"

# 7. the hooks (the recipe's post_install and post_remove)
hook() { python3 -c 'import sys,tomllib; print(tomllib.load(open(sys.argv[1],"rb"))["hooks"][sys.argv[2]])' "$PKG/recipe.toml" "$1"; }
if python3 -c 'import tomllib' 2>/dev/null; then
    setup 1.2.5
    JPKG_ROOT=$R "$SH" -c "$(hook post_install)" >"$T/out" 2>&1
    eq "post_install: status" 0 $?
    eq "post_install: wrote into the named root" "jonerix release 1.2.5" "$(cat "$R/etc/jonerix-release" 2>/dev/null)"
    echo "edited" >> "$R/etc/issue.net"
    JPKG_ROOT=$R "$SH" -c "$(hook post_remove)" >"$T/out" 2>&1
    eq "post_remove: status" 0 $?
    eq "post_remove: generated files gone, hand-edited one kept" "issue.net os-release" "$(ls "$R/etc" | tr '\n' ' ' | sed 's/ $//')"
    check "post_remove: state gone" [ ! -e "$R/var/lib/jonerix-os-info" ]
    # the boot service link: added once per install, removed on removal
    setup 1.2.5
    mkdir -p "$R/etc/runlevels/boot" "$R/etc/init.d"
    cp "$PKG/init.d/jonerix-os-info" "$R/etc/init.d/"
    JPKG_ROOT=$R "$SH" -c "$(hook post_install)" >"$T/out" 2>&1
    eq "post_install: boot link" /etc/init.d/jonerix-os-info "$(readlink "$R/etc/runlevels/boot/jonerix-os-info")"
    rm "$R/etc/runlevels/boot/jonerix-os-info"          # rc-update del
    JPKG_ROOT=$R "$SH" -c "$(hook post_install)" >"$T/out" 2>&1
    check "post_install: a removed link is not added again" [ ! -e "$R/etc/runlevels/boot/jonerix-os-info" ]
    ln -s /etc/init.d/jonerix-os-info "$R/etc/runlevels/boot/jonerix-os-info"
    JPKG_ROOT=$R "$SH" -c "$(hook post_remove)" >"$T/out" 2>&1
    eq "post_remove (service): status" 0 $?
    check "post_remove: boot link gone" [ ! -L "$R/etc/runlevels/boot/jonerix-os-info" ]
    check "post_remove: state, record and mark gone" [ ! -e "$R/var/lib/jonerix-os-info" ]
    # without openrc's runlevels nothing is linked
    setup 1.2.5
    JPKG_ROOT=$R "$SH" -c "$(hook post_install)" >"$T/out" 2>&1
    check "post_install without runlevels: no link, no mark" [ ! -e "$R/etc/runlevels" ] \
        && [ ! -e "$R/var/lib/jonerix-os-info/boot-service" ]
else
    echo "t-regen.sh: hook part skipped (no python3 tomllib)"
fi

# 8. the scripts themselves
check "no awk" sh -c '! grep -v "^[[:space:]]*#" "$1" | grep -qw awk' sh "$PKG/regen.sh"
eq "boot service is an openrc-run script" '#!/bin/openrc-run' "$(head -n 1 "$PKG/init.d/jonerix-os-info")"
check "boot service runs regen.sh --if-changed" grep -qxF '    /bin/sh /share/jonerix-os-info/regen.sh --if-changed' "$PKG/init.d/jonerix-os-info"
for t in "$PKG"/*.tmpl; do
    check "$(basename "$t") names the version" grep -q '\${VERSION_ID}' "$t"
done

echo "t-regen.sh [$SH]: $pass passed, $failn failed"
[ "$failn" -eq 0 ]
