#!/bin/sh
# /share/jonerix-os-info/regen.sh — regenerate the legacy release files
# from /etc/os-release.
#
# Writes /etc/lsb-release, /etc/jonerix-release, /etc/system-release-cpe,
# /etc/issue and /etc/issue.net from the templates in
# /share/jonerix-os-info/, with ${VERSION_ID} taken from /etc/os-release,
# and keeps /etc/system-release a symlink to jonerix-release.
#
# Safe to run any number of times, by hand or from another package's
# upgrade step (jpkg-conform runs it right after it installs a new
# /etc/os-release from 1.2.5 on; the jonerix-os-info boot service runs
# it with --if-changed):
#   - a target is replaced only when it is missing or still exactly what
#     this script last wrote (its sha256 is recorded in
#     /var/lib/jonerix-os-info/shipped.sha256); a hand-edited target, or
#     one this script never wrote, is left alone and named on stderr;
#   - files are written under a temporary name and renamed into place;
#   - a run with nothing changed changes nothing;
#   - after a run without errors, VERSION_ID is recorded in
#     /var/lib/jonerix-os-info/release.
#
# Usage: regen.sh [--if-changed]
#   --if-changed  do nothing when /var/lib/jonerix-os-info/release holds
#                 the VERSION_ID of /etc/os-release already, i.e. the
#                 release did not change since the last run without
#                 errors (the boot service uses this, so a file the
#                 admin deleted is not recreated at every boot)
#
# Environment: DEST_ROOT=DIR works on DIR/etc and DIR/var instead of
# /etc and /var (templates from DIR/share/jonerix-os-info unless SHARE
# is set); OS_RELEASE=FILE reads that file instead.
#
# Exit: 0 done, also when a target was left alone; 1 os-release missing
# or without a usable VERSION_ID, a template missing, or a write failed;
# 2 usage error.
#
# POSIX sh: runs under mksh (jonerix's /bin/sh) or any other sh. Needs
# sha256sum (toybox) or openssl; no awk.

IF_CHANGED=
case $# in
    0) ;;
    1)  case $1 in
            --if-changed) IF_CHANGED=1 ;;
            *) echo "usage: regen.sh [--if-changed]" >&2; exit 2 ;;
        esac ;;
    *) echo "usage: regen.sh [--if-changed]" >&2; exit 2 ;;
esac

DEST_ROOT=${DEST_ROOT:-}
DEST_ROOT=${DEST_ROOT%/}
SHARE=${SHARE:-$DEST_ROOT/share/jonerix-os-info}
STATE_DIR=$DEST_ROOT/var/lib/jonerix-os-info
STATE=$STATE_DIR/shipped.sha256
RELEASE=$STATE_DIR/release
OS_RELEASE=${OS_RELEASE:-$DEST_ROOT/etc/os-release}
rc=0

die() { echo "jonerix-os-info: $*" >&2; exit 1; }

# VERSION_ID from os-release, without its optional quotes
[ -r "$OS_RELEASE" ] || die "cannot read $OS_RELEASE"
VERSION_ID=
line=
while IFS= read -r line || [ -n "$line" ]; do
    case $line in
        VERSION_ID=*) VERSION_ID=${line#VERSION_ID=}; break ;;
    esac
    line=
done < "$OS_RELEASE"
case $VERSION_ID in
    \"*\") VERSION_ID=${VERSION_ID#\"}; VERSION_ID=${VERSION_ID%\"} ;;
    \'*\') VERSION_ID=${VERSION_ID#\'}; VERSION_ID=${VERSION_ID%\'} ;;
esac
# os-release(5): lower-case letters, digits, ".", "_" and "-"; nothing
# that could end up as markup or a second line in the files below
case $VERSION_ID in
    ''|*[!A-Za-z0-9._~+-]*) die "no usable VERSION_ID in $OS_RELEASE" ;;
esac

# the release the last run without errors was for
LAST=
if [ -f "$RELEASE" ]; then
    IFS= read -r LAST < "$RELEASE" || :
fi
[ -n "$IF_CHANGED" ] && [ "$LAST" = "$VERSION_ID" ] && exit 0

mkdir -p "$STATE_DIR" || die "cannot create $STATE_DIR"

# sha256_of FILE: the hex digest, empty when FILE does not exist
sha256_of() {
    [ -f "$1" ] || return 0
    if command -v sha256sum >/dev/null 2>&1; then
        _s=$(sha256sum < "$1") || return 1
        echo "${_s%% *}"
    else
        _s=$(openssl dgst -sha256 < "$1") || return 1
        echo "${_s##* }"
    fi
}

# lookup_shipped PATH: the recorded hash for PATH, or nothing
lookup_shipped() {
    [ -f "$STATE" ] || return 0
    _h=
    while read -r _h _p _rest || [ -n "$_h" ]; do
        if [ "$_p" = "$1" ]; then
            echo "$_h"
            return 0
        fi
        _h=
    done < "$STATE"
}

