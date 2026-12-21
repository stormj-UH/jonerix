#!/bin/sh
set -eu
a=$(uname -m)
jpkg-local install /pool/snooze-[0-9]*-"$a".jpkg
for d in onetrueawk openrc jonerix-mlfq jonerix-ext4-rescue jonerix-tailscale-update lsusb-rs jcarp;do
 jpkg-local install /out/"$a"/"$d"-[0-9]*-"$a".jpkg --allow-unsigned
done
for p in jcarp ext4-rescue jonerix-tailscale-update jonerix-mlfq lsusb;do
 command -v "$p"
 "$p" --help >/tmp/help 2>&1 || test "$?" -eq 2
 test -s /tmp/help
 head -1 /tmp/help
done
echo "PASS installed recovery, updater and jcarp CLI help $a"
