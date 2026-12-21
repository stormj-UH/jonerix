#!/bin/sh
set -eu
arch=$(uname -m)
jpkg-local install /out/"$arch"/uutils-0.13.0-"$arch".jpkg --allow-unsigned
cd /tmp
printf 'c\nb\na\n' > letters
uutils sort letters >sorted
test "$(uutils head -n 1 sorted)" = a
uutils cp -a sorted copy
cmp sorted copy
uutils sha256sum copy >dsum
uutils sha256sum --check dsum
printf 'd\n' >>copy
if uutils sha256sum --check dsum;then exit 1;fi
test "$(uutils cat copy|uutils wc -l|tr -d ' ')" = 4
uutils mkdir -p tmp/folder
uutils mv copy tmp/folder/
uutils chmod 640 tmp/folder/copy
test "$(uutils stat -c %a tmp/folder/copy)" = 640
echo "PASS uutils sort, file copy, verification, count, move, mode and stat $arch"
