#!/bin/sh
# Run in a disposable, network-disabled native builder. The repository
# and the signed prerequisites are read-only. No signing key goes here.
set -eu
cd /workspace
arch=$(uname -m)
case "$arch" in aarch64|x86_64) ;; *) exit 1 ;; esac
export JPKG_SOURCE_CACHE=/workspace/sources CARGO_NET_OFFLINE=true
for dep in onetrueawk jonerix-headers libllvm clang lld llvm libcxx; do
    set -- /pool/"$dep"-[0-9]*-"$arch".jpkg
    [ "$#" = 1 ] && [ -s "$1" ] || exit 1
    jpkg verify "$1" --keys-dir /workspace/config/defaults/etc/jpkg/keys
    jpkg-local install "$1"
done
if [ "$arch" = aarch64 ]; then
    . /workspace/scripts/llvm-o3-workaround.sh
    aarch64_o3_workaround
fi
[ "$(llvm-config --version)" = 21.1.8 ]
clang --version | grep -F 'clang version 21.1.8'
ld.lld --version | grep -F '21.1.8'
[ -f /include/linux/futex.h ]

for dir in core/musl core/zlib core/toybox extra/ca-certificates \
    core/libressl-libs core/libressl extra/libnghttp2 core/libcurl core/curl \
    develop/rust develop/rustdoc develop/rustfmt core/jonerix-keys core/jpkg; do
    name=${dir##*/}
    if [ "$name" = jpkg ]; then
        sh scripts/check-rust-musl.sh
        (
            cd packages/core/jpkg
            export CARGO_TARGET_DIR=/tmp/test-target
            export JPKG_TEST_CA_BUNDLE=/workspace/sources/cacert-2026-12-03.pem
            cargo test --frozen --offline -- --test-threads=4
        )
    fi
    jpkg build "/workspace/packages/$dir" --build-jpkg --output /out
    set -- /out/"$name"-[0-9]*-"$arch".jpkg
    [ "$#" = 1 ] && [ -s "$1" ] || exit 1
    # Keep the builder's shell and core utilities until the build ends.
    if [ "$name" != toybox ]; then jpkg-local install "$1"; fi
done
jpkg verify jpkg jonerix-keys musl
[ "$(jpkg --version)" = "jpkg 2.2.14" ]
[ "$(jpkg-local --version)" = "jpkg-local 2.2.14" ]
rustdoc --version
rustfmt --version
sh scripts/check-rust-musl.sh
