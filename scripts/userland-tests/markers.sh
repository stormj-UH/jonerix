#!/bin/sh
set -eu
arch=$(uname -m)
for name in jonerix-os-info jonerix-logrotate jonerix-ntp-http-bootstrap; do
    jpkg-local install /out/"$arch"/"$name"-[0-9]*-"$arch".jpkg --allow-unsigned
done
root=/tmp/test-release
mkdir -p "$root/etc" "$root/share"
cp -R /share/jonerix-os-info "$root/share/"
for v in 1.2.4 1.2.5; do
    printf 'ID=jonerix\nVERSION_ID="%s"\n' "$v" > "$root/etc/os-release"
    DEST_ROOT=$root sh /share/jonerix-os-info/regen.sh --if-changed
    grep -F "$v" "$root/etc/jonerix-release"
    grep -F "$v" "$root/etc/issue.net"
done
echo "PASS OS version markers after upgrade on $arch"
