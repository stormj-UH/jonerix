# stormwall - part of the GNO stack

Pure-Rust firewall front-end that speaks **three** CLI dialects — Linux
`nft`, OpenBSD `pfctl`, and the legacy `iptables` family
(`iptables` / `ip6tables` / `iptables-save` / `iptables-restore` /
`ip6tables-save` / `ip6tables-restore`) — all dispatching to the same
in-kernel `nf_tables` backend over raw netlink. No `libmnl`, no
`libnftnl`, no C dependencies. Statically links against musl: a single,
zero-dependency binary.

The same `stormwall` ELF handles every dialect. The `argv[0]` basename
of the invocation selects one, so `iptables` (a symlink to `stormwall`)
speaks iptables, `nft` speaks nft, and `pfctl` speaks pfctl. The build
also produces a standalone `pfctl` binary, the pf front end alone, which
the packages ship in place of a `pfctl` symlink.

One rule governs all three dialects: **a rule installs as written or it
does not install.** A word the parser does not know, a value that does
not fit its field, an iptables option with no nf_tables form — each
fails the command with an error and leaves the kernel untouched.

**Version 1.1.17** | [Releases](https://castle.great-morpho.ts.net:3000/jonerik/stormwall/releases) | MIT license

## Contents

- [Install](#install)
- [Quick start](#quick-start)
- [Usage by dialect](#usage-by-dialect)
  - [nft mode](#nft-mode)
  - [iptables / ip6tables mode](#iptables--ip6tables-mode)
  - [iptables-save / iptables-restore](#iptables-save--iptables-restore)
  - [pfctl mode](#pfctl-mode)
- [Inspecting kernel state](#inspecting-kernel-state)
- [Environment variables](#environment-variables)
- [Required kernel modules](#required-kernel-modules)
- [Drop-in compatibility for tools that probe `iptables --version`](#drop-in-compatibility-for-tools-that-probe-iptables---version)
- [Multi-mode dispatch / symlink layout](#multi-mode-dispatch--symlink-layout)
- [Common patterns](#common-patterns)
- [Debugging](#debugging)
- [nft compatibility](#nft-compatibility)
- [iptables compatibility](#iptables-compatibility)
- [pf.conf translation](#pfconf-translation)
- [pfSense Docker container](#pfsense-docker-container)
- [Architecture](#architecture)
- [Test suites](#test-suites)
- [Performance](#performance)
- [Build from source](#build-from-source)
- [Known gaps](#known-gaps)
- [Release notes](#release-notes)
- [License](#license)

---

## Install

### One-liner (any Linux)

Auto-detects arch, downloads the latest published `.jpkg`, drops
`bin/stormwall` and `bin/pfctl` (plus license and man pages, when shipped)
under `/usr/local`. **No system paths touched** by default —
`/usr/sbin/iptables`, `/sbin/iptables`, `/etc/`, etc. are all left alone:

```sh
curl -fsSL https://raw.githubusercontent.com/stormj-UH/jonerix/main/packages/core/stormwall/install.sh | sh
```

When run interactively, the script asks once whether to also create the
`nft` / `iptables` / `ip6tables` / `iptables-{save,restore}` /
`ip6tables-{save,restore}` dispatch symlinks under `$PREFIX/bin`. Default
answer is **no** — answer `y` to opt in, or pass `--with-symlinks`
non-interactively. Either way, only `$PREFIX/bin` is touched; the
system's own `/usr/sbin/iptables` is never replaced.

The script is **strict POSIX shell** — validated with `dash -n`, `mksh -n`,
and `shellcheck -s sh`. Works under `dash`, `busybox ash`, `mksh`, `bash`.
Required tools on the target host: `curl` or `wget`, `zstd`, `tar`, `od`,
`dd`, `install`. Distro-specific install hints are printed if any are
missing. No root needed if you `--prefix` somewhere writable.

| Flag                   | Default       | Effect                                                                  |
|------------------------|---------------|-------------------------------------------------------------------------|
| `--prefix DIR`         | `/usr/local`  | install under `$DIR/bin` and `$DIR/share`                                |
| `--version VER`        | `1.1.17`      | `.jpkg` version to fetch, or to pick up from the current directory       |
| `--arch ARCH`          | `uname -m`    | override autodetect; `aarch64` or `x86_64`                              |
| `--with-symlinks`      | off           | also create dispatch symlinks for `nft`, `iptables`, `iptables-save`, `iptables-restore`, `ip6tables`, `ip6tables-save`, `ip6tables-restore` under `$PREFIX/bin` |
| `--no-symlinks`        | (default)     | explicit scriptable opt-out                                             |
| `--no-prompt`, `--yes` | off           | non-interactive; honor flags only                                       |
| `-h`, `--help`         |               | show full usage                                                          |

Long-form `--key=value` is accepted for every flag that takes an argument.

```sh
# Install into ~/.local instead of /usr/local
curl -fsSL https://raw.githubusercontent.com/stormj-UH/jonerix/main/packages/core/stormwall/install.sh \
  | sh -s -- --prefix "$HOME/.local"

# Pin a specific version
curl -fsSL https://raw.githubusercontent.com/stormj-UH/jonerix/main/packages/core/stormwall/install.sh \
  | sh -s -- --version 1.1.15

# Opt in to nft/iptables/... dispatch symlinks (no prompt)
curl -fsSL https://raw.githubusercontent.com/stormj-UH/jonerix/main/packages/core/stormwall/install.sh \
  | sh -s -- --with-symlinks --no-prompt
```

The mirrored script and this repository's `install.sh` can differ in
their default version: the mirror's follows what has been published
there (1.1.15 as of 2026-11-18), this one's follows `Cargo.toml`. To
install a tree that is not published yet, build a package and run the
installer beside it; it prefers a matching `.jpkg` in the current
directory over a download:

```sh
cargo build --release --bin stormwall --bin pfctl
./mkjpkg.sh                       # writes stormwall-<version>-<arch>.jpkg
sh install.sh --prefix "$HOME/.local" --with-symlinks --no-prompt
```

### jonerix users

You don't need the script. Use `jpkg`:

```sh
jpkg install stormwall
```

The recipe in this repository installs `stormwall`, `pfctl`, and the
seven dispatch symlinks (`nft`, `iptables`, `ip6tables`, and the
`-save` / `-restore` pairs) into the package's `bin/`. It creates
nothing under `/sbin` or `/usr/sbin`. A daemon that hard-codes
`/usr/sbin/iptables` needs a link there, made by whoever installs that
daemon.

### Where the bits come from

- **install.sh source:** mirrored from this repo into [`stormj-UH/jonerix`](https://github.com/stormj-UH/jonerix/blob/main/packages/core/stormwall/install.sh) (canonical at `castle.great-morpho.ts.net` is private Tailscale).
- **`.jpkg` packages:** mirrored to GitHub Releases at [`stormj-UH/jonerix`](https://github.com/stormj-UH/jonerix/releases/tag/packages) — the script downloads `stormwall-<VERSION>-<ARCH>.jpkg` from there directly, no auth required.

---

## Quick start

```sh
# nft mode — same syntax as the upstream nft CLI
sudo stormwall list ruleset
sudo stormwall add table inet filter
sudo stormwall 'add chain inet filter input { type filter hook input priority filter ; policy drop ; }'
sudo stormwall add rule inet filter input ct state established,related accept
sudo stormwall add rule inet filter input tcp dport 22 accept

# iptables mode (after `--with-symlinks` install or via the jonerix recipe)
sudo iptables -L
sudo iptables -A INPUT -p tcp --dport 22 -j ACCEPT
sudo iptables-save > /etc/iptables/rules.v4

# pfctl mode
sudo pfctl -sr                   # show rules
sudo pfctl -f /etc/pf.conf       # apply

# Apply a multi-rule batch from a file (nft mode)
sudo stormwall -f /etc/nftables/firewall.nft

# Same, dry-run only — parser + lower validation, no kernel apply
sudo stormwall -c -f /etc/nftables/firewall.nft

# pf-mode dry run, no root needed (parser-only)
stormwall --pf --dump-exprs -f /etc/pf.conf
```

---

## Usage by dialect

### nft mode

The default dispatch when invoked as `stormwall` or `nft`. Mirrors the
`nft(8)` command surface.

```
Usage: stormwall [ options ] [ cmds... ]

Options:
  -h, --help                Show this help
  -v, --version             Show version information
  -V                        Extended version / capability info
  -f, --file <filename>     Read input from <filename> (use - for stdin)
  -i, --interactive         Read commands from an interactive REPL
  -c, --check               Check commands only; do not apply to kernel
  -a, --handle              Show object handles in output
  -s, --stateless           Omit stateful counters / byte counts
  -n, --numeric             Fully numeric output (addresses + protocols)
  -y, --numeric-priority    Numeric chain priorities
  -p, --numeric-protocol    Numeric layer-4 protocol numbers
  -j, --json                JSON output for list operations
  -t, --terse               Omit set element content in output
  -e, --echo                Print the handle of each rule added
  -D, --define NAME=VALUE   Set a preprocessor variable
  -I, --include-path <dir>  Add <dir> to the include search path

pf mode (when --pf is given or invoked as pfctl):
  --pf                      Parse input as pf.conf(5) instead of nft
  --dump-exprs              Parse only; dump netlink IR (for testing)
```

**Examples:**

```sh
# Add a table + chain + rule
sudo stormwall add table ip filter
sudo stormwall 'add chain ip filter input { type filter hook input priority filter ; policy accept ; }'
sudo stormwall add rule ip filter input tcp dport 22 accept

# List
sudo stormwall list ruleset
sudo stormwall list table ip filter
sudo stormwall list chain ip filter input

# Atomic batch from file
sudo stormwall -f /etc/nftables/firewall.nft

# Dry-run a batch (parser + lower validation, no kernel apply)
sudo stormwall -c -f /etc/nftables/firewall.nft

# JSON output for tooling
sudo stormwall -j list ruleset

# Interactive REPL
sudo stormwall -i
```

### iptables / ip6tables mode

Activated when invoked as `iptables`, `ip6tables`, or any of the
`*-save` / `*-restore` variants. Mirrors the `iptables(8)` command
surface. See [iptables compatibility](#iptables-compatibility) below for
the full operation/match/target surface.

```sh
# Append a rule
sudo iptables -A INPUT -p tcp --dport 22 -m conntrack --ctstate NEW -j ACCEPT

# Insert at position 1
sudo iptables -I INPUT 1 -i lo -j ACCEPT

# Delete a rule by spec (it must have been added through iptables)
sudo iptables -D INPUT -p tcp --dport 22 -j ACCEPT

# Replace rule N
sudo iptables -R INPUT 3 -p tcp --dport 22 -j DROP

# Rename a user chain
sudo iptables -E OLDNAME NEWNAME

# Default policy on a built-in
sudo iptables -P FORWARD DROP

# Create / delete user chains
sudo iptables -N MYCHAIN
sudo iptables -F MYCHAIN
sudo iptables -X MYCHAIN
sudo iptables -X            # delete every empty user chain in this table

# Zero counters
sudo iptables -Z

# Check whether a rule exists (exit 0 if it does)
sudo iptables -C INPUT -p tcp --dport 22 -j ACCEPT && echo "rule exists"

# IPv6 — same surface, different family
sudo ip6tables -A INPUT -s fe80::/10 -j DROP
```

The `-w` / `-W` xtables-lock flags are accepted for compatibility (no-op).
`-4`/`--ipv4` and `-6`/`--ipv6` are accepted; family is normally inferred
from the binary name.

### iptables-save / iptables-restore

```sh
# Dump filter + nat + mangle + raw + security
sudo iptables-save > /etc/iptables/rules.v4

# Or scope to one table
sudo iptables-save -t nat

# Restore atomically (single nft batch under the hood)
sudo iptables-restore < /etc/iptables/rules.v4

# Restore but parse-validate only
sudo iptables-restore --test < /etc/iptables/rules.v4

# Don't flush before restore (additive; default is flush-then-restore)
sudo iptables-restore -n < /etc/iptables/rules.v4
```

`iptables-save` writes one `-A` line for every rule added through the
iptables front end, and `iptables-save | iptables-restore` reproduces
them. A rule added in nft or pf syntax has no iptables form: the dump
carries a comment line naming its nft handle in its place, and a
restore of that dump drops it. See
[iptables compatibility](#iptables-compatibility) for how this works.

### pfctl mode

Activated when invoked as `pfctl`, through a symlink to `stormwall` or
as the standalone binary. FreeBSD-compatible `pfctl(8)` shim that parses
a subset of `pf.conf(5)` (listed under
[pf.conf translation](#pfconf-translation)) and lowers it to the same
nf_tables backend.

```
usage: pfctl [-f file] [-nf file] [-e|-d] [-D] [-sr|-sn|-ss|-si|-sa|-sT|-st|-sm]
             [-t table -T show|add|delete|flush|kill [addr ...]]
             [-F states|Sources|all] [-k host] [-M -k label -k str]
             [-a anchor -f file] [-o basic] [-q] [-v] [--version]

  -f file        Load and apply pf rules from file
  -nf file       Parse-check only (do not apply)
  -e / -d        Enable / disable the packet filter
  -D             Daemon mode: stay resident, SIGHUP reload, SIGTERM exit
                 PID written to /var/run/pfctl.pid (override: PFCTL_PID_FILE)
  -s<x>          Show: r=rules n=NAT s=state i=info a=all T=tables t=timeouts
                       m=memory, I=interfaces, q=queues
  -F <what>      Flush: states, Sources, all
  -t T -T <cmd>  Table operations: show, add, delete, flush, kill
  -k host        Kill states matching host
  -q             Quiet — suppress non-error output
  -v             Verbose (repeat for more detail)
```

```sh
# Apply a pf.conf
sudo pfctl -f /etc/pf.conf

# Parse-check only
sudo pfctl -nf /etc/pf.conf

# Show running rules (printed in nft syntax, from table `ip pf`)
sudo pfctl -sr

# Show NAT rules
sudo pfctl -sn

# Show all (rules + NAT + state + info + tables + timeouts)
sudo pfctl -sa

# Daemon mode for SIGHUP-reload service patterns
sudo pfctl -D -f /etc/pf.conf
# kill -HUP $(cat /var/run/pfctl.pid)
```

---

## Inspecting kernel state

stormwall is a thin layer over the real `nf_tables` kernel state, and
the kernel holds the single source of truth. **The nft dialect sees
everything**: a rule added with `iptables -A INPUT ...` or loaded from a
`pf.conf` shows up in `nft list ruleset`. The other two dialects see
their own rules. `iptables -S`, `-L` and `iptables-save` print the rules
added through iptables and flag the rest (a comment line in the dump, a
warning on stderr from `-S`, a placeholder row in `-L`). `pfctl -sr`
prints table `ip pf`, where pf rules live, in nft syntax.

iptables rules live in tables `ip filter`, `ip nat` and so on, with
lowercase base chains (`input`, `forward`). Upstream `iptables-nft`
names its base chains in uppercase, so the two tools do not see each
other's chains: run one or the other on a host, not both.

### Quick state dump (any dialect)

```sh
# Human-readable, every table / chain / rule / set / map / object
sudo stormwall list ruleset

# As nft text — same view
sudo nft list ruleset

# JSON, for jq / tooling
sudo stormwall -j list ruleset

# As iptables-save dump
sudo iptables-save
sudo ip6tables-save
```

### Scoped views

```sh
# One table
sudo nft list table ip filter
sudo nft list table inet ts-input          # tailscale's hook table
sudo nft list table ip mangle              # connmark / TOS rewrites

# One chain
sudo nft list chain ip filter input
sudo nft list chain ip nat postrouting

# Just the chain definitions (no rules)
sudo nft list chains

# All tables across all families (ip, ip6, inet, bridge, netdev, arp)
sudo nft list tables

# Rule handles (so you can `delete rule ... handle N`)
sudo stormwall -a list ruleset
```

### Stateful object inspection

```sh
# Show named counters / quotas / limits
sudo nft list counters
sudo nft list limits
sudo nft list quotas
sudo nft list counters table ip filter     # scoped to one table

# Show named sets and their elements
sudo nft list sets
sudo nft list set ip filter blocked-ips

# Show flowtables (offload acceleration)
sudo nft list flowtables
```

### iptables-style listing

```sh
# All chains in the filter table (the counter columns read 0; see below)
sudo iptables -L -v

# Numeric (don't resolve IPs / ports)
sudo iptables -L -n

# Combined: numeric + verbose + line numbers
sudo iptables -L -n -v --line-numbers

# One chain
sudo iptables -L FORWARD -n -v

# Show rules in restore format (machine-readable)
sudo iptables -S
sudo iptables -S FORWARD

# Verify a specific rule exists (exit code 0 = present)
sudo iptables -C INPUT -p tcp --dport 22 -j ACCEPT && echo yes || echo no

# Per-table listing
sudo iptables -t nat -L POSTROUTING -n -v
sudo iptables -t mangle -L
sudo iptables -t raw -L
```

### pfctl-style listing

```sh
# Rules (filter, in pf.conf syntax)
sudo pfctl -sr

# NAT rules
sudo pfctl -sn

# Active state table (conntrack)
sudo pfctl -ss

# Interface list
sudo pfctl -sI

# Tables and their addresses
sudo pfctl -sT
sudo pfctl -t my_block_list -T show

# Everything at once
sudo pfctl -sa
```

### Compact one-liners for monitoring

```sh
# Count rules per chain
sudo nft -j list ruleset | jq '.nftables[] | select(.rule) | .rule.chain' | sort | uniq -c

# Tail packet drops (when a chain has DROP rules with counters)
watch -n 1 'sudo nft list table ip filter | grep -A1 "drop"'

# What chains are hooked at INPUT priority filter (0)?
sudo nft list ruleset | grep -B1 'hook input priority filter'

# All tables a process installed (e.g. tailscaled installs to inet ts-input)
sudo nft list tables | grep ts-

# Quick health check — every chain that's hooked plus its table
sudo nft -a list ruleset | grep -E 'hook|table '

# Top-N rules by packet count (filter table)
sudo nft -j list ruleset | \
  jq -r '.nftables[] | select(.rule.expr[]?.counter) |
         "\(.rule.expr[].counter.packets // 0)\t\(.rule.chain)\t\(.rule.handle)"' \
  | sort -rn | head
```

### Counter / state reset

```sh
# Zero the counters of every rule in a chain or a table
sudo iptables -Z FORWARD
sudo nft 'reset rules chain ip filter forward'
sudo nft 'reset rules table ip filter'

# Reset a single named counter
sudo nft 'reset counter ip filter dropped'

# Clear conntrack state (forces re-evaluation; needs conntrack-tools)
sudo conntrack -F
```

### What stormwall version are you running?

```sh
# Invoked as stormwall: self-identify
stormwall --version
# stormwall 1.1.17

# Extended — capability summary plus version
stormwall -V

# Invoked as iptables or nft: answer as the tool being replaced, so
# version-probe regexes match
iptables --version
# iptables v1.8.10 (nf_tables)

nft --version
# nftables v1.1.3 (Commodore Bullmoose #4)

pfctl --version
# pfctl (stormwall) 1.1.17
```

---

## Environment variables

| Variable                | Values                                  | Effect                                                                                                                                                                                                                                                                                                                                                                |
|-------------------------|-----------------------------------------|------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| `STORMWALL_TEST_MODE`   | unset / `1` / `nft` / `iptables`         | Impersonate upstream version strings on `--version`. *unset* (default): self-identify as stormwall. *`1`* or *`nft`*: emit byte-identical strings to upstream `nft 1.1.3`. *`iptables`*: emit `iptables v1.8.10 (nf_tables)` for tools (tailscaled, firewalld, NetworkManager, dockerd libnetwork) that pattern-match `iptables\s+v(\d+)\.(\d+)\.(\d+)`. When the variable is unset, invocation as `iptables` (or any of its family) acts as `iptables` and invocation as `nft` acts as `nft`, so consumers parsing `--version` get the expected text with no configuration; any other value, such as `0`, turns impersonation off. |
| `STORMWALL_NLDUMP`      | path                                     | **Debug builds only.** Every outgoing netlink batch is appended to `<path>` as a hex dump (one record per batch, prefixed with `---`, 16 bytes per row) and nothing is sent to the kernel. A release build, which is what the package ships, has no dump mode: with the variable set every command that would talk to the kernel fails with an error naming the variable, sends nothing and writes no file, so a set variable can neither skip a firewall load silently nor turn an expected dry run into a real change. |
| `STORMWALL_PF_CBQ_FALLBACK` | `hfsc` / `error`                     | pf-mode CBQ qdisc fallback strategy when the kernel rejected CBQ (Linux 6.5+ removed it). `hfsc` (default): silently rewrite to HFSC. `error`: surface as an error and refuse to apply.                                                                                                                                                                                |
| `PFCTL_PID_FILE`        | path                                     | Override default `/var/run/pfctl.pid` location for `pfctl -D` daemon mode.                                                                                                                                                                                                                                                                                              |

---

## Required kernel modules

stormwall only does the netlink dance. The actual rule semantics depend
on kernel modules that may not be loaded by default. Most auto-load on
demand on stock kernels (Debian, Alpine, Ubuntu, jonerix-with-pre_install).
On bare configurations or container hosts you may need to `modprobe`
them.

| Module                                       | Required for                                                                                              |
|----------------------------------------------|-----------------------------------------------------------------------------------------------------------|
| `nf_tables`                                  | every nft-family rule (usually built-in or autoloaded)                                                     |
| `nft_reject` + `nft_reject_ipv4` / `_ipv6`   | `iptables -j REJECT` (any form). Without these the kernel returns `ENOENT` at NEWRULE and stormwall surfaces it as `iptables: No such file or directory`. |
| `nft_log`                                    | `iptables -j LOG`                                                                                          |
| `nft_limit`                                  | `iptables -m limit`                                                                                        |
| `nft_redir`                                  | `iptables -j REDIRECT`                                                                                     |
| `nft_queue`                                  | `iptables -j NFQUEUE`                                                                                      |
| `nft_ct`                                     | `iptables -j CT`, `-m connmark`, `-m conntrack`                                                            |
| `nft_connlimit`                              | `iptables -m connlimit`                                                                                    |
| `nft_hash` / `nft_numgen`                    | `iptables -m hashlimit`, `-m statistic --mode random`                                                      |
| `nft_meta` / `nft_socket` / `nft_fib`        | meta keys, `-m socket`, `-m rpfilter`                                                                      |
| `bridge` + `br_netfilter`                    | bridged-frame visibility for forwarding rules                                                              |
| `overlay`                                    | dockerd's overlay2 storage driver                                                                          |
| `veth`                                       | container ↔ host interface pair                                                                            |

The `extra/docker` jonerix package's `pre_install` hook prompts to load
the bridge / br_netfilter / veth / overlay / nft_reject / nft_log /
nft_limit / nft_redir modules at install time. For tailscaled / dockerd /
kubernetes hosts, run all of the above once at boot.

---

## Drop-in compatibility for tools that probe `iptables --version`

Several daemons run `iptables --version` and parse the output to decide
whether to use the legacy or nft-backend command set. With
`STORMWALL_TEST_MODE=iptables` (auto-set when invoked as `iptables`),
stormwall returns:

```
iptables v1.8.10 (nf_tables)
```

— the format the upstream nf_tables variant of `iptables` emits, and the
one these daemons match:

- **tailscaled** refuses to start unless it can extract
  `(\d+)\.(\d+)\.(\d+)` from the output.
- **dockerd / libnetwork** shells out to `iptables`, `iptables-save` and
  `ip6tables`, and checks for rules with `iptables -C` before adding
  them. It looks in `/usr/sbin` and `/sbin` as well as `PATH`.
- **firewalld**, **NetworkManager**, **kube-proxy**, **fail2ban** and
  **ufw** probe the version before choosing a backend.

Passing the version probe is what this section promises. Whether a
daemon's whole rule set installs is a separate question, and the answer
is tested only where a harness exists: `tests/firewalld-smoke.sh` and
`tests/consumer-matrix.sh` cover firewalld, fail2ban and ufw.
`tests/docker29-replay-iptables.sh` and `tests/docker29-replay-nftables.sh`
replay the firewall commands of Docker Engine 29.10.2, taken from its
source, in both of its firewall backends: daemon start, a user network
with IPv6, an internal network, containers with published ports, stop,
network removal and restart. They check every command's result and the
rules left at each step; 1.1.17 passes both without a finding (1.1.16:
5 and 9 findings). No harness runs dockerd itself, tailscaled,
NetworkManager or kube-proxy against stormwall. A rule one of them needs and stormwall
cannot express fails with an error naming the option; see
[iptables compatibility](#iptables-compatibility) for the refused list.

---

## Multi-mode dispatch / symlink layout

```
bin/stormwall                    real binary (~1.6 MB ELF, static)
bin/pfctl                        real binary (~1.0 MB; the pf front end alone)
bin/iptables           → stormwall   (filter/nat/mangle/raw/security; ip family)
bin/iptables-save      → stormwall   (dump the iptables rules in save form)
bin/iptables-restore   → stormwall   (atomic restore from a save dump)
bin/ip6tables          → stormwall   (same as iptables, ip6 family)
bin/ip6tables-save     → stormwall
bin/ip6tables-restore  → stormwall
bin/nft                → stormwall   (nft(8) command surface)
```

`bin/` is `$PREFIX/bin` for `install.sh --with-symlinks` and the
package's own `bin/` for the jonerix recipe. A `pfctl` symlink to
`stormwall` works the same as the standalone binary. Nothing here
creates links in `/sbin` or `/usr/sbin`; daemons that look there
(dockerd, tailscaled) need them made separately.

The argv[0] dispatch happens at the top of `main()`: stormwall inspects
its own basename and routes into the matching dialect's parser and
lowerer. **There is no sub-process spawn.** Everything stays in one
process, and one rule batch is one netlink transaction whichever dialect
was invoked.

---

## Common patterns

### Open SSH on port 22 and accept established conntrack

```sh
sudo iptables -A INPUT -i lo -j ACCEPT
sudo iptables -A INPUT -m conntrack --ctstate ESTABLISHED,RELATED -j ACCEPT
sudo iptables -A INPUT -p tcp --dport 22 -j ACCEPT
sudo iptables -P INPUT DROP
```

### Port-forward 80 → 8080 (Docker-style)

```sh
sudo iptables -t nat -A PREROUTING -p tcp --dport 80 -j REDIRECT --to-ports 8080
sudo iptables -t nat -A OUTPUT -d 127.0.0.1 -p tcp --dport 80 -j REDIRECT --to-ports 8080
```

### Connmark slicing (tailscale-style)

```sh
# Restore from ct mark on prerouting
sudo iptables -t mangle -A PREROUTING \
    -m conntrack --ctstate ESTABLISHED,RELATED \
    -j CONNMARK --restore-mark --nfmask 0xff0000 --ctmask 0xff0000

# Save to ct mark on output (for new connections we marked ourselves)
sudo iptables -t mangle -A OUTPUT \
    -m conntrack --ctstate NEW -m mark --mark 0x10000 \
    -j CONNMARK --save-mark --nfmask 0xff0000 --ctmask 0xff0000
```

### Rate-limit new SSH connections

```sh
# At most 4 new connections a minute, all sources together. Per-source
# limits (-m recent --hitcount, -m hashlimit --hashlimit-mode) are
# refused; write those in nft syntax with a dynamic set.
sudo iptables -A INPUT -p tcp --dport 22 -m conntrack --ctstate NEW \
    -m limit --limit 4/min --limit-burst 4 -j ACCEPT
sudo iptables -A INPUT -p tcp --dport 22 -m conntrack --ctstate NEW -j DROP
```

### MASQUERADE behind a NAT box

```sh
sudo iptables -t nat -A POSTROUTING -o eth0 -j MASQUERADE
sudo sysctl -w net.ipv4.ip_forward=1
```

### Time-of-day match (business hours only)

```sh
# Times are UTC, as in iptables without --kerneltz (which stormwall
# refuses). A window may cross midnight (--timestart 22:00 --timestop
# 06:00). Upstream nft aborts when it lists the weekday set this
# creates; stormwall's own `list` prints it.
sudo iptables -A INPUT -p tcp --dport 8080 \
    -m time --timestart 09:00 --timestop 17:00 --weekdays Mon,Tue,Wed,Thu,Fri \
    -j ACCEPT
```

### IPv6 link-local DROP + reverse-path filter

```sh
sudo ip6tables -A INPUT -s fe80::/10 -j DROP
sudo ip6tables -A INPUT -m rpfilter --invert -j DROP
```

### TCP MSS clamp on outgoing forwards (tunnel use case)

```sh
sudo iptables -t mangle -A FORWARD -p tcp --tcp-flags SYN,RST SYN \
    -j TCPMSS --clamp-mss-to-pmtu
```

### Logging dropped packets at a low rate

```sh
sudo iptables -A INPUT -m limit --limit 5/min --limit-burst 10 \
    -j LOG --log-prefix "DROP: " --log-level 4
sudo iptables -A INPUT -j DROP
```

---

## Debugging

### Verify a rule installed

```sh
# Direct check — exit 0 if iptables added a matching rule to the chain
sudo iptables -C INPUT -p tcp --dport 22 -j ACCEPT && echo found

# What's actually in the kernel?
sudo nft list table ip filter
```

### Dump the netlink wire bytes

```sh
# Debug build only (cargo build, without --release): append every
# NLM_F_REQUEST batch as a hex dump to /tmp/nl.log. Nothing is sent to
# the kernel, so this works without root and without nf_tables.
STORMWALL_NLDUMP=/tmp/nl.log target/debug/stormwall add table ip t
xxd -r -p < /tmp/nl.log | hexdump -C | head      # quick visual decode
```

This is the deepest level of debug: it shows the bytes a given command
would send. The packaged release binary refuses to run a kernel
operation while `STORMWALL_NLDUMP` is set.
The `tests/pf-parity.sh` harness does exactly this comparison, offline.

### Common errors

| Error                                                                | Cause                                                                                | Fix                                                              |
|----------------------------------------------------------------------|--------------------------------------------------------------------------------------|------------------------------------------------------------------|
| `syntax error, unexpected 'X' in rule: expression not supported`     | The nft parser does not implement `X`. Nothing was installed                         | Rewrite the rule with supported expressions; see [nft compatibility](#nft-compatibility) |
| `syntax error, unexpected 'X': not a valid value for a N-byte field` | `X` is not a number, address or known name for that field                            | Use the numeric value                                            |
| `iptables: -m NAME …` / `-j NAME is not supported …` (exit 2)        | The option has no nf_tables form stormwall can build                                 | See the refused list under [iptables compatibility](#iptables-compatibility) |
| `iptables: rule not supported by the nf_tables backend: …`           | The option lowered to nft text the nft parser does not implement (`-m esp`, `-m ah`, the IPv6 extension-header matches) | Write the rule in nft syntax with upstream nft, or drop the match |
| `iptables: Bad rule (does a matching rule exist in that chain?).`    | `-C` or `-D <spec>` found no rule with that spec among those iptables added          | List with `iptables -S`; delete nft-added rules by handle        |
| `iptables: No such file or directory (os error 2)`                   | A required `nft_*` kernel module isn't loaded, or a set named by `-m set` / `-m recent` does not exist | `modprobe` the module; create the set with `nft add set` first |
| `iptables: Value too large for data type (os error 75)`              | A `--reject-with` kind that the kernel doesn't accept on this family                  | Try a different kind, or drop `--reject-with`                    |
| `iptables: Invalid argument (os error 22)`                           | Family/table mismatch (e.g. nat-only target on filter), bad mask                      | Check the table and chain the target belongs in                  |
| `Error: Operation not permitted (os error 1)`                        | Running unprivileged. nf_tables needs `CAP_NET_ADMIN`                                 | Run via `sudo` or grant the capability                           |
| `cannot allocate memory: Cannot allocate memory (os error 12)`       | Set / map exceeds kernel `nft_set_size` limit                                        | Split the set, or raise the limit at module load                 |
| `failed to extract iptables version from [stormwall …]`              | Consumer (tailscaled, firewalld) ran a binary not named `iptables`                    | Put the symlink layout above in place                            |
| `json: rule in T C carries an "expr" list …`                         | JSON input cannot read rule expressions                                              | Load rules from nft text                                         |

A `-j NAME` that is not a built-in target creates an empty chain `NAME`
and jumps to it; upstream iptables fails instead. A misspelled target
(`-j ACCPET`) therefore installs a jump to an empty chain, and the packet
falls through to the next rule. Check `iptables -S` after scripted edits.

### Live trace what dockerd / tailscaled is doing

```sh
# Safe iptables tracer (no fork bomb risk: exec -a with absolute target)
sudo tee /usr/local/bin/iptables-trace.sh >/dev/null <<'EOF'
#!/bin/sh
printf "[%s] %s\n" "$(date +%H:%M:%S.%N)" "$*" >> /var/log/iptables-trace.log
exec -a iptables /bin/stormwall "$@"
EOF
sudo chmod +x /usr/local/bin/iptables-trace.sh
sudo touch /var/log/iptables-trace.log

# Point /usr/sbin/iptables at the tracer (keep the original symlink as backup)
sudo cp -d /usr/sbin/iptables /usr/sbin/iptables.bak
sudo ln -sf /usr/local/bin/iptables-trace.sh /usr/sbin/iptables

# Restart the daemon you want to observe; tail the log
sudo rc-service docker restart
sudo tail -f /var/log/iptables-trace.log

# Restore when done
sudo mv /usr/sbin/iptables.bak /usr/sbin/iptables
```

The `exec -a` form preserves `argv[0]` so stormwall picks the iptables
dialect, and there's no sub-process / fork — it's a true exec
replacement.

### Live monitor netlink notifications

stormwall does not implement `nft monitor`. Use upstream nft for it; it
reports whatever stormwall installs, since both talk to the same kernel
tables:

```sh
sudo /usr/sbin/nft monitor          # every event
sudo /usr/sbin/nft monitor rules    # rule events only
```

---

## nft compatibility

The tables below list what the nft front end implements. Anything not
listed is refused with a syntax error. `tests/rule-diff.sh` holds the
tables to account: it installs each rule of a corpus with stormwall and
with upstream nft and requires the kernel to end up holding the same
thing.

### Supported operations

| Command                                                                       | Status     |
|-------------------------------------------------------------------------------|------------|
| `add/create/delete/destroy table`                                             | Working    |
| `add/create/delete chain` (base + regular)                                    | Working    |
| `add/insert/replace/delete rule`                                              | Working    |
| `list table/tables/chain/chains/rules/ruleset`                                | Working    |
| `list sets/maps/counters/quotas/limits/objects/flowtables`                    | Working    |
| `list meters`, `list synproxys`                                               | Not implemented |
| `flush table/chain/ruleset`                                                   | Working    |
| `rename chain`                                                                | Working    |
| `add/delete set`, `add/delete element`                                        | Working    |
| `reset rules/counters/quotas`                                                 | Working    |
| `monitor`                                                                     | Not implemented |
| Named objects: counter, quota, limit, ct helper/timeout/expectation, synproxy, secmark, tunnel | Working |
| `-f` file input (one atomic transaction), `-i` interactive REPL               | Working    |
| `-a` show handles, `-s` stateless, `-c` check                                 | Working    |
| `-e` echo                                                                     | Prints the new rule's handle, not the rule |
| `-o` optimise                                                                 | Accepted and ignored |
| `-j` JSON output                                                              | Working (19/20 against upstream) |
| `-j -f file.json` input                                                       | Tables, chains, sets and elements. A rule with an `expr` list is refused |
| `-nn`/`-y`/`-p` numeric output                                                | Working (6/6)   |
| `define`/`redefine`/`undefine` (incl. hyphenated names)                       | Working    |

### Rule expressions

| Expression                                                          | Status   |
|---------------------------------------------------------------------|----------|
| `ip saddr/daddr/protocol/length/id/frag-off/ttl/checksum/dscp/ecn`  | Working  |
| `ip6 saddr/daddr/nexthdr/hoplimit/length/flowlabel/dscp`            | Working  |
| Header writes: `ip dscp/ecn/ttl/id/frag-off set`, `ip6 dscp/ecn/hoplimit set` (the same expressions as nft, checksum kept right) | Working |
| Prefixes, ranges, `!=`, and `<` `<=` `>` `>=` on any field           | Working  |
| `tcp/udp sport/dport`, `tcp flags` (plain, `/` and `&` mask forms)  | Working  |
| `tcp option maxseg size set N` / `set rt mtu`                       | Working  |
| `icmp type/code`, `icmpv6 type/code`                                | Working  |
| `ether saddr/daddr/type`                                            | Working; outside bridge tables the rule first tests for an Ethernet device (`meta iiftype ether`), as nft does |
| `meta iifname/oifname` (with `*` wildcard), `iif/oif` (by name or index), `mark`, `l4proto`, `nfproto` (inet only, as in nft), `protocol`, `skuid/skgid`, `length`, `pkttype`, `secpath`, `cpu`, `cgroup`, `day`, `hour` (a window may cross midnight); without the word `meta` where nft allows it (`iif lo`, `mark 0x1`) | Working |
| `meta mark/priority/nftrace set VALUE`, `meta mark set meta|ct mark [and|or|xor N]` | Working |
| `ct state/status/direction/mark/zone/helper`, `ct count [over] N`   | Working  |
| `ct mark/zone set VALUE`, `ct mark set meta|ct mark [and|or|xor N]` | Working  |
| `counter`, `log` (prefix, level, group, flags), `limit rate`        | Working  |
| Named counters, quotas, limits                                      | Working  |
| `accept/drop/return/jump/goto/continue`                             | Working  |
| Anonymous chain bindings (`jump { ... }`, `goto { ... }`)           | Working  |
| `masquerade`, `snat`, `dnat`, `redirect`, with ports and port ranges, IPv4 and IPv6 | Working; a port needs an earlier transport-protocol match (`tcp dport 80`, `meta l4proto { tcp, udp }`), as in nft |
| `notrack`, `reject [with ...]`, `dup`, `fwd`, `synproxy`, `tproxy`, `queue` | Working |
| Anonymous and named sets, interval sets, maps, vmaps, including sets of marks, uids, interface indexes and interface names | Working  |
| Named sets with a concatenated type (`type ipv4_addr . inet_service`) | Declared and filled with numbers and addresses; no rule can use one, since concatenations in rules are refused |
| Dynamic sets (timeout, `flags dynamic`)                             | Working  |
| `fib` (`type`, `oif`, `oifname`), `jhash`, `numgen`, `socket`, `rt` | Working  |
| `flowtable`                                                         | Working  |
| `define` variable substitution                                      | Working  |

**Refused**, each with an error that names the word: `esp`, `ah`, `sctp`,
`dccp`, and the IPv6 extension headers (`frag`, `hbh`, `rt type`, `dst`,
`mh`); `vlan`; `tcp option` matches; `meta random`; service names in place of
port numbers (`tcp dport ssh`); concatenated keys in a rule
(`ip saddr . tcp dport @set`, `{ 22 . 10.0.0.0/8 }`) and names in a
concatenated set element; a set of `meta hour` windows; `ip6 ecn`
matches. Like nft, stormwall also refuses `meta nfproto` outside inet
tables, and a NAT port with no transport-protocol match.

**Known differences from upstream** that do not fail: a `meta day { … }`
set installs and matches, but upstream nft aborts when it lists it.
`meta nfproto ipv4` in an ip table (`ipv6` in ip6), always true there, is
taken where nft refuses it, so that listings of rules made by 1.1.16,
which carry that test, load back. A prefix on a byte boundary
(`10.0.0.0/8`) loads the whole address and masks it, where nft loads
fewer bytes. In bridge and netdev tables stormwall writes the tests nft
writes, and in ip and ip6 tables none, as nft.

### Consumer compatibility

Wrappers and management tools that call `nft` under the hood use
stormwall when it is symlinked as `nft` on their path. The harnesses
that exercise them:

- **firewalld** — zone/service/rich-rule operations (`tests/firewalld-smoke.sh`)
- **iptables-translate** — 10/10 common rule shapes (`tests/iptables-translate-parity.sh`)
- **fail2ban**, **ufw** — `tests/consumer-matrix.sh`

---

## iptables compatibility

The iptables front end lowers each rule to nft text and hands it to the
nft parser. A rule the parser cannot read in full is not installed.

**How listing works.** nf_tables rules do not translate back to iptables
syntax in general, and stormwall does not try. When it adds a rule it
stores the rule's spec, in `iptables-save` form, in the rule's userdata
beside the comment. `-S`, `-L`, `iptables-save`, `-C` and `-D <spec>`
read the spec back. Three consequences:

- A rule added in nft or pf syntax has no spec. `-C` and `-D <spec>` do
  not match it; `iptables-save` marks it with a comment line; `-S` warns
  on stderr; `-L` shows a placeholder row with its nft handle.
- `-C` and `-D <spec>` compare specs after normalising both, so
  `-p tcp --dport 22` matches a rule added as `-p tcp -m tcp --dport 22`.
- Userdata holds 256 bytes. A spec that does not fit beside the comment
  is not stored, and that rule then lists as an nft rule.

Rules carry no counter, so the packet and byte columns of `-L -v` and
the `[0:0]` fields of `iptables-save` always read zero.

### Operations

`-A`, `-I [n]`, `-D n`, `-D <spec>`, `-R n`, `-C`, `-L`, `-S`, `-F`,
`-Z`, `-N`, `-X`, `-P`, `-E`, `-h`, `-V`: all working, on tables
`filter`, `nat`, `mangle`, `raw` and `security`.

`-L` prints the standard header and the target, protocol, source and
destination columns; the options column shows the rest of the rule in
save syntax (`--dport 22 -m conntrack --ctstate NEW`) where iptables
prints `tcp dpt:22 ctstate NEW`. Addresses are never resolved to names.

### Targets

| Status | Targets |
|--------|---------|
| Working | `ACCEPT`, `DROP`, `RETURN`, user chains and `--goto`, `REJECT` (`--reject-with`), `LOG` (prefix, level, tcp/ip options, uid), `NFLOG`, `MASQUERADE` (incl. `--to-ports`, `--random-fully`), `SNAT`, `DNAT` (IPv4 and IPv6, with ports and port ranges), `REDIRECT --to-ports`, `MARK` (`--set-mark`, `--set-xmark`, `--and/--or/--xor-mark`, with masks), `CONNMARK` (set, save, restore, and/or/xor), `TPROXY` (`--on-port`, `--on-ip`, `--tproxy-mark`), `TRACE`, `NOTRACK`, `CT --notrack`, `CT --zone`, `CT --helper` (declares the `ct helper` object it names; needs `-p tcp` or `-p udp`), `NFQUEUE --queue-num [--queue-bypass]`, `TCPMSS` (`--set-mss`, `--clamp-mss-to-pmtu`; needs `-p tcp`), `DSCP` (IPv4 and IPv6), `TOS --set-tos` (whole byte, or with a mask that keeps or replaces the DSCP and ECN parts whole), `TTL --ttl-set`, `HL --hl-set`, `CLASSIFY`, `SET --add-set` |
| Refused | `CHECKSUM`; `NETMAP`; `TOS` with a mask that splits the DSCP or ECN bits, and `--and/--or/--xor-tos`; `TTL`/`HL` `--*-inc`/`--*-dec`; `TPROXY --tproxy-mark` with a mask; a NAT port (`--to-ports`, `ADDR:PORT`) without `-p` naming a protocol with ports. iptables installs a port mapping after `-p icmp` or `! -p tcp`; stormwall refuses it |

A `-j NAME` that names neither a built-in target nor an existing chain
is refused with iptables' message (`Chain 'NAME' does not exist`), and
so is `-A`, `-I` or `-R` on a chain that does not exist: create the
chain with `-N` first. Through 1.1.16 both created the chain.

### Match modules

| Status | Matches |
|--------|---------|
| Working | `-s`, `-d`, `-i`, `-o` (with `+` wildcard), `-p`, `-f`, each with `!` (`-s 0/0` and `-d 0/0` match any address, as in iptables; `! -d 0/0` is refused); `tcp`/`udp` (`--sport`, `--dport`, `--syn`, `--tcp-flags`); `icmp`, `icmpv6` type; `conntrack --ctstate`, `--ctorigsrc`, `--ctorigdst`, `--ctreplsrc`, `--ctrepldst`, `state`; `multiport`; `comment`; `mark`, `connmark` (with masks); `limit`; `addrtype`; `owner`; `set` (one direction; the set must exist); `mac`; `iprange`; `length`; `pkttype`; `dscp`; `ttl`, `hl`; `statistic` (random, nth); `helper`; `connbytes` (`--connbytes-dir` required, as in iptables); `time` (`--timestart/--timestop` in UTC, a window across midnight, `--weekdays`); `rpfilter`; `hashlimit` without a mode (one shared bucket, as iptables itself does) |
| Working, needs setup | `recent --set / --rcheck / --update`: the named nft set must already exist, with `flags dynamic,timeout` |
| Refused | `string`; `connlimit`; `tos`; `recent --hitcount`, `--remove`; `hashlimit --hashlimit-mode` and the per-key options; `policy`; `physdev`; `conntrack --ctstatus`, `--ctdir`; `--ctstate DNAT|SNAT`; `time --kerneltz`, `--monthdays`, `--datestart`, `--datestop`; `tcpmss`; `ah`, `esp`; `frag`, `hbh`, `rt`, `dst`, `mh`, `ipv6header`; `-p sctp --dport`; a module given with no option that produces a match; any module name stormwall does not know |

`tests/iptables-roundtrip.sh` checks a sample of each row on a live
kernel, reading the result back through upstream nft.

---

## pf.conf translation

stormwall's `--pf` mode and `pfctl` parse a subset of OpenBSD `pf.conf`
syntax and install equivalent nftables rules in table `ip pf`. It is a
subset: a `pf.conf` carried over from a BSD box will usually need
editing. A line outside the subset stops the load with a parse error
that names the word; nothing is applied.

Accepted, verified on a live kernel:

```
pass in proto tcp from any to any port 22
pass in proto udp from any to any port 53 keep state
pass in proto icmp
```

Rejected today, among the forms a typical `pf.conf` uses: `all`
(`block in all`, `pass out all`); `inet` and `inet6`; `to port N` with
no address before it; CIDR prefixes in `from` / `to`; `!` negation; port
ranges (`1000:2000`); a top-level `nat` rule.

**21/21 pf-parity tests pass.** That harness (`tests/pf-parity.sh`)
compares the expressions stormwall would emit (`--dump-exprs`) against
frozen captures of upstream `nft --debug=netlink`. It runs offline with
no root and no kernel, so it proves the lowering of the features below,
not that a ruleset loads. `tests/pf-apply.sh` does that: each corpus
file that has an expected nft text is loaded with `pfctl -f` into a live
kernel and must leave the state upstream nft leaves for that text. In
1.1.17 all 15 such files do (`antispoof` with `fib … oif` compared with
0 where newer nft writes `check missing`; both drop the same packets).
The NAT file (`nat-to`, `rdr-to`, `binat-to`) does not load: its rules
go into a filter chain, where the kernel refuses NAT.

### pf features covered

| Feature                                            | Tests | Notes                              |
|----------------------------------------------------|:-----:|------------------------------------|
| scrub (no-df, random-id, min-ttl, max-mss)         | 5     | Packet normalization               |
| Source tracking (max-src-conn, rate, states, overload) | 4 | Connection limiting                |
| antispoof                                          | 1     | Interface-based spoofing prevention|
| set skip on lo                                     | 1     | Loopback bypass                    |
| Time-based rules                                   | 1     | Schedule matching                  |
| block return-rst                                   | 1     | TCP reset on block                 |
| log                                                | 1     | pflog integration                  |
| Routing actions (route-to, reply-to, dup-to)       | 1     | Policy routing                     |
| NAT (rdr-to, nat-to)                               | 1     | DNAT + SNAT; lowering only, does not load |
| Tables (persist)                                   | 1     | Named address tables               |
| Anchors                                            | 1     | Nested rulesets                    |
| State flags (keep, modulate, synproxy)             | 1     | Stateful inspection                |
| Queue (ALTQ via TC)                                | 1     | Traffic shaping                    |

### pfctl shim

`pfctl` (`src/pfctl.rs`, ~1100 lines) provides a FreeBSD-compatible
pfctl(8) CLI. pfSense's PHP web UI calls it directly for all firewall
operations.

| Operation     | Flags                                                           |
|---------------|-----------------------------------------------------------------|
| Rule loading  | `-f file`, `-n` (check-only), `-O` (optimise)                   |
| Daemon mode   | `-D` (stay resident, SIGHUP reload, SIGTERM exit, PID file)     |
| Show          | `-sr`, `-sn`, `-ss`, `-si`, `-sa`, `-sT`, `-st`, `-sm`, `-sI`, `-s queue` |
| Flush         | `-F states`, `-F Sources`, `-F all`                             |
| Tables        | `-t NAME -T show/add/delete/flush/kill`                         |
| Kill states   | `-k host`, `-k gw -k ip` via `conntrack(8)` + `/proc` fallback  |
| Enable/disable | `-e` / `-d`                                                    |
| TC queues     | HTB / HFSC / PRIO via `src/tc.rs`                               |

`-sr` and `-sn` print nft syntax, not pf syntax.

---

## pfSense Docker container

`docker/pfsense/` runs the pfSense CE web UI natively on Linux.
stormwall's pfctl binary replaces FreeBSD's, and a PHP compatibility
layer translates BSD system calls to Linux equivalents.

```sh
docker build -f docker/pfsense/Dockerfile -t stormwall-pfsense .
docker run -d --name pfsense --cap-add NET_ADMIN -p 8443:443 stormwall-pfsense
# Login: admin / stormwall
```

**20/20 page tests pass** (login, dashboard, all firewall/status/system pages):

| Category                                          | Pages tested | Status |
|---------------------------------------------------|:------------:|:------:|
| Dashboard + login                                 | 1            | Pass   |
| Firewall (rules, NAT, aliases, schedules)         | 5            | Pass   |
| Status (dashboard, filter reload)                 | 2            | Pass   |
| Diagnostics (pfInfo, states, ARP, DNS, command)   | 5            | Pass   |
| Interfaces (WAN, assignments)                     | 2            | Pass   |
| Services (DHCP)                                   | 1            | Pass   |
| System (general, users, admin, certs)             | 4            | Pass   |

Architecture: nginx → PHP-FPM 8.2 → pfSense PHP (Apache 2.0) →
pfctl/stormwall → kernel nf_tables.

---

## Architecture

```
src/
  parser.rs      10100+ lines   Tokenizer + nft command parser
  ops.rs          5600+ lines   nftables CRUD via netlink batches
  output.rs       5300+ lines   Format kernel data back to nft syntax
  pf_parser.rs    2700+ lines   pf.conf parser + nft lowering
  iptables/      10500+ lines   iptables family: cmd / parser / lower / save / tests
  netlink.rs      1600+ lines   Raw netlink socket, message builder
  pfctl.rs        1100+ lines   pfctl(8) front end (both binaries)
  tc.rs            970+ lines   TC queue setup (HTB/HFSC/PRIO)
  templates.rs     690+ lines   Compiled rule templates
  main.rs          600+ lines   CLI entry point, argv[0] dispatch
  json.rs          180+ lines   JSON reader
  pfctl_main.rs     50+ lines   Entry point of the standalone pfctl
                  ─────────
                  ~39,800 lines total
```

Single dependency: `libc` (socket syscalls). Everything else is
implemented from scratch against the nf_tables netlink protocol.

### Unsafe code & security audit

Both binaries enforce `#![deny(warnings)]`. Every unsafe block carries a
`// SAFETY:` comment explaining its invariant.

| File             | Unsafe blocks | Purpose                                                                                              |
|------------------|:-------------:|------------------------------------------------------------------------------------------------------|
| `netlink.rs`     | 13            | socket, setsockopt×4, bind, getsockname, send, recv, poll, close, mem::zeroed×2                     |
| `parser.rs`      | 3             | if_nametoindex, localtime_r + time, tzset (test-only)                                                |
| `output.rs`      | 1             | if_indextoname                                                                                       |
| `pf_parser.rs`   | 1             | if_nametoindex                                                                                       |
| `main.rs`        | 2             | isatty(0); set_var at startup (nft impersonation)                                                    |
| `iptables/mod.rs`| 1             | set_var at startup (iptables impersonation)                                                          |
| `pfctl.rs`       | 4             | getpid×2, signal, pause                                                                              |

**Security hardening:**

- `u16` truncation guard on all netlink attribute length fields (4 sites)
- Reachable `unreachable!()` replaced with error return in pf_parser
- Verdicts ↔ elements length invariant enforced via debug_assert + checked indexing
- done_flags ↔ n_reqs invariant enforced in multi-dump response handler
- `parse_attrs` returns borrowed `&[u8]` slices — zero per-attribute allocation
- 68 unnecessary `.to_string()` comparisons eliminated in `ops.rs`
- Dead clones removed; interval sort done in-place

**Miri (1.0.5, nightly 1.97.0-nightly, x86_64-unknown-linux-gnu):**
137 passed · 0 failed · 29 ignored. All pure-Rust code (parser,
pf_parser, output, tc, templates) passes Miri with
`-Zmiri-disable-isolation`. The 29 ignored tests are kernel-call
integration tests (`#[ignore]`) and four time-zone tests
(`#[cfg_attr(miri, ignore)]`) that call `localtime_r(3)` / `tzset(3)` —
FFI calls Miri cannot shim.

See `INVARIANTS.md` for the full module-level invariant ledger.

---

## Test suites

### How to run

```sh
# Unit tests (parser, lowering, renderers; no root, no kernel)
cargo test --offline

# pf-parity (offline, no root)
STORMWALL=./target/release/stormwall ./tests/pf-parity.sh

# Live-kernel harnesses: root, nf_tables, and upstream nft at
# /usr/sbin/nft. Each flushes the whole ruleset, so give it a scratch
# network namespace or a container. Most read the binary under test
# from /tmp/stormwall (override with SW=).
cp target/release/stormwall /tmp/stormwall
sudo unshare -n bash tests/rule-diff.sh
sudo unshare -n bash tests/iptables-roundtrip.sh
sudo unshare -n bash tests/monitor-diff.sh

# Packets through the kernel on loopback (root, nf_tables, ping)
sudo unshare -n sh tests/set-traffic.sh
sudo unshare -n sh tests/time-window.sh
sudo unshare -n sh tests/l3-guard-traffic.sh
sudo unshare -n sh tests/mangle-traffic.sh

# Saved listings load back as the same rules (needs upstream nft)
sudo SW=target/release/stormwall unshare -n bash tests/list-reload.sh

# pfctl loads of the pf corpus, compared with upstream nft
sudo PFCTL=target/release/pfctl unshare -n sh tests/pf-apply.sh

# Docker Engine 29's firewall commands, with stormwall on PATH as
# iptables/ip6tables, then as nft
sudo unshare -n sh tests/docker29-replay-iptables.sh
sudo NFT=/tmp/stormwall-as-nft LIST_NFT=/usr/sbin/nft unshare -n sh tests/docker29-replay-nftables.sh

# stormwall_test.sh tests whatever is installed as /usr/bin/nft
sudo bash tests/stormwall_test.sh
```

### Results

Three columns. *Recorded* is the figure this README carried before 1.1.16,
from a Raspberry Pi 5 (aarch64, kernel 6.18, Debian trixie, nft 1.1.3).
*1.1.16* is from 2026-11-18 on an aarch64 VM (kernel 6.8) in a privileged
Alpine container with nft 1.1.5. *1.1.17* is from 2026-12-19 on an
aarch64 Linux VM (kernel 6.8) in Debian containers given only
`CAP_NET_ADMIN`, with upstream nft 1.1.7 and iptables 1.8.13 (Debian
forky) as the reference, and the rule-diff and round-trip suites also
against nft 1.1.3 and iptables 1.8.11 (Debian trixie). A dash means the
harness was not run.

| Harness                          | What it tests                                                    | Recorded      | 1.1.16        | 1.1.17        |
|----------------------------------|------------------------------------------------------------------|---------------|---------------|---------------|
| `cargo test`                     | Unit tests (parser, output, lowering, iptables)                  | 261 / 261     | 331 / 331     | **368 / 368** (stormwall) + 192 / 192 (pfctl) |
| `rule-diff.sh`                   | 281 checks: kernel state after stormwall vs after upstream nft, refusals, named sets, listings and reloads | new | 117 / 117 | **281 / 281** (nft 1.1.7), **278 / 278** (nft 1.1.3, 3 skipped) ⁷ |
| `list-reload.sh`                 | Each corpus rule: save stormwall's listing, reload it, kernel state vs before | — | —         | **207 / 207** (1.1.16: 116 / 154) |
| `iptables-roundtrip.sh`          | iptables install, refusal, `-S`/`-L`/`-C`/`-D`/`-Z`, save and restore | new      | 50 / 50       | **114 / 114** (both) ⁷ |
| `set-traffic.sh`                 | 13 set lookups on marks, uids, interfaces, with real packets      | —             | —             | **13 / 13** (1.1.16: 4) |
| `time-window.sh`                 | 16 time-of-day windows, with real packets                         | —             | —             | **16 / 16** (1.1.16: 12) |
| `l3-guard-traffic.sh`            | 7 IPv4/IPv6 matches in a netdev table, with real packets          | —             | —             | **7 / 7** (1.1.16: 2) |
| `mangle-traffic.sh`              | 12 header writes (nft, iptables DSCP/TOS/TTL, IPv6), with real packets | —        | —             | **12 / 12** (1.1.16: 2) |
| `pf-apply.sh`                    | 15 pf corpus files loaded by `pfctl -f`, kernel state vs upstream nft | —         | —             | **15 / 15** (1.1.16: 11) |
| jonerix `tests/router-ruleset.sh` | The jonerix router profile's ruleset: `-c`, load, list vs upstream nft, reload | — | —            | **passes** (1.1.16: refuses the file) |
| `docker29-replay-iptables.sh`    | 549 commands Docker 29 issues in iptables mode                    | —             | —             | **0 findings** (1.1.16: 5) |
| `docker29-replay-nftables.sh`    | 26 `nft -f -` loads Docker 29 issues in nftables mode             | —             | —             | **0 findings** (1.1.16: 9) |
| `pf-parity.sh`                   | 21 pf → nft lowerings vs frozen `nft --debug=netlink` captures   | 21 / 21       | 21 / 21       | **21 / 21**   |
| `stormwall_test.sh`              | Core nft compatibility (file, JSON, round-trip, ct, meta, NAT)   | 25 / 25       | 24 / 25 ¹     | **24 / 25** ¹ |
| `monitor-diff.sh`                | 45 rulesets: monitor event parity vs upstream nft                | 45 / 45       | 45 / 45       | **45 / 45**   |
| `fuzz-parity.sh`                 | Random rulesets, apply + list compare vs nft                     | 50 / 50       | 100 / 100     | **100 / 100** ⁸ |
| `nft-check-parity.sh`            | `-c` validation (35-case corpus)                                 | 34 / 35       | 34 / 35       | **35 / 35**   |
| `json-parity.sh`                 | `-j list ruleset` JSON shape (20-case corpus)                    | 20 / 20       | 19 / 20 ²     | **19 / 20** ² |
| `numeric-output-parity.sh`       | `-nn` / `-y` / `-p` numeric output (6 rulesets)                  | 6 / 6         | 6 / 6         | **6 / 6**     |
| `iptables-translate-parity.sh`   | iptables-translate output accepted by `-c` (10 rule shapes)      | 10 / 10       | 10 / 10       | **10 / 10**   |
| `tunnel-rulesets.sh`             | Tunnel ruleset JSON parity                                       | —             | 6 / 6         | **6 / 6** (2 skipped) |
| `list-golden.sh`                 | `list` text and JSON vs frozen goldens (17 cases)                | —             | 11 / 17 ³     | 11 / 17 ³     |
| `concat-keys-parity.sh`          | Concatenated set keys vs nft (10 cases)                          | —             | 0 / 10, all refused ⁴ | 0 / 10, all refused ⁴ |
| `interactive-parity.sh`          | `-i` REPL output vs nft (5 cases)                                | —             | 0 / 5 ⁵       | **5 / 5**     |
| `traffic-parity.sh`              | 16 ruleset shapes, real veth pair, accept/drop per rule          | 16 / 16       | 8 / 16 ⁶      | —             |
| `traffic-parity-ipv6.sh`         | IPv6 rules, real packets through kernel                          | 18 / 18       | 8 / 18 ⁶      | —             |
| `traffic-nat.sh`                 | masquerade, snat, dnat, negative case                            | 4 / 4         | 0 / 4 ⁶       | —             |
| `traffic-parity-bridge.sh`       | Bridge/L2 rules, 3-netns setup                                   | 9 / 12 (3 env) | —            | —             |
| `iperf3-throughput.sh`           | Throughput vs nft under load (6 scenarios)                       | 6 / 6 (0.81–1.03×) | —        | —             |
| `firewalld-smoke.sh`             | firewalld / fail2ban / ufw consumer compat                       | 9 / 9         | —             | —             |
| `concurrent-writers.sh`          | 8-worker kernel contention, EBUSY/EAGAIN                         | 4 / 4         | —             | —             |
| `upstream-nft-suite.sh`          | Upstream nftables shell suite (22 categories, 493 tests)         | 487 / 493     | —             | —             |

¹ The failing case is the JSON round trip. It used to pass on exit code
alone while the loader dropped every rule body; it now reloads the JSON
and compares listings, and JSON input refuses rules it cannot read.
² `20_nat_flags` diverges from nft's output.
³ Six goldens differ from current output in element line wrapping and
object order. Not investigated: either the goldens or the formatter is
stale.
⁴ Concatenated keys in rules are not implemented and every case is
refused, which the harness counts as an expected failure. 1.1.11
accepted seven of them and installed something else: `ip saddr . tcp
dport @blocklist drop` became `meta l4proto tcp drop`.
⁵ nft 1.1.5 echoes its prompt on piped input and stormwall does not;
nft 1.1.7 does not echo it.
⁶ Every failure fails identically for upstream nft and for stormwall
(`nft=drop sw=drop expected=accept`): the container lacks something the
probe needs. These runs say nothing either way.
⁷ On the 257-check corpus of the first 1.1.17 build 1.1.16 passes 141
rule-diff checks, and 62 of 114 round-trip checks.
⁸ Run in a fresh network namespace. Run after other harnesses in the
same namespace, it fails every case, for 1.1.16 as well; not
investigated.

The *Recorded* figures predate the strict parser. A harness that only
checks an exit code, or compares stormwall's listing with itself, could
pass then on a rule that had lost its match or its verdict. `rule-diff.sh`
exists because of that. Against the 1.1.11 tag it passed 52 of its first
114 rules: in 56 of the 62 failures the command exits 0 and the kernel
holds a different rule, or a rule that should have been refused. Against
the 1.1.15 sources those 114 score 82, with 12 such failures left.
`iptables-roundtrip.sh` passes 13 of 50 against 1.1.11 and 22 of 50
against 1.1.15.

#### Upstream nftables shell suite breakdown (recorded)

Tested on Raspberry Pi 5 (aarch64, kernel 6.18, Debian trixie).

| Category          | Pass | Skip | Fail | Total |
|-------------------|-----:|-----:|-----:|------:|
| sets              | 108  | 0    | 0    | 108   |
| chains            | 53   | 0    | 0    | 53    |
| transactions      | 48   | 4    | 0    | 52    |
| maps              | 49   | 0    | 0    | 49    |
| nft-f             | 35   | 1    | 0    | 36    |
| packetpath        | 31   | 0    | 0    | 31    |
| listing           | 25   | 0    | 0    | 25    |
| optimizations     | 24   | 0    | 0    | 24    |
| include           | 22   | 0    | 0    | 22    |
| bitwise           | 17   | 0    | 0    | 17    |
| flowtable         | 16   | 0    | 0    | 16    |
| rule_management   | 12   | 0    | 0    | 12    |
| cache             | 11   | 0    | 0    | 11    |
| optionals         | 11   | 0    | 0    | 11    |
| json              | 10   | 0    | 0    | 10    |
| parsing           | 4    | 1    | 0    | 5     |
| netns             | 3    | 0    | 0    | 3     |
| nft-i             | 3    | 0    | 0    | 3     |
| owner             | 2    | 0    | 0    | 2     |
| comments          | 1    | 0    | 0    | 1     |
| bogons            | 1    | 0    | 0    | 1     |
| trace             | 1    | 0    | 0    | 1     |
| **Total**         | **487** | **6** | **0** | **493** |

The 6 skipped tests are stress / performance tests (large rulesets,
30-second stress loops) that upstream nft also skips by default. This
suite should be re-run against the strict parser before the figure is
quoted again: tests that passed while an unknown expression was being
skipped will now fail at load.

### pfSense Docker

20 page tests (login, dashboard, firewall, status, system) were recorded
as 20 / 20. Not re-run.

---

## Performance

Recorded on the Raspberry Pi 5 before 1.1.16 and not re-run since.

| Scenario             | stormwall | nft       | Ratio  |
|----------------------|----------:|----------:|-------:|
| Throughput, no rules | 1960 Mbps | 1900 Mbps | 1.03×  |
| Throughput, 100 rules| 1073 Mbps | 1320 Mbps | 0.81×  |
| Single op latency    | 80 ms     | 88 ms     | 0.9×   |

The ct-soak 52 % stateful gap is a thermal artefact from sequential
5-minute arms on the RPi5 test host. Alternating 10-second measurements
show 0.97–1.12×. See `tests/ct-state-perf-investigation.md`.

---

## Build from source

```sh
# Get the source tarball from the GitHub release mirror
curl -fsSL -o stormwall-1.1.17.tar.gz \
    https://github.com/stormj-UH/jonerix/releases/download/source-stormwall-v1.1.17/stormwall-1.1.17.tar.gz
tar xzf stormwall-1.1.17.tar.gz
cd stormwall-1.1.17

# Build (vendored deps; no network needed). Linux only: the netlink
# types do not exist on other targets.
cargo build --release --bin stormwall --bin pfctl --offline --frozen

# Cross-compile for aarch64
RUSTFLAGS="-C linker=rust-lld" cargo build --release \
    --target aarch64-unknown-linux-musl

# Build a .jpkg package (jonerix native format)
./mkjpkg.sh x86_64    # or aarch64

# Or via jpkg-local (recipe in this repo)
cd /path/to/jonerix
jpkg-local build packages/core/stormwall --build-jpkg --output .
```

The recipe builds for the musl target with `RUSTFLAGS="-C linker=rust-lld"`,
and the release profile strips symbols, so the result is one static
binary. `mkjpkg.sh` takes its version from `Cargo.toml` and lays the
package out as `install.sh` expects it.

The build produces two binaries:

| Binary       | Purpose                                                      |
|--------------|--------------------------------------------------------------|
| `stormwall`  | Every dialect — selects nft / iptables / pfctl by `argv[0]`  |
| `pfctl`      | The pfctl(8) front end alone, for pfSense on Linux           |

---

## Known gaps

What is missing fails loudly. The list, largest first:

- **pf.conf coverage.** The pf parser accepts a narrow subset; see
  [pf.conf translation](#pfconf-translation) for the common forms it
  rejects (`all`, `inet`, CIDR prefixes, negation, port ranges).
- **JSON input for rules.** `-j -f` reads tables, chains, sets and
  elements, and refuses a rule that carries an `expr` list. A ruleset
  saved with `-j list ruleset` cannot be restored from that file.
- **Per-key iptables limits.** `-m connlimit`, `-m recent --hitcount`
  and `-m hashlimit --hashlimit-mode` need a dynamic set per rule, which
  the lowering does not build. They are refused.
- **Protocol headers beyond TCP, UDP and ICMP.** No `esp`, `ah`, `sctp`,
  `dccp`, or IPv6 extension-header matches, in either dialect.
- **Concatenated keys in rules.** Not implemented; a rule that uses one
  is refused. A named set may be declared with a concatenated type and
  filled with numbers and addresses, but no rule can look it up.
- **Smaller refusals.** `vlan` matches; a set of `meta hour` windows;
  service names in place of port numbers; iptables `-m time --kerneltz`,
  `--monthdays`, `--datestart`, `--datestop`.
- **iptables counters.** Rules carry no counter; `-L -v` shows zeros.
- **iptables and upstream `iptables-nft` do not share chains.** stormwall
  names base chains in lowercase, upstream in uppercase.
- **`nft monitor`, `list meters`, `list synproxys`:** not implemented.
- **`-o` optimiser:** accepted and ignored. **`-e`:** prints the new
  rule's handle only.
- **A `meta day { … }` set** makes upstream nft abort while listing the
  ruleset. stormwall's own `list` prints it.
- **CONNMARK `--save-mark` / `--restore-mark` with a mask** clear the
  destination bits outside the mask, which iptables keeps. See the
  release notes below.

---

## Release notes

### 1.1.17

Fixes, the ones that let traffic through or kept rules from working
first. Each has a test that fails on 1.1.16.

- **DSCP and TOS rules dropped every packet they marked.** `ip dscp set`,
  and the iptables `DSCP` and `TOS` targets, which lower to it, stored
  the TOS byte alone; the kernel's checksum fix-up for a 1-byte store at
  that odd offset leaves a bad IPv4 header checksum, so the receiver
  discarded each marked packet (a ping with `-j DSCP --set-dscp-class EF`
  on output got no reply), and the ECN bits were cleared. Header writes
  now rewrite the 16-bit word that holds the field, keep the other bits
  and fix the checksum, as nft does: `ip dscp set`, `ip ttl set`, and new
  `ip ecn set`, `ip6 dscp set`, `ip6 ecn set` and `ip6 hoplimit set`
  (`tests/mangle-traffic.sh`, 12 cases; 1.1.16 passes 2). `-j TOS
  --set-tos V[/M]` honours its mask: by default it replaces the whole
  byte, ECN bits included, as iptables does, and values with ECN bits
  now load; a mask that splits the DSCP or ECN bits is refused.
  `ip6tables -j DSCP`, `-m dscp` and `-j HL --hl-set` now write and match
  the IPv6 traffic class and hop limit (they were refused or lowered to
  IPv4 fields).
- **A saved listing did not load back as the same rules.** `nft list
  ruleset > f; nft -f f` failed on any rule with a counter (`counter
  packets 0 bytes 0` was refused) and on `ip ttl`, `ip id`, `ip
  frag-off`, `meta ipsec`, `ct helper` and `queue` rules, and it loaded
  other rules as different ones: `tcp dport >= 1024` listed as `tcp
  dport 1024`, `iifname "eth*"` as `iifname "eth"`, `meta mark > 10` as
  `meta mark 0x0a000000`, `ct reply bytes` as `ct bytes`, `tcp flags ==
  syn` as `tcp flags syn`, `tcp option maxseg size set rt mtu` as an
  empty rule, and one value of a uid range set as another. Over the
  rule-diff corpus every listing now loads back to the same kernel state
  (`tests/list-reload.sh`, 207 rules; before these fixes 167 of 200, and
  1.1.16 116 of 154), and 203 of the 207 list as upstream nft lists them.
- **`ct zone 3` matched zone 768**: the value was stored big-endian where
  the kernel keeps the zone in host order. `ct status != dnat` and `ct
  status == dnat` compare the whole status value, and `ct status ! dnat`
  tests that the bit is clear, as in nft; up to 1.1.16 `!=` meant "bit
  clear" and `==` and `!` were refused. `tcp flags == syn` and `tcp flags
  != syn` (the whole flags byte) load; `!=` used to install a test that
  never matched.
- `queue num 2-3`, `queue to 2-3` and `queue flags bypass to 1`, the
  forms nft lists, load, and `-j NFQUEUE --queue-balance 0:3` (refused
  since 1.1.13) installs `queue to 0-3`. `counter packets N bytes M`
  loads with its counts, as in nft.
- **Rules with a header write in an ip table did not load back from
  their listing.** stormwall put `meta nfproto ipv4` in front of IPv4
  header expressions in ip tables, and listed it before a write
  (`meta nfproto ipv4 ip ttl set 64`), which nft refuses and, from this
  release, stormwall refused too. ip and ip6 tables now get no such test,
  as in nft, and the always-true form is accepted so older listings load.

- **The jonerix router ruleset did not load.** Its `iif lo accept` was
  refused (`unexpected 'iif'`), and since `nft -f` loads a file whole or
  not at all, a router with that profile came up with no firewall rules.
  The meta keys nft takes without the word `meta` (`iif`, `oif`, `mark`,
  `skuid`, `skgid`, `pkttype`, `cpu`, `cgroup`, `iiftype`, `oiftype`,
  `iifgroup`, `oifgroup`, `day`, `hour`) now load, and `iif`/`oif` take
  interface names, which resolve to indexes as in nft. Loaded by 1.1.17,
  the ruleset leaves the kernel holding the same expressions as upstream
  nft 1.1.7 and 1.1.3 leave, and lists the same (the jonerix package's
  `tests/router-ruleset.sh`).
- **IPv4 and IPv6 matches in bridge and netdev tables matched nothing.**
  stormwall put `meta nfproto ipv4` in front of them, which is never true
  in those families, so `ip saddr 10.0.0.1 drop` in a bridge table dropped
  nothing. They now test the Ethernet protocol, as nft does
  (`tests/l3-guard-traffic.sh`). ICMP and ICMPv6 matches in inet, bridge
  and netdev tables test the IP version first, as nft does, and
  `meta nfproto` outside inet tables is refused, as nft refuses it.
- **Sets of marks, uids, gids, interface indexes and other host-order
  values matched nothing** on little-endian machines, and ranges on those
  values (`meta mark 0x10-0x20`) compared the wrong bytes. Both match now
  (`tests/set-traffic.sh`).
- **Time windows across midnight matched nothing**
  (`meta hour "22:00"-"06:00"`, `-m time --timestart 22:00 --timestop
  06:00`). They match now. `-m time` compares UTC, as iptables does by
  default; `--kerneltz`, `--monthdays`, `--datestart` and `--datestop`
  are refused where 1.1.16 dropped them (`tests/time-window.sh`).
- **iptables created a chain that did not exist** when a rule appended to
  it or jumped to it. Both are refused with iptables' message. `-A`, `-I`
  and `-R` no longer reset a chain policy set with `-P`.
- **Port ranges that run backwards** (`--dport 2000:1000`, `--to-ports
  2000-1000`) are refused with iptables' message instead of installed.
- **A NAT port with no transport-protocol match** (`redirect to :8080`,
  `dnat to 10.0.0.1:80` without `tcp` or `udp`; `-j REDIRECT --to-ports`
  or `-j MASQUERADE --to-ports` without `-p`) is refused, as nft and
  iptables refuse it.
- **`-m connbytes`** lost its direction; `--connbytes-dir` is required,
  as in iptables. **`-j TCPMSS`** needs `-p tcp`.
- **`STORMWALL_NLDUMP` set on a release build** made every command report
  success without sending anything. A release build refuses to run with
  it set.
- `ether type 8021q` meant 0x88a8; it is 0x8100, as in nft, and `8021ad`
  is 0x88a8. Names nft does not know (`ipv4`, `ppp`, `qinq`, `wlan`) are
  refused. An `ether` match outside bridge tables first tests for an
  Ethernet device, as nft does.
- Named sets carry nft's own type numbers and their comments where nft
  reads them, so upstream nft lists stormwall's sets with the right type
  instead of failing or aborting. Interface-name sets (`iifname { "eth0",
  "eth1" }`) load. A named set with a concatenated type holds the right
  bytes for addresses, marks and ports; a name in a concatenated element
  is refused.
- New: `-s 0/0` and `-d 0/0` (Docker 29 passes them) mean any address;
  `-m conntrack --ctorigsrc`, `--ctorigdst`, `--ctreplsrc`,
  `--ctrepldst` and `ct original|reply ip saddr|daddr`; IPv6 addresses
  and port ranges in `snat` and `dnat`; `masquerade to :PORT[-PORT]` and
  `-j MASQUERADE --to-ports`; hex ranges (`0x100-0x200`); set references
  written `@ name`; `-j CT --helper NAME` declares the helper object it
  names.
- Listings: NAT flags print joined by commas (`random,persistent`), so
  nft reads every flag back; `masquerade` prints its ports; `iif` and
  `oif` print the interface name, `meta pkttype host`, `meta iiftype
  ether`, `meta protocol` and `meta nfproto` print by name, protocol 58
  prints as `ipv6-icmp`, all as nft prints them; `nft -j list chain`
  prints the chain and its rules, where it printed nothing. A set of one
  value (`tcp dport { 22 }`) is stored as a plain compare, as nft stores
  it.
- **pfctl could not load a pf file with `table <name>` or an inline
  `anchor`**: it added the sets and chains before their table (and gave
  the sets the object-map flag where it meant interval), so the kernel
  refused the whole file. `scrub max-mss` stored a 4-byte value that
  listed as `maxseg size set 94371840`, which nft cannot read back. Each
  pf corpus file now loads with `pfctl -f` and leaves the kernel state
  upstream nft leaves for its expected nft text (`tests/pf-apply.sh`,
  15 files; 1.1.16 loads 11). pf `nat-to`, `rdr-to` and `binat-to` are
  still put in a filter chain, which the kernel refuses.
- Listings: DSCP values print by name (`ip dscp af11`), and the header
  writes nft makes (pf's `min-ttl`, `ip dscp set`) list as nft lists them.
- The `iptables -h` text no longer offers `-m physdev` or `-m policy`,
  which are refused, and names the `time`, `connbytes` and NAT port
  options.

Behaviour changes that can break an existing script: a rule naming a
missing chain fails; `-m time` reads UTC; `-m connbytes` needs
`--connbytes-dir`; `-j TCPMSS` needs `-p tcp`; a NAT port needs a
protocol; `meta nfproto` outside inet fails (except the always-true
form in ip and ip6 tables); `-j TOS --set-tos 0x10` now also clears the
ECN bits, as iptables does; `ether type 8021q` now
matches 802.1Q frames; `ct status != X` compares the whole value (write
`ct status ! X` for "bit X clear"); `ct zone N` matches zone N. Sets that
1.1.16 created keep their old type numbers and byte order until
recreated.

### 1.1.16

- Merges two lines of work that had diverged: the 1.1.12 to 1.1.15
  releases, which were built from a tree never pushed to this
  repository, and the strict-parsing work done on top of 1.1.11. Where
  both fixed the same fault the 1.1.15 code was kept.
- The refusal 1.1.13 to 1.1.15 applied on the iptables path now applies
  in every dialect: an nft or pf rule with a clause the parser cannot
  encode fails the command.
- New since 1.1.15: `iptables -S`, `-L`, `iptables-save`, `-C`,
  `-D <spec>` and `-Z` work, from a rule spec stored in userdata;
  `stormwall` invoked as `pfctl` runs the pf front end; `redirect`,
  `ct status`, `ct count`, `meta secpath`, `fib … oif` comparisons,
  ordered comparisons, `ip frag-off & MASK` (so `-f`), interface
  wildcards, `log flags skuid`, `-m rpfilter`, `-m connbytes`, `-j
  TRACE`, `-j CLASSIFY` and `-j TPROXY --tproxy-mark`; JSON input refuses
  rules it cannot read; `mkjpkg.sh` builds an installable package.
- `tests/rule-diff.sh` passes 117 of 117 and
  `tests/iptables-roundtrip.sh` 50 of 50. On the first 114 rules the
  1.1.15 sources pass 82, and 12 of their 32 failures exit 0 with a
  different rule in the kernel; on the round-trip harness they pass 22.

### 1.1.12 to 1.1.15

Carried over from the 1.1.15 README, where this list was the Known gaps
section. It records what each release began to refuse and why. Items
that say a form "is refused" may since have been implemented; the
compatibility tables above are current.

- **CONNMARK `--save-mark`/`--restore-mark` with masks:** lowered to
  `ct mark set meta mark & M` / `meta mark set ct mark & M`, which also
  clears the destination bits outside `M`. iptables keeps them
  (`ctmark = (ctmark & ~ctmask) ^ (nfmark & nfmask)`); that needs a
  bitwise between two registers. Identical for tailscale's
  `0xff0000` slicing when nothing else uses the other mark bits.
- **A name stormwall cannot encode is refused (1.1.15):** an unknown
  `--ctstate`, `--icmp-type` or `--reject-with` name used to reach the
  kernel as something else, with exit 0. `--ctstate BOGUS -j ACCEPT`
  installed `ct state established,untracked accept` — the ASCII bytes
  of the name read as the state bitmask, i.e. an ACCEPT of traffic
  nobody asked for. `--icmp-type bogus` installed
  `icmp type 626f67757300`, and `--reject-with bogus-thing` installed a
  bare `reject` (ICMP port-unreachable). Each is now refused with
  iptables' own wording (`Bad ctstate "BOGUS"`, ``Unknown ICMP type
  `bogus'``, `unknown reject type "bogus-thing"`) and exit 2.
  - `--ctstate DNAT` and `--ctstate SNAT` are refused. Real iptables
    lowers them to `ct status dnat|snat`, a different conntrack field;
    stormwall has no `ct status` matcher, and OR-ing one against a
    `ct state` list is not a single nft expression. 1.1.14 installed
    `--ctstate DNAT,SNAT` as `ct state 0x0` (a rule that matched
    nothing) and silently dropped the `DNAT` out of
    `RELATED,ESTABLISHED,DNAT`. The five states stormwall does encode
    are unaffected.
  - `--icmp-type` / `--icmpv6-type` now resolve through iptables' own
    name table — which is not nft's — and lower to numbers. A name that
    pins a code (`port-unreachable` is 3/3) lowers to
    `icmp type 3 icmp code 3`, `--icmp-type 3/4` to
    `icmp type 3 icmp code 4`, and `--icmp-type any` to the protocol
    test alone. 1.1.14 passed the name straight through, so anything
    outside the handful of names nft shares became the ASCII of the
    name or a register-width error. An unambiguous prefix works, as it
    does in iptables. A negated name that pins a code is refused: `not
    (type 3 and code 3)` is not an AND of two nft clauses.
  - `--reject-with` kinds are checked against iptables' list for the
    family, so an ICMPv6 kind under `iptables` (or an ICMPv4 kind under
    `ip6tables`) is refused instead of reaching the kernel.
  - The native `nft` front-end has the same contract: an unknown
    `ct state` name and an unknown `reject with` kind are unencodable
    tokens, so `nft` refuses the rule.
  - `-m dscp --dscp-class` and `-j DSCP --set-dscp-class` check the
    class name. An unrecognised one became 0, so `--dscp-class bogus`
    installed `ip dscp 0` — a match on unmarked traffic. Real iptables
    says ``Invalid DSCP value `bogus'``.
  - `nft list ruleset` now names the ICMPv6 header on an ip6 rule
    (`icmpv6 type nd-neighbor-solicit`, not `icmp type …`), so the
    listing feeds back through `nft -f` as the same rule.
- **A match that lowers to no clause is refused (1.1.14):** 1.1.13's
  refusal only fired when the lowered nft *text* held a token the nft
  parser could not read. A match module that contributed no clause at
  all — or only a `comment` — slipped past it and installed its verdict
  on its own, i.e. applied to every packet, with exit 0:
  `ip6tables -A C -m hbh -j DROP` dropped everything, and so did the
  optionless form of `-m esp`, `-m ah`, `-m frag`, `-m dst`, `-m mh`,
  `-m rt`, `-m ipv6header`, `-m socket`, `-m pkttype`, `-m physdev`,
  `-m time`, `-m u32`, `-m quota` and every other `-m <name>`.
  `-m hbh --hbh-opts 5`, `--dst-opts`, `--fraglast`, `--fragres`,
  `--rt-0-res`, `--soft` and `-m string` did the same with a comment
  attached. 1.1.14 refuses each of them: every `-m <name>` now has to
  leave a real match clause behind, or the command fails and installs
  nothing.
  - `-m physdev` (`--physdev-in`, `--physdev-out`,
    `--physdev-is-bridged`) is refused outright: nft's `meta ibrname`
    names the bridge, not the member port iptables matches, and the
    parser had no key for it — 1.1.13 installed a bare verdict, or
    `meta length != 0` (always true) for `--physdev-is-bridged`.
  - `-m policy` is refused: `meta secpath` is not a key the parser
    knows, so `--pol ipsec -j ACCEPT` accepted every packet.
  - `-m time` needs `--timestart` **and** `--timestop` (or
    `--weekdays`); `--timestart` alone lowered to nothing.
  - `-m connbytes` is refused: `ct packets`/`bytes`/`avgpkt` need the
    ordered comparators the nft parser does not take yet. Up to 1.1.13
    the key fell through to `ct state`.
  - `-m hashlimit` needs `--hashlimit-upto` or `--hashlimit-above`, as
    iptables does; a bare `-m hashlimit` used to install `limit rate
    1/second`.
  - `-m rt --rt-type`/`--rt-segsleft`/`--rt-len` is refused: those are
    routing-*header* fields, and folding them onto nft's routing
    metadata installed `rt classid`.
  - `-m pkttype` and `-m ipv6header --header` now reach the kernel
    correctly (they compared a name's ASCII against a one-byte field
    before, so they never matched).
- **Unknown `meta` and `ct` keys are refused (1.1.14):** the native
  `nft` front-end had the same hole. `nft add rule ip t c meta ibrname
  "eth0" drop` exited 0 and installed a bare `drop`, because an
  unknown `meta` key fell through to `NFT_META_LEN` (and an unknown
  `ct` key to `NFT_CT_STATE`, an unknown `rt` key to `rt classid`, an
  unknown `socket` key to `socket transparent`). Each is now an
  unencodable token, and `nft` (argv, `-f` and interactive) refuses a
  rule that carries one, the way the iptables front-end already did.
  `nft --pf` translation keeps its own looser contract.
- **Rules the nft parser cannot encode yet are refused (1.1.13):** these
  fail with "internal nft synthesis failed" (exit 1). Up to 1.1.12 each
  installed a different rule without an error; found by running 298
  common iptables/ip6tables commands through 1.1.11 and 1.1.13 against
  a live kernel.
  - `-j REDIRECT`, with or without `--to-ports`/`--random`: the match
    with no redirect.
  - `-j MASQUERADE --to-ports N-M` (libvirt's default network uses it
    for TCP and UDP): the match with no masquerade.
  - `-j SNAT`/`-j DNAT` with a port range (`--to-source 1.2.3.4:1024-2048`):
    only the first port.
  - `ip6tables -j SNAT`/`-j DNAT` to an IPv6 address (`fd00::2`,
    `[fd00::2]:8080`, as dockerd uses for IPv6 port publishing):
    `dnat to :0` / `snat to :0`.
  - `-j TCPMSS` (`--set-mss`, `--clamp-mss-to-pmtu`): the match without
    the MSS change.
  - `-j NFQUEUE --queue-balance`, with or without `--queue-bypass`/
    `--queue-cpu-fanout`: `queue to 0`.
  - `-j TTL --ttl-inc`/`--ttl-dec`: `ip ttl set 6909952`. `ip6tables
    -j HL` (`--hl-set`, `--hl-inc`, `--hl-dec`): a hop-limit match
    instead of a set.
  - `-m ttl --ttl-lt`/`--ttl-gt`, `-m hl --hl-lt`/`--hl-gt`: the
    verdict for every IPv4 (IPv6) packet.
  - `-m connlimit` (all forms): the verdict without the connection
    count (`--connlimit-above 10 -j DROP` dropped every packet).
  - `-m tcpmss`, `-p sctp`/`-p dccp` with `--dport`/`--sport`, and
    `-f`: the verdict alone, for every packet.
  - `-m esp --espspi`, `-m ah --ahspi`: the protocol match without the
    SPI. The optionless `-m esp`/`-m ah` and every
    `ip6tables -m frag`/`-m hbh`/`-m mh`/`-m dst`/`-m rt` form are
    refused by the no-clause rule above; up to 1.1.13 they installed
    the verdict alone.
- **A `!` must be taken by the option after it (1.1.13):** `!` before
  an option stormwall cannot invert (`-m owner ! --uid-owner`,
  `-m physdev ! --physdev-*`, `-m string ! --string`, `! --limit`,
  `! --probability`, `! --every`, `! --weekdays`, `! -f`, a trailing
  `!`) is an error, as in iptables. Up to 1.1.12 the `!` was dropped
  or moved onto the next option that takes one: `! --syn` lost its
  `!`, and `-p tcp ! --syn -m state --state NEW -j DROP` installed
  `ct state != new drop`. `! --syn` and `-m addrtype ! --src-type`/
  `! --dst-type` now work.
- **`iptables-restore` is all or nothing:** it applies the whole file
  in one batch, so a single refused or rejected rule fails the restore
  and none of that file's rules are installed. Check restore files
  (and wg-quick `PostUp` lines) for the refused forms above before
  upgrading from 1.1.12.
- **Fixed in 1.1.13:** `-p PROTO` with no port match (`-p tcp -j DROP`,
  `-p udp -j NOTRACK`) installed a rule with no protocol test and no
  verdict; `--syn` and `--tcp-flags` installed a zero mask that never
  matched; `-p gre`/`ah`/`udplite` stored the name's first byte as the
  protocol number; `-m mac --mac-source 00:…` did not install; masked
  `-m mark`/`-m connmark` matched `mark == 0x26`; `MARK`/`CONNMARK`
  setters took the mark from whatever register 1 held;
  `-j LOG --log-level` was dropped (and a named level read as 0),
  `--log-tcp-*`/`--log-ip-options` were dropped, `--log-uid` became a
  rule comment, and `-j NFLOG` without `--nflog-group` logged to the
  kernel log instead of nfnetlink_log group 0. `--log-macdecode`,
  `--nflog-size`, `--nflog-threshold` and `--nflog-range` (ignored,
  with a warning) are accepted.
- **CONNLIMIT inline form:** refused (see above); up to 1.1.12 it
  installed the rule without the connection count. Use a named
  connlimit object via nft instead.
- **Accepted more loosely than iptables until 1.1.14:** a NAT
  `--to-destination`/`--to-source` carrying a port with no
  `-p tcp|udp|sctp|dccp` installed `dnat to ADDR:PORT`, which port-maps
  ICMP and everything else; `-j NOTRACK` was taken in any table. Both
  are now refused with iptables' own wording.
- **Listing fidelity, fixed in 1.1.17:** up to 1.1.16 `nft list` printed
  `meta length 0x00000064` where nft prints `meta length 100`, an `-m
  iprange` range as two integers and `ct helper` as hex, and the
  `queue to N` it printed did not load back. 1.1.17 prints these as nft
  does (`tests/list-reload.sh`). What still differs from nft's text, with
  the same rule in the kernel: elements of an anonymous set print in
  kernel order, not sorted; `icmpv6 type` set elements print as numbers;
  `fib … oif` prints `eq` before the value; `reject with tcp reset`
  prints its `meta l4proto tcp` test; and `nft -j list` prints `tcp flags
  syn` as a `!= 0` test and leaves out a `set rt mtu` write.

---

---

## License

MIT — see [LICENSE](LICENSE).
