#!/bin/sh
# Download the signed native prerequisites for a runtime build.
set -eu
arch=$1
case "$arch" in aarch64|x86_64) ;; *) exit 1 ;; esac
. ./scripts/runtime-prereqs.sh
set --
for name in $runtime_prereqs; do
    version=$(sed -n 's/^version = "\([^"]*\)"/\1/p' packages/*/"$name"/recipe.toml | head -n 1)
    [ -n "$version" ] || exit 1
    set -- "$@" --pattern "$name-$version-$arch.jpkg"
done
gh release download packages --dir /tmp/pool "$@"
