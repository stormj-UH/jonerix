#!/bin/sh
# Run inside a disposable offline builder without credentials.
set -eu
cd /workspace
arch=$(uname -m)
case "$arch" in x86_64|aarch64) ;; *) exit 1 ;; esac
export CARGO_NET_OFFLINE=true JPKG_SOURCE_CACHE=/workspace/sources CC=clang
sh scripts/check-rust-musl.sh
batch=${1:-inhouse}
case "$batch" in
    inhouse) set -- extra/jfsck core/reforger develop/m4oxide develop/jmake core/readlineoxide ;;
    readlineoxide) set -- core/readlineoxide ;;
    *) exit 1 ;;
esac
for dir in "$@"; do
    name=${dir##*/}
    echo "Building $name on $arch"
    if ! jpkg build "/workspace/packages/$dir" --build-jpkg --output /out >"/tmp/$name.log" 2>&1; then
        tail -80 "/tmp/$name.log" >&2
        exit 1
    fi
    set -- /out/"$name"-[0-9]*-"$arch".jpkg
    [ "$#" = 1 ] && [ -s "$1" ] || exit 1
    if [ "$name" = reforger ]; then
        # Exercise the hook in a chroot inheriting the host's JPKG_ROOT.
        root=$(mktemp -d)
        mkdir -p "$root/bin" "$root/lib"
        cp /bin/mksh /bin/toybox "$root/bin/"
        cp /lib/libc.so "$root/lib/ld-musl-$arch.so.1"
        ln -s mksh "$root/bin/sh"
        ln -s toybox "$root/bin/ln"
        JPKG_ROOT=$root jpkg-local install "$1" --root "$root"
        for tool in blkid chattr lsattr; do
            [ "$(readlink "$root/bin/$tool")" = toybox ]
        done
        rm -rf "$root"
    fi
    jpkg-local install "$1"
done
sh scripts/test-inhouse.sh "$batch"