# record_shipped PATH HASH: replace the record for PATH
record_shipped() {
    _tmp=$STATE.tmp.$$
    {
        if [ -f "$STATE" ]; then
            _h=
            while read -r _h _p _rest || [ -n "$_h" ]; do
                if [ -n "$_p" ] && [ "$_p" != "$1" ]; then
                    echo "$_h  $_p"
                fi
                _h=
            done < "$STATE"
        fi
        echo "$2  $1"
    } > "$_tmp" && mv -f "$_tmp" "$STATE" && return 0
    rm -f "$_tmp"
    echo "jonerix-os-info: cannot update $STATE" >&2
    return 1
}

# render TEMPLATE: its text with every ${VERSION_ID} replaced; other
# text, backslashes included, is copied as it is
render() {
    _l=
    while IFS= read -r _l || [ -n "$_l" ]; do
        _o=
        while :; do
            case $_l in
                *'${VERSION_ID}'*)
                    _o=$_o${_l%%'${VERSION_ID}'*}$VERSION_ID
                    _l=${_l#*'${VERSION_ID}'} ;;
                *) break ;;
            esac
        done
        printf '%s\n' "$_o$_l"
        _l=
    done < "$1"
}

# install_file TEMPLATE PATH: write the rendered TEMPLATE to
# DEST_ROOT/PATH (mode 644) when PATH is missing or unchanged since the
# last run; otherwise leave it alone
install_file() {
    _dest=$DEST_ROOT$2
    _tmp=$_dest.jonerix-os-info.tmp.$$
    if [ ! -f "$1" ]; then
        echo "jonerix-os-info: missing template $1" >&2
        return 1
    fi
    mkdir -p "${_dest%/*}" || return 1
    if ! render "$1" > "$_tmp"; then
        rm -f "$_tmp"
        echo "jonerix-os-info: cannot write $_tmp" >&2
        return 1
    fi
    chmod 644 "$_tmp"
    _new=$(sha256_of "$_tmp")
    if [ -L "$_dest" ]; then
        echo "jonerix-os-info: $2 is a symlink, leaving it alone" >&2
        rm -f "$_tmp"
        return 0
    fi
    if [ -e "$_dest" ]; then
        _cur=$(sha256_of "$_dest")
        if [ "$_cur" = "$_new" ]; then
            # already right; (re)record it so later runs know it
            rm -f "$_tmp"
            record_shipped "$2" "$_new"
            return
        fi
        _shipped=$(lookup_shipped "$2")
        if [ -z "$_shipped" ]; then
            echo "jonerix-os-info: $2 exists and was not written by regen.sh, leaving it alone" >&2
            rm -f "$_tmp"
            return 0
        fi
        if [ "$_cur" != "$_shipped" ]; then
            echo "jonerix-os-info: $2 is hand-edited, leaving it alone" >&2
            rm -f "$_tmp"
            return 0
        fi
    fi
    if ! mv -f "$_tmp" "$_dest"; then
        rm -f "$_tmp"
        echo "jonerix-os-info: cannot replace $_dest" >&2
        return 1
    fi
    record_shipped "$2" "$_new"
}

# ensure_symlink PATH TARGET: the same rule for a symlink; the record
# holds "symlink:TARGET" instead of a hash
ensure_symlink() {
    _dest=$DEST_ROOT$1
    if [ -L "$_dest" ]; then
        _cur=$(readlink "$_dest")
        if [ "$_cur" = "$2" ]; then
            record_shipped "$1" "symlink:$2"
            return
        fi
        _shipped=$(lookup_shipped "$1")
        if [ "$_shipped" != "symlink:$_cur" ]; then
            echo "jonerix-os-info: $1 points elsewhere ($_cur), leaving it alone" >&2
            return 0
        fi
    elif [ -e "$_dest" ]; then
        echo "jonerix-os-info: $1 exists and is not a symlink, leaving it alone" >&2
        return 0
    fi
    mkdir -p "${_dest%/*}" || return 1
    rm -f "$_dest"
    if ! ln -s "$2" "$_dest"; then
        echo "jonerix-os-info: cannot create $_dest" >&2
        return 1
    fi
    record_shipped "$1" "symlink:$2"
}

install_file "$SHARE/lsb-release.tmpl"        /etc/lsb-release        || rc=1
install_file "$SHARE/jonerix-release.tmpl"    /etc/jonerix-release    || rc=1
install_file "$SHARE/system-release-cpe.tmpl" /etc/system-release-cpe || rc=1
install_file "$SHARE/issue.tmpl"              /etc/issue              || rc=1
install_file "$SHARE/issue.net.tmpl"          /etc/issue.net          || rc=1
ensure_symlink /etc/system-release jonerix-release                    || rc=1
if [ "$rc" -eq 0 ] && [ "$LAST" != "$VERSION_ID" ]; then
    if printf '%s\n' "$VERSION_ID" > "$RELEASE.tmp.$$" && mv -f "$RELEASE.tmp.$$" "$RELEASE"; then
        :
    else
        rm -f "$RELEASE.tmp.$$"
        echo "jonerix-os-info: cannot update $RELEASE" >&2
        rc=1
    fi
fi
exit $rc
