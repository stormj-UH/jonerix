#!/bin/sh
# Run only in a disposable native builder, without a signing key.
set -eu
arch=$(uname -m)
batch=$1
case "$batch" in tls-consumers|tls-retire) ;; *) exit 1 ;; esac
d=$(mktemp -d)
trap 'rm -rf "$d"' EXIT
mkdir -p "$d/etc" "$d/var/empty" "$d/dev" "$d/tmp" "$d/root" "$d/run" "$d/var/log" "$d/bin"
ln -s . "$d/usr"
: > "$d/dev/null"
printf 'root:x:0:0:root:/root:/bin/sh\n_ntp:x:85:85:ntp:/var/empty:/bin/false\nunbound:x:86:86:unbound:/var/empty:/bin/false\n' > "$d/etc/passwd"
printf 'root:x:0:\n_ntp:x:85:\nunbound:x:86:\n' > "$d/etc/group"

install_one() {
    set -- "$1"/"$2"-[0-9R]*-"$arch".jpkg
    [ "$#" = 1 ] && [ -s "$1" ] || { echo "Missing or ambiguous $1" >&2; exit 1; }
    case "$1" in /pool/*) jpkg verify "$1" --keys-dir /workspace/config/defaults/etc/jpkg/keys ;; esac
    jpkg-local install --root "$d" "$1"
}
for name in musl toybox mksh libcxx zlib zstd xz expat libffi ncurses lz4 sqlite bzip2 \
            libressl-libs libressl ca-certificates jonerix-keys jpkg libyaml pcre2; do
    install_one /pool "$name"
done
pool=/out
if [ "$batch" = tls-retire ]; then pool=/pool; fi
for name in nloxide libarchive python3 ruby erlang sudo libngtcp2 valkey nginx hostapd wpa_supplicant openntpd unbound; do
    install_one "$pool" "$name"
done
if [ "$batch" = tls-retire ]; then
    install_one /out libressl
elif [ -f "/pool/libressl-4.4.1-$arch.jpkg" ]; then
    # Only the bridge provided temporary compatibility libraries.
    for soname in libcrypto.so.55 libssl.so.58 libtls.so.31; do
        rm "$d/lib/$soname" "$d/lib/$soname.0.0"
    done
fi
for file in "$d"/lib/libcrypto.so.55* "$d"/lib/libssl.so.58* "$d"/lib/libtls.so.31*; do
    if [ -e "$file" ] || [ -L "$file" ]; then echo "Stale library $file" >&2; exit 1; fi
done
cd /tmp
sh /workspace/scripts/probe-libressl-consumers.sh "$d"
