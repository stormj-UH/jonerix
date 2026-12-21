# jcarp

<p align="center">
  <img src="assets/jcarp-mascot.png" alt="jcarp mascot" width="240">
</p>

`jcarp` is a CARP failover daemon for Linux, written in Rust for jonerix. Two
or more hosts share an address; one of them, the MASTER, holds it and
advertises; when its advertisements stop, a BACKUP takes the address over.

It follows OpenBSD's CARP: the advertisement format, the HMAC and the
election rules are a port of OpenBSD `ip_carp.c` rev. 1.372 and `ip_carp.h`
rev. 1.52, whose BSD licence is compatible with jonerix.

## What it does

- CARP v2 advertisements: header parsing and serialization, Internet
  checksum, and HMAC-SHA1 over version/type, VHID, the sorted IPv4 and IPv6
  addresses and the counter. The passphrase becomes the key as with OpenBSD's
  `ifconfig pass`: its first 19 bytes, zero-padded to 20.
- The counter field as OpenBSD uses it: a random value drawn when the daemon
  starts and sent unchanged in every advertisement. A node drops an
  advertisement that carries its own value, which is its own packet handed
  back by the network. Every other authentic advertisement counts, whatever
  its counter. CARP has no protection against the replay of a recorded
  advertisement, and jcarp adds none.
- Election for `INIT`, `BACKUP` and `MASTER`, with preemption, demotion
  comparison and the master-down timeout of three advertisement intervals.
- Raw protocol-112 sockets. IPv4 uses TTL 255 and the group `224.0.0.18`,
  which the interface joins; IPv6 uses hop limit 255 and `ff02::12`.
  Advertisements with another TTL or hop limit are ignored.
- Adding and removing the shared addresses over rtnetlink, IPv4 and IPv6.
- Gratuitous ARP and unsolicited IPv6 Neighbor Advertisement when a node
  becomes MASTER.
- A last advertisement with `advbase=255` and `advskew=255` when a MASTER is
  stopped, so that a BACKUP takes over at once.
- Suppression while the link is down, with a raised demotion counter, and
  demotion after repeated send errors.
- Child link modes: `jcarp` creates a link on top of the interface, puts
  the addresses on it, and removes it when the daemon ends. A
  `macvlan-bridge` or `macvlan-private` link also takes the CARP virtual MAC
  while MASTER (with the default `mac=virtual`). An `ipvlan-l2` link always
  has the MAC of the interface, because the kernel does not let an ipvlan
  link change it, so it is used with `mac=interface`.

## What it does not do

- Load balancing. OpenBSD's `carpnodes` with `balancing ip`, `ip-stealth` or
  `ip-unicast` are refused when the configuration is read, and so is more
  than one `carpnode` line: the packet filter rule that would drop the flows
  of the other nodes is not accepted by stormwall, the jonerix firewall front
  end. One daemon serves one virtual host (one VHID) on one interface.
- Protection against replayed advertisements (see above).
- A master-down timer per address family: an advertisement over IPv4 or over
  IPv6 keeps a BACKUP waiting, where OpenBSD wants both.

## How it has been tested

- Unit tests: `cargo test`. They include the RFC 2202 HMAC-SHA1 vectors,
  SHA-1 vectors across block boundaries, and an advertisement captured from
  OpenBSD 7.8 that must authenticate and be accepted again and again.
- `tools/failover-test.sh` runs two daemons on a veth pair, each in a network
  namespace of its own, through election, takeover after the master is
  killed, preemption by the restarted master, clean stop, a wrong passphrase,
  macvlan and ipvlan child links, unicast peers, IPv6 and a link that goes
  down. With `tcpdump` installed it also checks the gratuitous ARP and the
  Neighbor Advertisement of a new MASTER.
- Against a live OpenBSD peer only the sending side has been observed
  (OpenBSD 7.8 followed jcarp 0.1.0 advertisements, see
  `tools/openbsd-interop-lab-m4ni.md`). A jcarp BACKUP following an OpenBSD
  MASTER on a shared network has not been run; it rests on the captured
  advertisement and on reading `ip_carp.c`.

