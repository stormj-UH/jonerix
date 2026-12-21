# jonerix-tailscale-update

Keeps a hand-installed official Tailscale (`/bin/tailscale` and
`/bin/tailscaled`, the static binaries from pkgs.tailscale.com) current on
a jonerix host. Only tailscaled is restarted (the tunnel is down for the
seconds that takes), and when it does not come back in the state it had,
the previous binaries are put back and it is restarted again.

jonerix does not package the Tailscale client. Tailscale's own
auto-update does not work on jonerix: when the control plane asks the
daemon to update, the daemon uses the `tailscale` CLI next to itself only
when it runs from `/usr/bin`, `/usr/sbin`, `/usr/local/bin` or
`/usr/local/sbin`; jonerix runs it as `/bin/tailscaled`, so it logs
`tailscale executable not found in expected place`. Running
`tailscale update --yes` by hand works, but it cannot restart an OpenRC
service named `tailscaled`, and a plain `rc-service tailscaled restart`
also stops `tailscale-up`, whose usual `stop()` runs `tailscale down`,
which tailscaled remembers across the restart.

## What it does

`/etc/cron.d/jonerix-tailscale-update` makes snooze-crond run
`/bin/jonerix-tailscale-update --cron` once a day, at 03:00 local time plus
a random delay of up to four hours. Each run:

1. asks pkgs.tailscale.com, with `tailscale version --upstream`, for the
   newest release on the installed version's track.
   If there is nothing newer, or `tailscale` and `tailscaled` are not both
   in `/bin`, it stops there;
2. asks the running daemon (`tailscale status --json`) for its version,
   its state (Running, Stopped, NeedsLogin or NeedsMachineAuth) and, for a
   Running node, its node key. A daemon that does not answer is not
   updated; one that is still starting is tried again the next day;
3. checks free space, then keeps a copy of the current pair in
   `/var/backups/jonerix-tailscale-update/` (with a `VERSION` file),
   compared byte for byte with the originals. The pair kept by the
   previous update is replaced only once the new copy is complete;
4. runs the upstream updater, `tailscale update --yes`. It downloads the
   tarball for the track into `/var/cache/jonerix-tailscale-update/`,
   checks its signature and replaces both binaries (each is written as
   `NAME.new` in `/bin`, then renamed into place). That signature check
   is the trust anchor: the package downloads nothing itself. The
   download, and any `NAME.new` the updater leaves behind, is deleted
   afterwards;
5. restarts the daemon alone: `rc-service --nodeps tailscaled restart`;
6. waits up to 120 s for the daemon to answer with the new version and
   the state it had: a node that was Running must be Running again with
   the same node key, a Stopped one Stopped, and so on;
7. on any failure from step 4 on (the updater fails or is stopped
   half-way, the two binaries disagree, the daemon does not come back
   healthy, the run gets a signal), puts the kept pair back, compared
   byte for byte, restarts the daemon unless it is still running the old
   version healthy, verifies it the same way, and reports the failure in
   the log, to syslog (`daemon.err`) and in its exit status.

It never runs `tailscale up`, `down`, `login` or `logout`, never reads
or writes `/var/lib/tailscale` and never changes firewall rules itself
(tailscaled manages both, as on any restart). A run does nothing
while jpkg is installing, upgrading or removing packages (jpkg's lock
`/var/db/jpkg/lock` is held, or a `jpkg` process exists) or while another
run holds `/run/jonerix-tailscale-update.lock`. snooze-crond kills the
process group of its jobs when it is stopped and whenever `/etc/cron.d`
changes; the daily run moves to its own session first, so neither can
interrupt it half-way.

## Files

| Path | What |
|---|---|
| `/bin/jonerix-tailscale-update` | the script (mksh) |
| `/etc/cron.d/jonerix-tailscale-update` | the daily schedule (replaced on upgrade) |
| `/etc/jonerix-tailscale-update.conf` | your settings; optional, never shipped |
| `/var/log/jonerix-tailscale-update.log` | what each run did, with the updater's output |
| `/var/backups/jonerix-tailscale-update/` | the pair the last update replaced |
| `/var/cache/jonerix-tailscale-update/` | the updater's download (mode 700), emptied after each run |
| `/run/jonerix-tailscale-update.lock` | held while a run updates (a directory with the pid) |
| `/share/jonerix-tailscale-update/examples/` | OpenRC scripts and a settings example |

The log matches `/var/log/*.log`, so jonerix-logrotate, when installed,
caps it.
snooze-crond also keeps `/var/log/cron/jonerix-tailscale-update.log`, which
only records when the job started.

