#!/bin/sh
set -eu
a=$(uname -m)
jpkg-local install /out/"$a"/raspi-config-20260326-r1-"$a".jpkg --allow-unsigned
export MOCK_HOSTNAME_FILE=/tmp/hostname MOCK_HOSTS_FILE=/tmp/hosts
printf 'jonerix\n' >/tmp/hostname
printf '127.0.0.1\tlocalhost\n127.0.1.1\tjonerix\n' >/tmp/hosts
sh /bin/raspi-config nonint do_hostname pi-test
grep -x pi-test /tmp/hostname
grep '^127.0.1.1[[:space:]]*pi-test$' /tmp/hosts
grep '^127.0.0.1[[:space:]]*localhost$' /tmp/hosts
echo "PASS raspi-config hostname and hosts entries $a"
