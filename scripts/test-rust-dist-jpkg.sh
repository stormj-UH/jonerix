#!/bin/sh
# Run inside the same disposable builder as build-dist.sh after x.py.
set -eu
triple=$(uname -m)-jonerix-linux-musl
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/dist" "$work/tools" "$work/keys" "$work/out"
tar xzf "$1" -C "$work/dist" --strip-components=1
for comp in rustc "rust-std-$triple" cargo; do
    cp -R "$work/dist/$comp/." "$work/tools/"
done
export PATH="$work/tools/bin:$PATH"
[ "$(rustc --print sysroot)" = "$work/tools" ]
sh /workspace/scripts/check-rust-musl.sh
# The checkout is mounted read-only. Build in a fresh tree.
cd /workspace/packages/core/jpkg
export CARGO_NET_OFFLINE=true CARGO_TARGET_DIR="$work/target"
export JPKG_TEST_CA_BUNDLE=/workspace/sources/cacert-2026-12-03.pem
[ -s "$JPKG_TEST_CA_BUNDLE" ]
mkdir -p "$work/index/rolling"
cp /var/cache/jpkg/INDEX "$work/index/rolling/INDEX"
export JPKG_TEST_INDEX_DIR="$work/index"
cargo test --offline --frozen -- --test-threads=4
unset CARGO_TARGET_DIR
cd "$work"
jpkg keygen test --dir "$work/keys"
for name in jonerix-keys jpkg; do
    jpkg build "/workspace/packages/core/$name" --build-jpkg --output "$work/out" --sign-key "$work/keys/test.sec"
    set -- "$work/out/$name"-*-"$(uname -m)".jpkg
    [ "$#" = 1 ] && [ -s "$1" ] || exit 1
    jpkg verify "$1" --keys-dir "$work/keys"
    "$work/target/debug/jpkg" verify "$1" --keys-dir "$work/keys"
    jpkg-local install "$1" --root "$work/root"
done
mkdir -p "$work/empty/bin"
for bin in jpkg jpkg-local; do
    cp "$work/root/bin/$bin" "$work/empty/bin/"
    test "$(chroot "$work/empty" "/bin/$bin" --version)" = "$bin 2.2.14"
done
"$work/root/bin/jpkg" --root "$work/root" verify jpkg jonerix-keys
