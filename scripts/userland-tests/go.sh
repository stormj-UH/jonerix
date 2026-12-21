#!/bin/sh
set -eu
a=$(uname -m)
for n in rclone headscale derper;do jpkg-local install /out/"$a"/"$n"-[0-9]*-"$a".jpkg --allow-unsigned;done
cd /tmp
mkdir local copy
echo test >local/a
printf 'name\n' > 'local/a b'
rclone version|grep 1.76.1
rclone --config /dev/null copy local copy
rclone --config /dev/null check local copy
cmp local/a copy/a
cmp 'local/a b' 'copy/a b'
headscale version |grep 0.29.8
headscale users --help >/tmp/users
grep -q create /tmp/users
test "$(derper --version)" = 1.106.7-td2641f8fb
echo "PASS rclone local copy and check, Headscale commands and DERP version $a"
