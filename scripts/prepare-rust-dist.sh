#!/bin/sh
# Update only this disposable builder. The new public images depend on
# jpkg, whose static link in turn depends on the completed Rust dist.
set -eu
cd /workspace
jpkg update
jpkg install --force libllvm clang lld llvm libcxx jonerix-headers onetrueawk
for pkg in libllvm clang lld llvm libcxx; do
    grep -qx 'version = "21.1.8"' "/var/db/jpkg/installed/$pkg/metadata.toml" ||
        { echo "$pkg 21.1.8 missing from the signed rolling repository" >&2; exit 1; }
done
export JPKG_SOURCE_CACHE=/workspace/sources
out=/tmp/rust-build-deps
mkdir -p "$out"
for recipe in core/musl core/zlib core/libressl-libs core/libressl extra/libnghttp2 core/libcurl core/curl; do
    jpkg build "/workspace/packages/$recipe" --build-jpkg --output "$out"
    name=${recipe##*/}
    set -- "$out/$name"-[0-9]*-"$(uname -m)".jpkg
    [ "$#" = 1 ] && [ -s "$1" ] || exit 1
    jpkg-local install "$1"
done
