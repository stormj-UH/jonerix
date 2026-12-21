#!/bin/sh
set -eu
a=$(uname -m)
for n in onetrueawk stormwall jonerix-netutils runc cni-plugins containerd tini docker docker-cli; do
 set -- /out/"$a"/"$n"-[0-9]*-"$a".jpkg
 test -s "$1"
 jpkg-local install "$1" --allow-unsigned
done
for net in /sys/class/net/*; do test "$net" = /sys/class/net/lo;done
unset DOCKER_HOST DOCKER_CONTEXT
export DOCKER_CONFIG=/tmp/config
mkdir -p /run /tmp/config /tmp/data
docker --version |grep 29.10.2
dockerd --version |grep 29.10.2
docker-init --version |grep 0.19.0
docker-proxy -v 2>&1 |grep 29.10.2
dockerd --validate --config-file /etc/docker/daemon.json
containerd --version |grep 2.3.8
containerd config default > /tmp/ct.toml
containerd --config /tmp/ct.toml config dump >/tmp/ct.out
runc --version |grep 1.5.4
cd /tmp
runc spec
test -s config.json
echo "PASS containerd config, runc spec, Docker CLI, daemon config, tini and proxy $a"
printf '{}\n' >/tmp/daemon.json
dockerd --config-file=/tmp/daemon.json --host=unix:///tmp/engine.sock --exec-root=/tmp/run --data-root=/tmp/data --pidfile=/tmp/engine.pid --bridge=none --iptables=false --ip6tables=false --ip-masq=false --ip-forward=false --storage-driver=vfs >/tmp/daemon.log 2>&1 &
pid=$!
trap 'kill "$pid" 2>/dev/null || :; wait "$pid" || :' EXIT
export DOCKER_HOST=unix:///tmp/engine.sock
i=0
while ! docker info >/tmp/info 2>&1; do
 if ! kill -0 "$pid" 2>/dev/null || [ "$i" -ge 90 ];then tail -14 /tmp/daemon.log; cat /tmp/info;exit 1;fi
 i=$((i+1))
 sleep 1
done
docker version >/tmp/versions
grep '29.10.2' /tmp/versions
test "$(docker version --format '{{.Server.Version}}')" = 29.10.2
docker volume create jon-test
docker volume inspect jon-test |grep jon-test
docker volume rm jon-test
echo "PASS Docker 29 engine, containerd, CLI and volume lifecycle without host networking $a"
