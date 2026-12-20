#!/bin/sh
# Native offline build. The image supplies the original installer. All
# replacement packages come from the signed pool or this job's output.
set -eu
cd /workspace
arch=$(uname -m)
case "$arch" in aarch64|x86_64) ;; *) exit 1 ;; esac
case "$1" in tls-consumers|tls-retire) batch=$1 ;; *) exit 1 ;; esac
export JPKG_SOURCE_CACHE=/workspace/sources CARGO_NET_OFFLINE=true
export ERL_FLAGS="+S 2:2 +SDcpu 1 +SDio 1 +A 2"
export PYTHON_BUILD_JOBS=2
for dep in onetrueawk jonerix-headers libllvm clang lld llvm libcxx llvm-extra \
           musl zlib libressl-libs libressl libnghttp2 libcurl curl ca-certificates \
           toybox jonerix-keys jpkg rust jmake exproxide libyaml pcre2; do
    set -- /pool/"$dep"-[0-9]*-"$arch".jpkg
    [ "$#" = 1 ] && [ -s "$1" ] || { echo "Missing or ambiguous $dep" >&2; exit 1; }
    jpkg verify "$1" --keys-dir /workspace/config/defaults/etc/jpkg/keys
    jpkg-local install "$1"
done
if [ "$arch" = aarch64 ]; then
    . /workspace/scripts/llvm-o3-workaround.sh
    aarch64_o3_workaround
fi
[ "$(llvm-config --version)" = 21.1.8 ]
[ "$(pkg-config --modversion openssl)" = 4.4.1 ]
[ "$(jpkg --version)" = "jpkg 2.2.15" ]
sh scripts/check-rust-musl.sh
case "$batch" in
    tls-consumers)
        set -- extra/nloxide extra/libngtcp2 extra/hostapd extra/wpa_supplicant \
            core/openntpd core/unbound extra/nginx core/sudo core/libarchive \
            extra/valkey develop/python3 extra/ruby extra/erlang ;;
    tls-retire) set -- core/libressl ;;
esac
for dir in "$@"; do
    name=${dir##*/}
    echo "Building $name on $arch"
    if ! jpkg build "/workspace/packages/$dir" --build-jpkg --output /out >"/tmp/$name.log" 2>&1; then
        tail -100 "/tmp/$name.log" >&2
        exit 1
    fi
    grep -E '^(Built |test result:|nloxide ABI test:)' "/tmp/$name.log"
    if [ "$name" = nloxide ]; then
        jpkg-local install /out/nloxide-[0-9]*-"$arch".jpkg
    fi
done