## Commands

    jonerix-tailscale-update        update now, if there is an update
    jonerix-tailscale-update -n     only say whether an update is available
    jonerix-tailscale-update -V     version;  -h  help

Exit status: 0 nothing to do or updated and healthy; 1 failed, and nothing
was changed or every change was undone and the old version verified
healthy; 2 usage or configuration error; 3 busy, try later; 4 the old
version could not be verified healthy after a failed update: tailscaled
needs an operator.

## Settings

`/etc/jonerix-tailscale-update.conf` (shell syntax, owned by root, not
writable by group or other; the example in
`/share/jonerix-tailscale-update/examples/` lists every setting with its
default):

| Setting | Default |
|---|---|
| `TSU_ENABLE` | `yes`; `no` makes the daily run do nothing |
| `TSU_BINDIR` | `/bin` |
| `TSU_SOCKET` | `/run/tailscale/tailscaled.sock` |
| `TSU_RESTART` | `rc-service --nodeps tailscaled restart` |
| `TSU_BACKUP` | `/var/backups/jonerix-tailscale-update` |
| `TSU_CACHE` | `/var/cache/jonerix-tailscale-update` |
| `TSU_LOG` | `/var/log/jonerix-tailscale-update.log` |
| `TSU_UPDATE_TIMEOUT` | `900` seconds |
| `TSU_RESTART_TIMEOUT` | `120` seconds |
| `TSU_HEALTH_TIMEOUT` | `120` seconds |
| `TSU_RESERVE_KB` | `10240` KiB left free on each filesystem used |

Free space needed, counted from the size of the installed pair: two and
a half pairs on the filesystem of `/bin` (the new pair while the running
daemon still holds the old tailscaled, then room to put the old pair
back), one pair for the backup and one for the download, plus
`TSU_RESERVE_KB` on each filesystem. With 1.106.6 installed (a pair of
about 70 MiB) that is about 330 MiB when everything is on one
filesystem. If it is short, the run changes nothing and reports it.

To turn the daily update off, put `TSU_ENABLE=no` in the settings file
(editing the cron.d file does not survive an upgrade), or remove the
package.

## OpenRC scripts

The package does not install services: `tailscaled` and `tailscale-up`
are usually local files on hosts that run Tailscale, and a package must
not overwrite them. `/share/jonerix-tailscale-update/examples/` holds
corrected versions:

- `tailscale-up`: `stop()` leaves the tunnel as it is instead of running
  `tailscale down`. Stopping the service, or restarting tailscaled without
  `--nodeps`, then no longer takes the node off the tailnet.
- `tailscaled`: unchanged service, except that compressed kernel modules
  are unpacked into a private directory under `/run` instead of a fixed
  name in `/tmp`.

## Undoing an update by hand

    cp -p /var/backups/jonerix-tailscale-update/tailscale  /bin/.tailscale.new
    cp -p /var/backups/jonerix-tailscale-update/tailscaled /bin/.tailscaled.new
    mv /bin/.tailscale.new /bin/tailscale
    mv /bin/.tailscaled.new /bin/tailscaled
    rc-service --nodeps tailscaled restart

Turn the daily update off first (`TSU_ENABLE=no`), or the next run
installs the newest version again.

## Requirements

OpenRC, mksh, toybox (stat, timeout, setsid, cmp, logger) and snooze,
whose `/bin/snooze-crond` must be running as the cron dispatcher: the
`snooze-crond` service of jonerix-raspi5-fixups, or the `snooze` service
of the jonerix images. The package does not start one; its install hook
says so when neither is running. The upstream updater needs a working
clock and DNS and HTTPS access to pkgs.tailscale.com.

## Tests

`tests/run.sh` (run by the package build) drives the script through stub
`tailscale` and `tailscaled` programs and a stub restart: no update, update
applied and healthy, daemon not coming back, a changed state or node key,
an updater that fails, hangs or stops half-way, a signal during the
update, a held lock, jpkg running, a full disk, missing binaries, bad
settings. `tests/examples.sh` (also run by the build) checks the example
files and the cron entry. Three more need real Tailscale binaries and a
throwaway root, never a host that runs Tailscale:
`tests/real-updater.sh` runs the real `tailscale update --yes` against
pkgs.tailscale.com, `tests/real-daemon.sh` the real tailscaled (userspace
networking, its own state directory and socket, never logged in), and
`tests/real-openrc.sh` the example services with the default restart
command; see the comments at their top.

SPDX-License-Identifier: MIT. Part of jonerix.
