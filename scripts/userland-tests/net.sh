#!/bin/sh
set -eu
a=$(uname -m)
jpkg-local install /pool/openssh-sftp-server-[0-9]*-"$a".jpkg
for n in onetrueawk openrc iproute-go jonerix-netutils ifupdown-ng dhcpcd dropbear;do
 jpkg-local install /out/"$a"/"$n"-[0-9]*-"$a".jpkg --allow-unsigned
done
ip link show lo
openrc --version
rc-service -l > /tmp/services
grep sshd /tmp/services
dhcpcd --version
dropbear -V 2>&1|grep 2026.95
test -x /bin/dbclient
printf 'auto lo\niface lo inet loopback\n' > /tmp/interfaces
ifquery -i /tmp/interfaces lo
echo "PASS OpenRC service discovery, interface parsing, ip, dhcpcd and Dropbear $a"
