#!/bin/sh
# Download exact versions only. Check signatures inside the native builder.
set -eu
arch=$1
case "$arch" in x86_64|aarch64) ;; *) exit 1 ;; esac
case "$2" in
    tls-consumers) extra= ;;
    tls-retire) extra='nloxide hostapd wpa_supplicant openntpd unbound nginx sudo libarchive valkey python3 ruby erlang libngtcp2' ;;
    *) exit 1 ;;
esac
set --
for dep in onetrueawk jonerix-headers libllvm clang lld llvm libcxx llvm-extra \
           musl zlib libressl-libs libressl libnghttp2 libcurl curl ca-certificates \
           toybox jonerix-keys jpkg rust jmake exproxide libyaml pcre2 mksh zstd \
           xz expat libffi ncurses lz4 sqlite bzip2 $extra; do
    # The revision being retired is the input to the upgrade test.
    if [ "$dep" = libressl ]; then
        ver=4.4.1
    else
        ver=$(sed -n 's/^version = "\([^"]*\)"/\1/p' packages/*/"$dep"/recipe.toml | head -n 1)
    fi
    [ -n "$ver" ] || exit 1
    set -- "$@" --pattern "$dep-$ver-$arch.jpkg"
done
gh release download packages --dir /tmp/pool "$@"
