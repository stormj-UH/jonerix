#!/bin/sh
# This runs without network access or signing credentials, once per recipe.
set -eu
arch=$1
path=$2
shift 2
test "$(uname -m)" = "$arch"
export CC=clang CXX=clang++ CARGO_NET_OFFLINE=true GOPROXY=off GOTOOLCHAIN=local
export BUILD_JOBS=3 CARGO_BUILD_JOBS=3 GOMAXPROCS=3 JPKG_SOURCE_CACHE=/workspace/sources
for dep in jmake m4oxide reforger byacc onetrueawk; do
    # Older builders linked yacc and byacc to each other.
    if [ "$dep" = byacc ] && [ "$(readlink /bin/yacc || :)" = byacc ] &&
            [ "$(readlink /bin/byacc || :)" = yacc ]; then
        rm -f /bin/yacc /bin/byacc
    fi
    if [ "$dep" = onetrueawk ] && [ "${path##*/}" != onetrueawk ]; then
        continue
    fi
    for pkg in /pool/"$dep"-[0-9]*-"$arch".jpkg; do
        test -s "$pkg"
        jpkg-local install "$pkg"
    done
done
yacc -V
byacc -V
for pkg do
    case "$pkg" in
        /pool/*) jpkg-local install "$pkg" ;;
        /built/*) jpkg-local install "$pkg" --allow-unsigned ;;
        *) exit 2 ;;
    esac
done
command -v awk
sh scripts/check-builder-toolchain.sh > /tmp/builder.log || { cat /tmp/builder.log; exit 1; }
if ! jpkg build "/workspace/$path" --build-jpkg --output /out >/tmp/build.log 2>&1; then
    tail -100 /tmp/build.log >&2
    exit 1
fi
tail -1 /tmp/build.log
