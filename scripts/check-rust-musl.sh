#!/bin/sh
# Rust's self-contained static link can silently select an older libc.a.
# Check the active sysroot in the builder before static release builds.
set -eu
fail() {
    printf 'rust-musl: %s\n' "$1" >&2
    exit 1
}
grep -qx 'version = "1.2.6-r4"' /var/db/jpkg/installed/musl/metadata.toml ||
    fail "expected the musl 1.2.6-r4 package"
host=$(rustc -vV | sed -n 's/^host: //p')
version=$(rustc -vV | sed -n 's/^release: //p')
[ "$version" = 1.100.1 ] || fail "expected rustc 1.100.1, got $version"
[ "$(cargo -V | cut -d' ' -f2)" = "$version" ] || fail "cargo does not match rustc"
[ "$host" = "$(uname -m)-jonerix-linux-musl" ] || fail "wrong compiler host $host"
sysroot=$(rustc --print sysroot)
[ -n "$sysroot" ] || fail "rustc reported no sysroot"
lib="$sysroot/lib/rustlib/$host/lib/self-contained"
for file in libc.a crt1.o Scrt1.o rcrt1.o crti.o crtn.o; do
    cmp -s "/lib/$file" "$lib/$file" || fail "$lib/$file differs from system musl"
done
for file in "$lib/libc.a" /lib/libc.so; do
    strings "$file" | grep -Fx '1.2.6-jonerix-1.2.5-r4' >/dev/null ||
        fail "wrong or missing musl version stamp in $file"
done
# DT_NEEDED on cargo alone misses an older LibreSSL pulled in by libcurl.
loader="/lib/ld-musl-$(uname -m).so.1"
for tool in cargo curl; do
    binary=$(command -v "$tool") || fail "missing $tool"
    libs=$("$loader" --list "$binary") || fail "could not load $binary"
    for needed in libssl.so.60 libcrypto.so.57 libcurl.so.4; do
        case "$libs" in
            *"$needed "*) ;;
            *) fail "$binary does not load $needed" ;;
        esac
    done
    case "$libs" in
        *libssl.so.58\ *|*libcrypto.so.55\ *|*libtls.so.31\ *)
            fail "$binary loads LibreSSL 4.0" ;;
    esac
done
printf 'OK rustc and cargo %s for %s, matching musl archives and startup files\n' "$version" "$host"