## Running it

`jcarp` needs `CAP_NET_RAW` for the protocol 112 sockets and `CAP_NET_ADMIN`
for addresses, MAC changes and child links.

```text
jcarp [--config PATH] check      read the configuration and report on it
jcarp [--config PATH] show       print the settings in effect
jcarp [--config PATH] run        run the daemon
jcarp [--config PATH] send-once  send one advertisement and exit
jcarp --version | --help
```

The default configuration file is `/etc/jcarp/jcarp.conf`.

## Configuration

```text
interface=eth1
vhid=42
advbase=1
advskew=50
preempt=true
vip=10.0.253.42/24
vip6=2001:db8:253::42/64
passphrase=interop-pass
```

- `passphrase=` is the shared secret; every node of a virtual host needs the
  same one. The file should be readable by root alone (`chmod 600`); `jcarp`
  says so when it is not. The placeholder `change-me` of the shipped default
  file is refused in any letter case and with or without quotes around it,
  and so is an empty passphrase. Quotes are not removed: `passphrase="secret"`
  is eight bytes long, quotes included, and `jcarp` warns about it. Only the
  first 19 bytes are used, as with OpenBSD, and `jcarp` says so when a
  passphrase is longer.
- A `#` starts a comment anywhere on a line, so a passphrase cannot contain
  one.
- `vip=`, `vip4=` and `vip6=` accept optional prefix lengths.
- `peer=` and `peer6=` replace the multicast groups by the address of the
  other node, for networks that do not carry multicast.
- `manage_vip=false` leaves adding and removing the addresses to something
  else.
- `announce=false` suppresses the gratuitous ARP and Neighbor Advertisement.
- `mac=virtual` gives the interface, or the child link, the CARP virtual MAC
  `00:00:5e:00:01:VHID` while MASTER; `mac=interface` leaves its MAC alone.
  The default is `mac=virtual`, except with `link_mode=ipvlan-l2`, where it
  is `mac=interface` and `mac=virtual` is refused.
- `link_mode=parent|macvlan-bridge|macvlan-private|ipvlan-l2` selects where
  the MAC and addresses go; `parent`, the interface itself, is the default.
  `link_name=` names the child link (`jcarp<VHID>` if omitted) and
  `link_parent=` its parent (`interface=` if omitted).
- `balancing=none` and a single `carpnode=VHID:ADVSKEW` line, which means the
  same as `vhid=` and `advskew=`, are accepted. `load_filter=` is accepted
  and has no effect.

## Linux notes

OpenBSD implements CARP as a kernel pseudo-interface. `jcarp` runs in
userland and maps those duties onto raw sockets, rtnetlink and packet
sockets.

Where changing the MAC of the physical interface is risky, prefer
`link_mode=macvlan-bridge`, the closest to CARP's usual behaviour on the
wire: the virtual MAC goes on the child link and the interface keeps its
own. `link_mode=ipvlan-l2` suits switches or routers that tolerate only one
MAC on a port: the child link keeps the interface's MAC, so the address
moves between nodes with a gratuitous ARP from each node's own MAC instead
of the virtual MAC.

A daemon that is killed, rather than stopped, leaves the address and, with
`mac=virtual` on the interface itself, the virtual MAC behind.

## Validation tools

- `sh tools/jcarp-validate.sh local` runs the unit tests.
- `sh tools/failover-test.sh /path/to/jcarp` is the two-node test described
  above. It needs root, `unshare` and an `ip` that creates veth pairs.
- `sudo sh tools/packet-smoke.sh` captures one advertisement and checks TTL
  255 and the destination `224.0.0.18`.
- `tools/openbsd-interop-lab-m4ni.md` is the runbook of the OpenBSD lab, and
  `tools/jcarp-send-loop.sh` its sender.
