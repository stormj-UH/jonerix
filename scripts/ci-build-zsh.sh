#!/bin/sh
set -eu
cd /workspace
arch=$(uname -m)
export CC=clang CXX=clang++ BUILD_JOBS=3 JPKG_SOURCE_CACHE=/workspace/sources
for dep in onetrueawk ncurses; do
    jpkg-local install /pool/"$dep"-[0-9]*-"$arch".jpkg
done
if ! jpkg build /workspace/packages/extra/zsh --build-jpkg --output /out >/tmp/build.log 2>&1; then
    tail -60 /tmp/build.log
    exit 1
fi
set -- /out/zsh-[0-9]*-"$arch".jpkg
test -s "$1"
site=/share/zsh/site-functions
mkdir -p "$site"
toybox ln -sf ../5.9/functions/_rm "$site/_rm"
jpkg-local install "$1" --allow-unsigned
test -f "$site/_rm"
test "$(zsh -f -c 'print $((6*7))')" = 42
jpkg-local install /pool/uutils-[0-9]*-"$arch".jpkg
test "$(readlink /bin/ln)" = uutils
toybox ln -sf ../5.9/functions/_rm "$site/_rm"
toybox ln -sf ../5.9/functions/_rclone "$site/_rclone"
toybox ln -sf ../local/_cp "$site/_cp"
toybox rm -f "$site/_mv"
printf 'custom\n' > "$site/_mv"
jpkg-local install "$1" --allow-unsigned
test -f "$site/_rm"
test -f "$site/_rclone"
test "$(readlink "$site/_cp")" = ../local/_cp
grep -qx custom "$site/_mv"
test "$(zsh -f -c 'print $((6*7))')" = 42
printf 'PASS zsh completion upgrade on %s\n' "$arch"
