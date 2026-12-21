#!/bin/sh
set -eu
a=$(uname -m)
for n in onetrueawk stormwall jonerix-netutils runc cni-plugins containerd tini buildkit nerdctl docker-cli; do
 set -- /out/"$a"/"$n"-[0-9]*-"$a".jpkg
 test -s "$1"
 jpkg-local install "$1" --allow-unsigned
done
for net in /sys/class/net/*;do test "$net" = /sys/class/net/lo;done
containerd --version
buildkitd --version |grep 0.35.2
buildctl --version |grep 0.35.2
nerdctl --version |grep 2.4.4
docker --version|grep 29.10.2
addr=/tmp/ct/socket
mkdir -p /tmp/ct /tmp/bk /run
containerd --root /tmp/ct/data --state /tmp/ct/state --address "$addr" >/tmp/ct.log 2>&1 &
ct=$!
bk=
cleanup(){
  if [ -n "$bk" ];then kill "$bk" 2>/dev/null || :; wait "$bk" || :;fi
  kill "$ct" 2>/dev/null || :;wait "$ct" || :
}
trap cleanup EXIT
i=0
until [ -S "$addr" ] && ctr --address "$addr" version >/tmp/v;do
 if ! kill -0 "$ct" || [ "$i" -gt 45 ];then tail -7 /tmp/ct.log;exit 1;fi
 sleep 1;i=$((i+1))
done
cat /tmp/v
ctr --address "$addr" namespaces create jon-test
nerdctl --address "$addr" --namespace jon-test version
nerdctl --address "$addr" --namespace jon-test ps
ctr --address "$addr" namespaces rm jon-test
echo "PASS containerd, ctr, nerdctl and Docker CLI coexistence $a"
export BUILDKIT_HOST=unix:///tmp/bk/socket
buildkitd --root /tmp/bk/root --addr "$BUILDKIT_HOST" --oci-worker=false --containerd-worker=true --containerd-worker-addr "$addr" --containerd-worker-snapshotter native --containerd-worker-net host >/tmp/bk.log 2>&1 &
bk=$!
i=0
until [ -S /tmp/bk/socket ] && buildctl debug workers >/tmp/workers;do
 if ! kill -0 "$bk" || [ "$i" -gt 45 ];then tail -8 /tmp/bk.log;exit 1;fi
 sleep 1;i=$((i+1))
done
cat /tmp/workers
grep -q linux /tmp/workers
buildctl du
echo "PASS BuildKit daemon with containerd worker, buildctl and disk usage $a"
