#!/bin/sh
# Run in a disposable builder with no network and no signing credentials.
set -eu
cd /workspace
arch=$(uname -m)
case "$arch" in aarch64|x86_64) ;; *) exit 1 ;; esac
export GOTOOLCHAIN=local GOPROXY=off CARGO_NET_OFFLINE=true JPKG_SOURCE_CACHE=/workspace/sources
. ./scripts/runtime-prereqs.sh
for dep in $runtime_prereqs; do
    set -- /pool/"$dep"-[0-9R]*-"$arch".jpkg
    [ "$#" = 1 ] && [ -s "$1" ] || { echo "Missing or ambiguous $dep" >&2; exit 1; }
    jpkg verify "$1" --keys-dir /workspace/config/defaults/etc/jpkg/keys
    jpkg-local install "$1"
done
[ "$(llvm-config --version)" = 21.1.8 ]
sh scripts/check-rust-musl.sh
(
    cd packages/core/jpkg
    export CARGO_TARGET_DIR=$(mktemp -d)
    trap 'rm -rf "$CARGO_TARGET_DIR"' EXIT
    export JPKG_TEST_CA_BUNDLE=/workspace/sources/cacert-2026-12-03.pem
    cargo test --frozen --offline -- --test-threads=4 >/tmp/jpkg-tests.log 2>&1 || {
        tail -80 /tmp/jpkg-tests.log; exit 1
    }
    grep '^test result:' /tmp/jpkg-tests.log
)
for dir in core/jpkg develop/go core/zstd extra/sqlite develop/nodejs; do
    name=${dir##*/}
    echo "Building $name on $arch"
    if [ "$name" = nodejs ]; then
        # Report progress for this long build. Preserve the build exit code.
        jpkg build "/workspace/packages/$dir" --build-jpkg --output /out
    elif ! jpkg build "/workspace/packages/$dir" --build-jpkg --output /out >"/tmp/$name.log" 2>&1; then
        tail -90 "/tmp/$name.log" >&2
        exit 1
    else
        grep '^Built ' "/tmp/$name.log"
    fi
    set -- /out/"$name"-[0-9]*-"$arch".jpkg
    [ "$#" = 1 ] && [ -s "$1" ] || exit 1
    jpkg-local install "$1"
    sh scripts/probe-runtime.sh "$name"
done
