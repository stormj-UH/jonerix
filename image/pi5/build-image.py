#!/usr/bin/env python3
# build-image.py -- Build a bootable jonerix disk image for Raspberry Pi 5.
#
# Produces a raw .img (MBR: FAT32 boot p1, ext4 root p2) + .img.zst + SHA256SUMS.
# Runs as root on a Linux host with losetup/sfdisk/mkfs.vfat/mkfs.ext4/jpkg/zstd.
#
# Python stdlib only. No PyYAML, no click, no requests, no GPL libraries.
# Part of jonerix -- MIT License

from __future__ import annotations

import argparse
import contextlib
import hashlib
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path
from typing import Iterable, Optional

from release_info import seed_release

# ----------------------------------------------------------------------------
# Defaults
# ----------------------------------------------------------------------------

DEFAULT_SIZE = "4G"
DEFAULT_HOSTNAME = "jonerix-pi"
DEFAULT_ARCH = "aarch64"
DEFAULT_BOOT_MB = 256  # Standard Pi SD layout

# Minimal package set. --packages adds to it; --no-default-packages starts
# from an empty set instead (MANDATORY_PACKAGES are always installed).
# Everything listed here MUST exist in packages/{core,develop,extra}/ as a
# recipe so jpkg install can resolve it from the jonerix package repository.
#
# Kept intentionally small: a booting Pi 5 needs a shell, init, network
# client, SSH, a CA trust store, and the raspi5 fixups. The full package set
# is overkill for the default SD image -- users can opt into more via
# --packages.
DEFAULT_PACKAGES = [
    # ── Minimal boot userland ─────────────────────────────────────────
    "musl",
    "toybox",
    "mksh",       # /bin/sh
    "openrc",     # init system
    "dhcpcd",     # DHCP client
    "openresolv", # resolvconf(8): dhcpcd and tailscaled share /etc/resolv.conf
    "ifupdown-ng",
    "dropbear",   # SSH server
    "bsdtar",
    "openntpd",   # NTP client (no GPL coreutils)
    "jonerix-ntp-http-bootstrap",  # HTTP Date fallback when RTC time is stale
    "sudo",
    "python3",    # raspi-config nonint shells out to it; cheap to include
    # reforger: MIT clean-room ext2/3/4 + FAT12/16/32 userland
    # (mkfs.ext4, mkfs.vfat, e2fsck, tune2fs, debugfs, resize2fs,
    # dumpe2fs, e2image, e2label, e2freefrag, e4defrag, logsave,
    # findfs, filefrag, blkid, chattr, lsattr, mklost+found).
    "reforger",
    # raspi-config: MIT-licensed Raspberry Pi configuration tool vendored
    # from RPi-Distro/raspi-config@08a52319 (trixie branch). nonint
    # subcommands work without whiptail + parted.
    "raspi-config",

    # ── Login chain ───────────────────────────────────────────────────
    # shadow: real /bin/login with shadow-getty supervised on tty1 by
    # OpenRC. Replaces toybox's truncation-bug-prone /bin/login + passwd.
    # Without this, the Pi boots to a tty1 with no usable login prompt.
    "shadow",

    # ── Network tooling ───────────────────────────────────────────────
    # iproute-go: u-root's ip(8) replacement. toybox's ip applet can't
    # enumerate TUN devices (e.g. tailscale0) and prints "Invalid link"
    # for the whole `ip` invocation. iproute-go's recipe
    # `replaces=["toybox"]` claims /bin/ip via the package transition.
    "jonerix-netutils",

    # ── Interactive niceties (parity with running jonerix-tormenta) ───
    # These bloat the image by ~25 MB total but make the resulting host
    # feel like a usable workstation rather than an embedded appliance.
    # For a leaner image pass --no-default-packages plus your own
    # --packages list.
    "zsh",        # interactive shell w/ prompt
    "gitredoxide",   # git in pure Rust (no GPL git userland)
    "ripgrep",    # fast recursive grep
    "pico",       # text editor (apache-2.0, alpine-2.26)
    "fastfetch",  # system-info banner; pleasant on first login

    # ── TLS trust store ───────────────────────────────────────────────
    # Mozilla CA bundle (packages/extra/ca-certificates, MPL-2.0 data,
    # the one non-permissive-list exception). Package-owned, so
    # `jpkg upgrade` refreshes it; it also owns /etc/ssl/cert.pem (a
    # symlink to the bundle) via `replaces = ["libressl"]`. Installed in a
    # final pass, see jpkg_install().
    "ca-certificates",
]

# Installed last with `jpkg install --force` so that, whatever order the
# main transaction used, the package that owns a contested path ends up
# on disk and in the database (ca-certificates takes /etc/ssl/cert.pem
# over from libressl).
LATE_PACKAGES = [
    "ca-certificates",
]

# Always present, regardless of --packages. These are load-bearing for Pi 5.
# jpkg itself: without it the image has no package manager (the build host's
# jpkg only drives the build), and an unregistered copy is never upgraded.
MANDATORY_PACKAGES = [
    "jonerix-raspi5-fixups",
    "jpkg",
]

# Default release tag the image pins to. Read from
# config/defaults/etc/os-release's VERSION_ID at build time so a
# `jonerix 1.1.7` source tree builds an image whose package set is the
# v1.1.7 release set, not whatever the rolling `packages` mirror
# happens to serve at build time. This makes the image artifact
# reproducible: same source tree → same image, regardless of when
# you build.
#
# Override at runtime with --release-tag to build a "preview" image
# pointing at the rolling mirror (`packages`) or a different release.
def _default_release_tag() -> str:
    try:
        repo_root = Path(__file__).resolve().parents[2]
        osr = (repo_root / "config" / "defaults" / "etc" / "os-release").read_text()
        for line in osr.splitlines():
            if line.startswith("VERSION_ID="):
                return "v" + line.split("=", 1)[1].strip().strip('"')
    except Exception:
        pass
    return "packages"  # safe rolling fallback

DEFAULT_RELEASE_TAG = _default_release_tag()
REPO_ROOT = Path(__file__).resolve().parents[2]

# Base account files seeded into the image before any package installs.
# Package hooks (openntpd's _ntp, unbound, docker's addgroup-safe calls)
# append to these; addgroup-safe refuses to touch a missing /etc/group.
# (name, mode) — copied from config/defaults/etc/ only if absent.
BASE_ACCOUNT_FILES = [
    ("passwd", 0o644),
    ("group", 0o644),
    ("shadow", 0o600),
    ("shells", 0o644),
]

RELEASE_BASE_URL = "https://github.com/stormj-UH/jonerix/releases/download"
ROLLING_TAG = "packages"

# Firmware tarball for the Pi 5 boot partition (kernel_2712.img, DTBs, overlays,
# start4.elf, fixup4.dat, etc). Pulled from raspberrypi/firmware at build time
# when --firmware-cache is passed, or copied from --firmware-dir. License:
# Broadcom Redistributable (see boot/LICENCE.broadcom in that repo).
#
# We pin a specific tag rather than tracking master so builds are reproducible.
FIRMWARE_REPO_TAG = "1.20240306"  # Conservative pin; bump in a PR when needed.
FIRMWARE_TARBALL_URL = (
    "https://github.com/raspberrypi/firmware/archive/refs/tags/"
    f"{FIRMWARE_REPO_TAG}.tar.gz"
)

# Files we care about from the firmware repo's boot/ directory. Anything not
# listed here is skipped; keeps the boot partition lean.
PI5_FIRMWARE_FILES = [
    # GPU / second-stage firmware (Pi 4/5 read this via EEPROM loader)
    "fixup4.dat",
    "fixup4cd.dat",
    "fixup4db.dat",
    "fixup4x.dat",
    "start4.elf",
    "start4cd.elf",
    "start4db.elf",
    "start4x.elf",
    # Pi 5 kernel image and device tree
    "kernel_2712.img",
    "bcm2712-rpi-5-b.dtb",
    # Licences + README from boot/
    "LICENCE.broadcom",
]

# ----------------------------------------------------------------------------
# Logging
# ----------------------------------------------------------------------------


def log(msg: str) -> None:
    sys.stdout.write(f"[pi5-image] {msg}\n")
    sys.stdout.flush()


def die(msg: str, code: int = 1) -> None:
    sys.stderr.write(f"[pi5-image] error: {msg}\n")
    sys.exit(code)


# ----------------------------------------------------------------------------
# Shell-out helpers
# ----------------------------------------------------------------------------


def run(cmd: list[str], *, check: bool = True, capture: bool = False,
        env: Optional[dict] = None, cwd: Optional[str] = None) -> subprocess.CompletedProcess:
    """Run a subprocess with sane defaults. Logs the command."""
    log("$ " + " ".join(cmd))
    return subprocess.run(
        cmd,
        check=check,
        capture_output=capture,
        text=True,
        env=env,
        cwd=cwd,
    )


def run_out(cmd: list[str]) -> str:
    """Run and return stripped stdout."""
    return run(cmd, capture=True).stdout.strip()


def require_cmd(*cmds: str) -> None:
    missing = [c for c in cmds if shutil.which(c) is None]
    if missing:
        die(f"missing required commands: {', '.join(missing)}")


def require_root() -> None:
    if os.geteuid() != 0:
        die("must be run as root (needs losetup + mount)")


# ----------------------------------------------------------------------------
# Image + partitioning
# ----------------------------------------------------------------------------


def parse_size(s: str) -> int:
    """Parse '4G', '512M', '2048K', or a raw byte count."""
    s = s.strip().upper()
    mult = 1
    if s.endswith("K"):
        mult, s = 1024, s[:-1]
    elif s.endswith("M"):
        mult, s = 1024 ** 2, s[:-1]
    elif s.endswith("G"):
        mult, s = 1024 ** 3, s[:-1]
    elif s.endswith("T"):
        mult, s = 1024 ** 4, s[:-1]
    try:
        return int(float(s) * mult)
    except ValueError:
        die(f"unparseable size: {s}")


def allocate_sparse(path: Path, size_bytes: int) -> None:
    log(f"allocating sparse image: {path} ({size_bytes} bytes)")
    if path.exists():
        path.unlink()
    # truncate is the portable way to create a sparse file; no dd/if=/dev/zero.
    run(["truncate", "-s", str(size_bytes), str(path)])


def partition_mbr(img_path: Path, boot_mb: int) -> None:
    """Lay out an MBR table: p1 FAT32 (bootable), p2 Linux.

    Pi 5 firmware does not understand GPT for the boot partition -- only MBR.
    """
    log("writing MBR partition table via sfdisk")
    # 4 MiB-aligned start (sector 8192) matches official Raspberry Pi OS images
    # and is safe for SD wear-leveling block boundaries.
    # Partition 1 starts at sector 8192 (4 MiB-aligned) — matches official
    # Raspberry Pi OS images and is SD-friendly. Partition 2 must start
    # immediately after p1 (start = 8192 + size_of_p1) and takes all
    # remaining space. Leaving p2's start unspecified lets sfdisk pick
    # the first free region, which is the 6 KiB pre-p1 gap from sectors
    # 2048-8191 — giving you a 3 MiB "root" partition and partition-
    # table chaos. Pin it explicitly.
    p1_start = 8192
    p1_size = boot_mb * 2048
    p2_start = p1_start + p1_size
    layout = (
        "label: dos\n"
        "unit: sectors\n"
        f"1 : start={p1_start}, size={p1_size}, type=c, bootable\n"  # 0x0C = FAT32 LBA
        f"2 : start={p2_start}, type=83\n"  # 0x83 = Linux; grows to end of disk
    )
    proc = subprocess.run(
        ["sfdisk", str(img_path)],
        input=layout,
        text=True,
        check=True,
    )
    # sfdisk exits non-zero on real errors; check=True handled it.
    _ = proc


def losetup_attach(img_path: Path) -> str:
    """Attach image to a loop device and make partition sub-devices appear.

    Returns the parent loop device path, e.g. '/dev/loop0'. After this
    call, '/dev/loop0p1' and '/dev/loop0p2' are expected to exist.

    Why this is fiddly: `losetup --partscan` only creates /dev/loopNpM
    devices when the loop driver has `max_part > 0`. On GitHub-hosted
    runners the loop module is loaded with max_part=0 by default, so
    --partscan silently no-ops. We work around that by calling
    `partprobe` (from util-linux) after losetup, which issues a
    BLKRRPART ioctl that the kernel honors even when max_part=0 — it
    just surfaces the partitions as block devices through a different
    code path.
    """
    dev = run_out(["losetup", "--find", "--show", "--partscan", str(img_path)])

    # Belt + braces: nudge the kernel to enumerate the partitions even
    # if --partscan silently didn't. partprobe returns 0 whether or not
    # the kernel created nodes, so this is cheap.
    run(["partprobe", dev], check=False)

    # Wait up to 3s for the partition nodes. If they still aren't
    # there, fall back to a second-loop-per-partition layout using
    # --offset/--sizelimit (no partscan needed at all).
    for _ in range(30):
        if Path(f"{dev}p1").exists() and Path(f"{dev}p2").exists():
            return dev
        time.sleep(0.1)

    # Fallback: detach and re-attach with per-partition loop devices.
    log("partscan+partprobe didn't expose partitions; using offset-loops")
    run(["losetup", "-d", dev], check=False)
    return _losetup_offset_pair(img_path)


def _losetup_offset_pair(img_path: Path) -> str:
    """Create two loop devices, one per partition, by reading the MBR
    and passing --offset/--sizelimit to losetup. Returns a synthetic
    prefix such that `<prefix>p1` and `<prefix>p2` resolve to the
    per-partition loop devices. The prefix is the directory where we
    symlinked them; this keeps the rest of the pipeline's
    f"{loop}p1" / f"{loop}p2" idiom working unchanged.
    """
    # Read the four 16-byte MBR partition entries at offset 0x1BE.
    with img_path.open("rb") as f:
        f.seek(0x1BE)
        mbr = f.read(64)
    # Each entry: 8 bytes of flags + 4 bytes start LBA + 4 bytes sector count
    # (little-endian). We only use entries 1 and 2.
    def _entry(idx: int) -> tuple[int, int]:
        off = idx * 16
        start = int.from_bytes(mbr[off + 8:off + 12], "little")
        count = int.from_bytes(mbr[off + 12:off + 16], "little")
        return start * 512, count * 512

    p1_off, p1_sz = _entry(0)
    p2_off, p2_sz = _entry(1)
    if p1_sz == 0 or p2_sz == 0:
        die(f"MBR doesn't describe two partitions: p1={p1_sz} p2={p2_sz}")

    loop1 = run_out([
        "losetup", "--find", "--show",
        f"--offset={p1_off}", f"--sizelimit={p1_sz}", str(img_path),
    ])
    loop2 = run_out([
        "losetup", "--find", "--show",
        f"--offset={p2_off}", f"--sizelimit={p2_sz}", str(img_path),
    ])

    # Expose as /tmp/pi5-loopXXXXXXp1 / p2 so the caller's f-string
    # concatenation still works. Symlink targets point at the two
    # real loop devices.
    prefix_dir = Path(tempfile.mkdtemp(prefix="pi5-loop-"))
    prefix = str(prefix_dir / "loop")
    Path(f"{prefix}p1").symlink_to(loop1)
    Path(f"{prefix}p2").symlink_to(loop2)
    # Stash real loop-device names on the prefix directory so detach
    # can find them without re-parsing the MBR.
    (prefix_dir / ".loops").write_text(f"{loop1}\n{loop2}\n")
    log(f"offset-loops: p1={loop1} p2={loop2}")
    return prefix


def losetup_detach(dev: str) -> None:
    """Detach whatever `losetup_attach` returned. Handles both the
    partscan-happy path (`dev` is a /dev/loopN) and the fallback
    offset-pair path (`dev` is a symlink-prefix with a sibling
    `.loops` manifest naming the two real loop devices)."""
    # Fallback path: prefix_dir contains a .loops manifest.
    loops_file = Path(dev).parent / ".loops"
    if loops_file.exists():
        for loop in loops_file.read_text().split():
            run(["losetup", "-d", loop], check=False)
        # Clean up the symlink directory too.
        shutil.rmtree(Path(dev).parent, ignore_errors=True)
        return
    run(["losetup", "-d", dev], check=False)


# ----------------------------------------------------------------------------
# Filesystem formatting
# ----------------------------------------------------------------------------


def format_boot(part: str) -> None:
    log(f"formatting {part} as FAT32 (label BOOT)")
    run(["mkfs.vfat", "-F", "32", "-n", "BOOT", part])


def format_root(part: str) -> None:
    log(f"formatting {part} as ext4 (label root)")
    # errors=remount-ro is set via fstab later; -L matches what raspi5-fixups
    # expects. -m 1 keeps root reserve small (default 5% is wasteful on SD).
    run(["mkfs.ext4", "-F", "-q", "-L", "root", "-m", "1", part])


def read_mbr_partuuid(img_path: Path, partnum: int) -> str:
    """Compute the PARTUUID of an MBR partition from the image directly.

    For MBR disks the kernel synthesises PARTUUID as
    `<disk-signature>-<partition-number>`, where disk-signature is the
    4-byte little-endian value at offset 0x1B8 of the MBR, formatted
    as 8 lowercase hex digits; partition-number is the 1-based index
    formatted as 2 hex digits. Reading the image ourselves dodges two
    problems: per-partition loop devices (the fallback path) don't
    expose PARTUUID via blkid, and some blkid versions lag behind
    recent kernel changes to PARTUUID formatting.
    """
    with img_path.open("rb") as f:
        f.seek(0x1B8)
        sig = f.read(4)
    if len(sig) != 4:
        die(f"short read on MBR disk signature in {img_path}")
    return f"{int.from_bytes(sig, 'little'):08x}-{partnum:02x}"


def format_ext4_uuid(raw: bytes) -> str:
    """16 raw superblock bytes -> the lowercase dashed form blkid prints."""
    h = raw.hex()
    return f"{h[0:8]}-{h[8:12]}-{h[12:16]}-{h[16:20]}-{h[20:32]}"


def format_vfat_volid(raw: bytes) -> str:
    """4 little-endian volume-ID bytes -> blkid's uppercase XXXX-XXXX."""
    return f"{raw[3]:02X}{raw[2]:02X}-{raw[1]:02X}{raw[0]:02X}"


def read_fs_uuid(part: str, fstype: str) -> str:
    """Read the filesystem UUID straight from the superblock of `part`.

    Same value `blkid -s UUID -o value` reports, but without depending on
    which blkid is installed (reforger's blkid does not recognise FAT) or on
    the partition being visible to blkid's probing (the offset-loop
    fallback). ext4: s_uuid at superblock (byte 1024) + 0x68, after checking
    the 0xEF53 magic at +0x38. FAT32: BS_VolID at 67 when "FAT32" sits at
    82; FAT12/16: BS_VolID at 39 when "FAT" sits at 54.
    """
    with open(part, "rb") as f:
        if fstype == "ext4":
            f.seek(1024)
            sb = f.read(0x78)
            if len(sb) < 0x78 or sb[0x38:0x3A] != b"\x53\xef":
                die(f"{part}: no ext2/3/4 superblock magic")
            return format_ext4_uuid(sb[0x68:0x78])
        if fstype == "vfat":
            bs = f.read(512)
            if len(bs) < 512 or bs[510:512] != b"\x55\xaa":
                die(f"{part}: no FAT boot-sector signature")
            if bs[82:87] == b"FAT32":
                return format_vfat_volid(bs[67:71])
            if bs[54:57] == b"FAT":
                return format_vfat_volid(bs[39:43])
            die(f"{part}: not a FAT12/16/32 boot sector")
    die(f"read_fs_uuid: unsupported fstype {fstype}")
    return ""


# ----------------------------------------------------------------------------
# Mount context
# ----------------------------------------------------------------------------


@contextlib.contextmanager
def mount(part: str, mnt: Path):
    mnt.mkdir(parents=True, exist_ok=True)
    run(["mount", part, str(mnt)])
    try:
        yield mnt
    finally:
        run(["umount", str(mnt)], check=False)


# ----------------------------------------------------------------------------
# jpkg install into staging rootfs
# ----------------------------------------------------------------------------


def jpkg_install(root: Path, packages: Iterable[str], release_tag: str) -> None:
    pkgs = list(packages)
    if not pkgs:
        log("(no packages requested)")
        return

    # merged-usr: jonerix ships /usr as a symlink to / so every path
    # that references /usr/... resolves to the same flat tree jpkg
    # writes to (/bin, /lib, /include, /share). Python 3.14 was
    # built with --prefix=/usr; at runtime it resolves sys.prefix
    # via /proc/self/exe + landmark discovery and expects its stdlib
    # at /usr/lib/python3.14/. Without the symlink the chrooted
    # `python3 -m ensurepip` post_install hook dies with:
    #   "Fatal Python error: Failed to import encodings module"
    # Reproduced in CI 2026-04-20 run 24649369096. Create it before
    # any jpkg install so /usr resolves correctly from the very first
    # hook run. Safe to re-create (symlink target is stable).
    usr_link = root / "usr"
    if not usr_link.is_symlink():
        # If something installed earlier created it as a dir, move
        # its contents into the flat tree; then replace with symlink.
        if usr_link.is_dir():
            for child in usr_link.iterdir():
                dest = root / child.name
                if dest.exists():
                    # Merge directories; leave conflicting files alone.
                    if dest.is_dir() and child.is_dir():
                        for sub in child.rglob("*"):
                            rel = sub.relative_to(child)
                            target = dest / rel
                            if not target.exists():
                                target.parent.mkdir(parents=True, exist_ok=True)
                                shutil.move(str(sub), str(target))
                else:
                    shutil.move(str(child), str(dest))
            usr_link.rmdir()
        # Use a relative symlink ('.') so mounts under $root don't
        # escape to the host when the chroot resolves /usr.
        usr_link.symlink_to(".")
    log(f"merged-usr: {usr_link} -> .")

    # Account files before the first package hook runs.
    seed_base_accounts(root)
    seed_release(root, release_tag)

    # `--root <path>` redirects jpkg's entire worldview into <path>,
    # including its cache + index + db. So even if we've called
    # `jpkg update` on the host, the rooted install still needs its
    # own `jpkg --root <path> update` first to populate
    # <path>/var/cache/jpkg/INDEX and the keys dir. Before the update
    # can succeed we need:
    #  - /etc/jpkg/repos.conf pointing at the release mirror
    #  - /etc/jpkg/keys/jonerix.pub to verify INDEX signatures
    # ...both cloned from the host's jpkg config (CI shipped a ready
    # jpkg layout in /etc/jpkg).
    staging_jpkg = root / "etc" / "jpkg"
    (staging_jpkg / "keys").mkdir(parents=True, exist_ok=True)

    # Pin the staging mirror to the release tag for the duration of the
    # install. This is what makes the artifact reproducible: jpkg
    # resolves every package against the v<VERSION_ID> release's pinned
    # INDEX, not the rolling `packages` release that floats forward.
    # The post-install rewrite below switches it to rolling so the
    # booted Pi tracks main going forward (same model as Debian:
    # install from a release snapshot, then `apt update` follows
    # whatever channel the system is configured for).
    pinned_repo_conf = (
        f"# Generated by build-image.py — pinned to release tag {release_tag}\n"
        f"# for a reproducible install. Rewritten to the rolling mirror\n"
        f"# below before the image is sealed.\n"
        f"[repo]\n"
        f'url = "{RELEASE_BASE_URL}/{release_tag}"\n'
    )
    (staging_jpkg / "repos.conf").write_text(pinned_repo_conf)
    log(f"staging jpkg repos.conf -> {RELEASE_BASE_URL}/{release_tag} (pinned)")

    # Trust keys: copy from host so INDEX signatures verify.
    host_jpkg = Path("/etc/jpkg")
    if (host_jpkg / "keys").is_dir():
        for k in (host_jpkg / "keys").iterdir():
            dst = staging_jpkg / "keys" / k.name
            if not dst.exists():
                shutil.copy(k, dst)

    log(f"jpkg update -r {root}")
    run(["jpkg", "--root", str(root), "update"])

    if "toybox" in pkgs:
        # Several later packages replace toybox applet links in post_install
        # hooks (/bin/sh, /bin/login, /bin/reboot). Install toybox first so
        # those hooks have cat/sed/ln/cp available and toybox cannot clobber
        # their final links later in the same install transaction.
        log(f"jpkg install -r {root} toybox (bootstrap)")
        run(["jpkg", "--root", str(root), "install", "toybox"])

    late = [p for p in pkgs if p in LATE_PACKAGES]
    main_pkgs = [p for p in pkgs if p not in LATE_PACKAGES]

    log(f"jpkg install -r {root} {' '.join(main_pkgs)}")
    # --root is a top-level flag BEFORE the subcommand.
    if main_pkgs:
        run(["jpkg", "--root", str(root), "install"] + main_pkgs)
    for pkg in late:
        # --force: reinstall even if the main pass pulled it in as a
        # dependency, so its files (and `replaces` ownership transfer)
        # land after everything else.
        log(f"jpkg install -r {root} --force {pkg} (late pass)")
        run(["jpkg", "--root", str(root), "install", "--force", pkg])

    # Switch the booted system back to the rolling mirror so future
    # `jpkg update` / `jpkg upgrade` follow main rather than staying
    # frozen on the release snapshot. Users who want the host pinned
    # forever can `jpkg conform <ver>` post-boot.
    rolling_repo_conf = (
        f"# Default jonerix package mirror. Tracks the rolling `{ROLLING_TAG}` release\n"
        f"# at github.com/stormj-UH/jonerix/releases. To pin this host to a specific\n"
        f"# release version (e.g. v1.1.7), run: jpkg conform 1.1.7\n"
        f"[repo]\n"
        f'url = "{RELEASE_BASE_URL}/{ROLLING_TAG}"\n'
    )
    (staging_jpkg / "repos.conf").write_text(rolling_repo_conf)
    log(f"sealed jpkg repos.conf -> {RELEASE_BASE_URL}/{ROLLING_TAG} (rolling)")


# ----------------------------------------------------------------------------
# Firmware handling
# ----------------------------------------------------------------------------


def fetch_firmware(dest_tarball: Path, url: str = FIRMWARE_TARBALL_URL) -> None:
    """Download the raspberrypi/firmware tarball if not already cached,
    validating any existing cache file before trusting it.

    A size > 0 check isn't enough: a previous run that died mid-
    download leaves a partial file the next run then hands to bsdtar
    and gets 'Error opening archive'. Run a cheap `bsdtar -tf` listing
    to confirm the cache is a valid archive before reusing it; fall
    through to re-download on any failure.
    """
    if dest_tarball.exists() and dest_tarball.stat().st_size > 0:
        # Cheap integrity probe.
        probe = subprocess.run(
            ["bsdtar", "-tf", str(dest_tarball)],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        if probe.returncode == 0:
            log(f"firmware tarball already cached (valid): {dest_tarball}")
            return
        log(f"firmware tarball cached but UNREADABLE; redownloading")
        dest_tarball.unlink(missing_ok=True)

    dest_tarball.parent.mkdir(parents=True, exist_ok=True)
    log(f"downloading firmware tarball: {url}")
    tmp = dest_tarball.with_suffix(dest_tarball.suffix + ".partial")
    with urllib.request.urlopen(url, timeout=300) as resp, tmp.open("wb") as fp:
        shutil.copyfileobj(resp, fp, length=1 << 20)
    tmp.rename(dest_tarball)


def extract_firmware_to_boot(tarball: Path, boot_mnt: Path) -> None:
    """Extract just the Pi 5-relevant pieces from the firmware tarball into
    the FAT32 boot partition.

    Uses bsdtar (permissive). Filters to boot/overlays and the files listed
    in PI5_FIRMWARE_FILES. Anything else (bootcode.bin for Pi 3, Pi 4 kernels,
    etc.) is dropped so the small boot partition isn't wasted.
    """
    log(f"extracting firmware from {tarball} to {boot_mnt}")
    # raspberrypi/firmware tarballs unpack to firmware-<tag>/boot/*
    staging = Path(tempfile.mkdtemp(prefix="pi5-fw-"))
    try:
        # bsdtar is the jonerix standard (scripts/ci-build-aarch64.sh). --numeric-owner
        # keeps FAT32 happy (vfat has no concept of owners).
        run(["bsdtar", "-xf", str(tarball), "-C", str(staging)])
        # Find the extracted boot/ dir.
        roots = [p for p in staging.iterdir() if p.is_dir()]
        if not roots:
            die("firmware tarball had no top-level directory")
        boot_src = roots[0] / "boot"
        if not boot_src.is_dir():
            die(f"no boot/ directory in firmware tarball at {boot_src}")
        # Copy the whitelisted files.
        copied = 0
        for name in PI5_FIRMWARE_FILES:
            src = boot_src / name
            if not src.exists():
                log(f"WARN: firmware file missing, skipping: {name}")
                continue
            shutil.copy2(src, boot_mnt / name)
            copied += 1
        # Copy overlays/ wholesale -- needed for dtoverlay=... in config.txt.
        overlays_src = boot_src / "overlays"
        if overlays_src.is_dir():
            overlays_dst = boot_mnt / "overlays"
            overlays_dst.mkdir(exist_ok=True)
            for f in overlays_src.iterdir():
                if f.is_file():
                    shutil.copy2(f, overlays_dst / f.name)
            log(f"copied {sum(1 for _ in overlays_dst.iterdir())} overlay files")
        log(f"copied {copied} firmware files to boot partition")
    finally:
        shutil.rmtree(staging, ignore_errors=True)


def copy_local_firmware(src_dir: Path, boot_mnt: Path) -> None:
    """Alternative to fetch_firmware: user points us at a pre-extracted dir."""
    if not src_dir.is_dir():
        die(f"--firmware-dir not a directory: {src_dir}")
    copied = 0
    for name in PI5_FIRMWARE_FILES:
        src = src_dir / name
        if src.exists():
            shutil.copy2(src, boot_mnt / name)
            copied += 1
    overlays_src = src_dir / "overlays"
    if overlays_src.is_dir():
        overlays_dst = boot_mnt / "overlays"
        overlays_dst.mkdir(exist_ok=True)
        for f in overlays_src.iterdir():
            if f.is_file():
                shutil.copy2(f, overlays_dst / f.name)
    log(f"copied {copied} firmware files from {src_dir}")


def require_boot_firmware(boot_mnt: Path) -> None:
    """Fail fast if a supposedly self-contained image lacks Pi 5 boot files."""
    required = [
        "kernel_2712.img",
        "bcm2712-rpi-5-b.dtb",
        "start4.elf",
        "fixup4.dat",
    ]
    missing = [
        name for name in required
        if not (boot_mnt / name).is_file() or (boot_mnt / name).stat().st_size == 0
    ]
    if missing:
        die("firmware payload missing required boot files: " + ", ".join(missing))


# ----------------------------------------------------------------------------
# Rootfs customization
# ----------------------------------------------------------------------------


def write_file(path: Path, content: str, mode: int = 0o644) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content)
    path.chmod(mode)


def seed_base_accounts(root: Path) -> None:
    """Copy config/defaults/etc/{passwd,group,shadow,shells} into the image
    if absent, before any package installs.

    No package ships a root account, and package hooks only append service
    users (openntpd's _ntp, unbound) or refuse to run on a missing file
    (addgroup-safe). Existing files are never overwritten, so a re-run or a
    hook that already created them wins.
    """
    src_dir = REPO_ROOT / "config" / "defaults" / "etc"
    etc = root / "etc"
    etc.mkdir(parents=True, exist_ok=True)
    for name, mode in BASE_ACCOUNT_FILES:
        dst = etc / name
        if dst.exists():
            continue
        src = src_dir / name
        if not src.is_file():
            die(f"missing {src}; cannot seed /etc/{name}")
        shutil.copyfile(src, dst)
        dst.chmod(mode)
        log(f"seeded /etc/{name} from {src.relative_to(REPO_ROOT)}")


def check_ca_bundle(root: Path, packages: list[str]) -> None:
    """The CA bundle comes from the ca-certificates package (pinned sha256 in
    its recipe), not from an unpinned download at image-build time."""
    bundle = root / "etc" / "ssl" / "certs" / "ca-certificates.crt"
    if "ca-certificates" not in packages:
        log("WARN: ca-certificates not in the package set; TLS clients "
            "will have no trust store")
        return
    if not bundle.is_file() or bundle.stat().st_size == 0:
        die("ca-certificates was installed but /etc/ssl/certs/ca-certificates.crt is missing")
    log(f"CA bundle: {bundle.stat().st_size} bytes (package ca-certificates)")


def write_hostname(root: Path, hostname: str) -> None:
    write_file(root / "etc" / "hostname", hostname + "\n")
    # /etc/hosts: keep it minimal but resolve our own hostname to 127.0.1.1
    hosts = (
        "127.0.0.1   localhost\n"
        "::1         localhost\n"
        f"127.0.1.1   {hostname}\n"
    )
    write_file(root / "etc" / "hosts", hosts)


def write_fstab(root: Path, boot_uuid: str, root_uuid: str) -> None:
    """Write /etc/fstab referencing filesystems by UUID so the image works
    equally on /dev/mmcblk0p* (SD), /dev/sda* (USB) and /dev/nvme0n1p* .

    Not PARTUUID: toybox mount (what localmount runs) resolves only UUID=,
    through `blkid -U`; a PARTUUID= spec reaches mount(2) verbatim and fails,
    which left /boot unmounted on every Pi built so far. cmdline.txt keeps
    root=PARTUUID= because the kernel resolves that one itself.

    raspi5-fixups post_install appends devpts / sysfs / tmpfs lines
    idempotently, but we include them here so a fresh image is correct
    before the first package manager run. errors=remount-ro matches what
    that fixup enforces. Never move noatime into cmdline rootflags=: ext4
    rejects it there and the kernel panics.
    """
    fstab = (
        "# /etc/fstab -- jonerix Pi 5 image\n"
        "# Generated by image/pi5/build-image.py. Safe to edit by hand.\n"
        "# Filesystem UUIDs, so SD, USB and NVMe boot work identically.\n"
        f"UUID={root_uuid}  /     ext4    defaults,noatime,errors=remount-ro  0 1\n"
        f"UUID={boot_uuid}  /boot  vfat    defaults,noatime                    0 2\n"
        "devpts                     /dev/pts    devpts  gid=5,mode=0620,ptmxmode=0666       0 0\n"
        "sysfs                      /sys        sysfs   defaults                            0 0\n"
        "tracefs                    /sys/kernel/tracing  tracefs  nosuid,nodev,noexec,relatime  0 0\n"
        "proc                       /proc       proc    defaults                            0 0\n"
        "tmpfs                      /tmp        tmpfs   defaults,nosuid,nodev,size=20%      0 0\n"
        "tmpfs                      /run        tmpfs   defaults,nosuid,nodev,size=20%      0 0\n"
    )
    write_file(root / "etc" / "fstab", fstab)


def write_ssh_key(root: Path, key: str) -> None:
    # /root/.ssh/authorized_keys with 0600 perms, 0700 on the dir.
    ssh_dir = root / "root" / ".ssh"
    ssh_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
    ssh_dir.chmod(0o700)
    auth = ssh_dir / "authorized_keys"
    # Append, in case dropbear's post_install dropped something.
    existing = auth.read_text() if auth.exists() else ""
    content = existing + (key.rstrip() + "\n")
    write_file(auth, content, mode=0o600)


def enable_openrc_service(root: Path, svc: str, runlevel: str = "default") -> None:
    """Symlink /etc/runlevels/<runlevel>/<svc> -> /etc/init.d/<svc>."""
    rl = root / "etc" / "runlevels" / runlevel
    rl.mkdir(parents=True, exist_ok=True)
    link = rl / svc
    if link.is_symlink() or link.exists():
        return
    link.symlink_to(f"/etc/init.d/{svc}")


def disable_openrc_service(root: Path, svc: str, runlevel: str) -> None:
    link = root / "etc" / "runlevels" / runlevel / svc
    link.unlink(missing_ok=True)


def force_symlink(root: Path, path: str, target: str) -> None:
    link = root / path.lstrip("/")
    link.parent.mkdir(parents=True, exist_ok=True)
    if link.exists() or link.is_symlink():
        if link.is_dir() and not link.is_symlink():
            die(f"cannot replace directory with symlink: /{path.lstrip('/')}")
        link.unlink()
    link.symlink_to(target)


def normalize_login_timeout(root: Path) -> None:
    login_defs = root / "etc" / "login.defs"
    if not login_defs.exists():
        return
    lines = login_defs.read_text().splitlines()
    saw = False
    out = []
    for line in lines:
        if re.match(r"^\s*LOGIN_TIMEOUT\s", line):
            out.append("LOGIN_TIMEOUT\t0")
            saw = True
        else:
            out.append(line)
    if not saw:
        out.append("LOGIN_TIMEOUT\t0")
    login_defs.write_text("\n".join(out) + "\n")


def enforce_pi5_boot_defaults(root: Path) -> None:
    """Make image-critical replacement links match the known-good Pi."""
    if (root / "bin" / "mksh").exists():
        force_symlink(root, "/bin/sh", "mksh")

    shadow_bins = (
        "passwd login chpasswd chage chfn chsh chgpasswd useradd userdel "
        "usermod groupadd groupdel groupmod gpasswd newgrp newusers nologin "
        "vipw pwck grpck pwconv pwunconv grpconv grpunconv expiry logoutd "
        "newgidmap newuidmap faillog lastlog sulogin"
    ).split()
    for name in shadow_bins:
        if (root / "bin" / f"shadow-{name}").exists():
            force_symlink(root, f"/bin/{name}", f"shadow-{name}")

    if (root / "bin" / "adduser-safe").exists():
        force_symlink(root, "/bin/adduser", "adduser-safe")
    if (root / "bin" / "reboot-openrc").exists():
        force_symlink(root, "/bin/reboot", "reboot-openrc")
    elif (root / "local" / "bin" / "reboot-openrc").exists():
        force_symlink(root, "/bin/reboot", "/usr/local/bin/reboot-openrc")

    normalize_login_timeout(root)


def validate_pi5_boot_defaults(root: Path, packages: list[str]) -> None:
    problems: list[str] = []

    def expect_link(path: str, targets: set[str]) -> None:
        link = root / path.lstrip("/")
        if not link.is_symlink():
            problems.append(f"{path} is not a symlink")
            return
        actual = os.readlink(link)
        if actual not in targets:
            problems.append(f"{path} -> {actual}, expected one of {sorted(targets)}")

    expect_link("/bin/sh", {"mksh"})
    expect_link("/bin/login", {"shadow-login"})
    expect_link("/bin/passwd", {"shadow-passwd"})
    expect_link("/bin/adduser", {"adduser-safe"})
    expect_link(
        "/bin/reboot",
        {
            "reboot-openrc",
            "/bin/reboot-openrc",
            "/usr/local/bin/reboot-openrc",
            "/local/bin/reboot-openrc",
        },
    )

    shadow_login = root / "etc" / "init.d" / "shadow-login"
    if not shadow_login.is_file() or shadow_login.stat().st_size == 0:
        problems.append("/etc/init.d/shadow-login is missing or empty")
    else:
        text = shadow_login.read_text(errors="replace")
        expected = (
            'supervisor="supervise-daemon"',
            'command="/bin/shadow-getty"',
            "respawn_max=0",
        )
        # shadow <= r9 hard-codes /dev/tty1; r10+ defaults to tty1 through
        # its multiplexed tty= variable.
        serves_tty1 = ('command_args="/dev/tty1"' in text
                       or ("tty1" in text and 'command_args="/dev/${tty}"' in text))
        if not all(token in text for token in expected) or not serves_tty1:
            problems.append("/etc/init.d/shadow-login is not the supervised shadow-getty service")

    disable_eee = root / "etc" / "init.d" / "disable-eee"
    if not disable_eee.is_file():
        problems.append("/etc/init.d/disable-eee is missing")
    else:
        text = disable_eee.read_text(errors="replace")
        if "after dhcpcd" not in text or "continuing boot" not in text:
            problems.append("/etc/init.d/disable-eee is not the tolerant post-dhcpcd service")

    login_defs = root / "etc" / "login.defs"
    if login_defs.exists():
        for line in login_defs.read_text(errors="replace").splitlines():
            if re.match(r"^\s*LOGIN_TIMEOUT\s", line) and line.split()[-1] != "0":
                problems.append(f"/etc/login.defs keeps nonzero {line!r}")

    passwd = root / "etc" / "passwd"
    if not passwd.is_file() or not re.search(
            r"^root:[^:]*:0:0:", passwd.read_text(errors="replace"), re.M):
        problems.append("/etc/passwd has no root account")
    shadow = root / "etc" / "shadow"
    if not shadow.is_file():
        problems.append("/etc/shadow is missing")
    elif shadow.stat().st_mode & 0o077:
        problems.append(f"/etc/shadow is mode {shadow.stat().st_mode & 0o777:o}, expected 600")

    if "dropbear" in packages:
        ssh = ssh_service(root)
        if not ssh:
            problems.append("dropbear is installed but no /etc/init.d/sshd service exists "
                            "(needs a dropbear package that ships it)")
        elif not (root / "etc" / "runlevels" / "default" / ssh).is_symlink():
            problems.append(f"/etc/init.d/{ssh} is not in the default runlevel")

    fstab = root / "etc" / "fstab"
    fstab_text = fstab.read_text(errors="replace") if fstab.is_file() else ""
    for mnt in ("/", "/boot"):
        if not re.search(rf"^UUID=[0-9A-Fa-f-]+\s+{re.escape(mnt)}\s", fstab_text, re.M):
            problems.append(f"/etc/fstab has no UUID= entry for {mnt}")

    if problems:
        die("Pi 5 boot defaults failed validation:\n  - " + "\n  - ".join(problems))


# ----------------------------------------------------------------------------
# Restricted-firmware opt-in installer
# ----------------------------------------------------------------------------
#
# jonerix's runtime is permissive-only by policy (see CLAUDE.md). Two
# Pi-specific components that most users want live on the wrong side of
# that line and are NOT shipped in this image:
#
#   1. Linux kernel modules (GPL-2.0) -- needed for WiFi, Bluetooth, USB
#      serial, and basically every non-built-in peripheral driver.
#   2. Broadcom/Cypress WiFi firmware blobs (proprietary, Broadcom
#      redistributable) -- needed for the CYW43455 on the Pi 5 to come up
#      as wlan0.
#
# Rather than bake them in, we install a post-install helper at
# /usr/local/sbin/jonerix-pi5-restricted that shows the user the license
# URLs, asks for explicit consent, and only then downloads and installs
# the bits from their upstream sources (raspberrypi/firmware for kernel
# modules, RPi-Distro/firmware-nonfree for WiFi blobs).
#
# A /etc/motd banner + /etc/profile.d snippet point users at the script
# on first login so they're not left wondering why wlan0 is absent.


RESTRICTED_FIRMWARE_TAG = "1.20240306"  # same pin as FIRMWARE_REPO_TAG
RESTRICTED_NONFREE_TAG = "bookworm"     # RPi-Distro/firmware-nonfree branch


def write_restricted_installer(root: Path) -> None:
    """Drop /usr/local/sbin/jonerix-pi5-restricted. POSIX sh, stdlib-only
    busybox/toybox utilities + curl. Asks for license consent, then fetches
    kernel modules + WiFi firmware from upstream on success.
    """
    # /bin/sh on jonerix is mksh; we stick to POSIX features only.
    script = f"""#!/bin/sh
# jonerix-pi5-restricted -- install non-permissive Pi 5 components that
# jonerix deliberately does not ship with the base image. Prompts for
# explicit license consent and only proceeds on an unambiguous "yes".
#
# Installed by image/pi5/build-image.py. Safe to re-run: already-present
# files are skipped, and the done-marker suppresses the motd nag.

set -eu

DONE_MARKER=/var/lib/jonerix/pi5-restricted.done
FIRMWARE_TAG={RESTRICTED_FIRMWARE_TAG!r}
NONFREE_TAG={RESTRICTED_NONFREE_TAG!r}
FIRMWARE_URL="https://github.com/raspberrypi/firmware/archive/refs/tags/$FIRMWARE_TAG.tar.gz"
NONFREE_URL="https://github.com/RPi-Distro/firmware-nonfree/archive/refs/heads/$NONFREE_TAG.tar.gz"

log() {{ printf '[pi5-restricted] %s\\n' "$*"; }}
die() {{ printf '[pi5-restricted] ERROR: %s\\n' "$*" >&2; exit 1; }}

[ "$(id -u)" -eq 0 ] || die "must run as root (try: sudo $0)"

command -v curl >/dev/null 2>&1 || die "curl is required (jpkg install curl)"
command -v bsdtar >/dev/null 2>&1 || die "bsdtar is required (jpkg install bsdtar)"

cat <<EOF

========================================================================
  jonerix Pi 5 -- optional restricted components
========================================================================

jonerix's userland is permissive-only (MIT / BSD / Apache-2.0 / ISC /
etc) by policy. The following components are typically wanted on a Pi 5
but sit outside that policy, so the base image does NOT ship them:

  1. Linux kernel modules                            (GPL-2.0)
     From: https://github.com/raspberrypi/firmware
           (boot/modules/\\$KVER, tag $FIRMWARE_TAG)
     Needed for: WiFi (brcmfmac / cyw43), Bluetooth, USB serial,
                 sound, almost any non-built-in driver.
     Install size: ~150 MB into /lib/modules/\\$KVER/

  2. Broadcom / Cypress WiFi firmware blobs          (proprietary)
     From: https://github.com/RPi-Distro/firmware-nonfree
           (brcm/*, cypress/*, branch $NONFREE_TAG)
     License: Broadcom Redistributable Firmware Licence --
              https://github.com/RPi-Distro/firmware-nonfree/blob/$NONFREE_TAG/LICENCE.broadcom_bcm43xx
     Needed for: wlan0 on the CYW43455 radio shipped with Pi 5.
     Install size: ~35 MB into /lib/firmware/

Download size: ~180 MB total (cached under /var/cache/jonerix/)
Install size:  ~185 MB on /

Do you accept the Linux kernel modules GPL-2.0 license AND the Broadcom
Redistributable Firmware Licence, and want jonerix to download and
install the above components now?

  [y]  yes, install both
  [k]  kernel modules only (GPL-2.0 only)
  [w]  WiFi firmware only (Broadcom licence only)
  [n]  no, skip (default)

EOF

printf "Choice [y/k/w/N]: "
read -r ANSWER || ANSWER=n
case "$ANSWER" in
    y|Y) INSTALL_MODULES=1; INSTALL_WIFI=1 ;;
    k|K) INSTALL_MODULES=1; INSTALL_WIFI=0 ;;
    w|W) INSTALL_MODULES=0; INSTALL_WIFI=1 ;;
    *)   log "declined -- nothing installed"; exit 0 ;;
esac

mkdir -p /var/cache/jonerix /var/lib/jonerix
CACHE=/var/cache/jonerix

# --- Kernel modules -----------------------------------------------------
if [ "$INSTALL_MODULES" = 1 ]; then
    log "downloading raspberrypi/firmware $FIRMWARE_TAG for kernel modules..."
    TARBALL="$CACHE/firmware-$FIRMWARE_TAG.tar.gz"
    [ -s "$TARBALL" ] || curl -fL --retry 3 -o "$TARBALL" "$FIRMWARE_URL"

    STAGING=$(mktemp -d -p "$CACHE" modules.XXXXXX)
    bsdtar -xf "$TARBALL" -C "$STAGING" \\
        "firmware-$FIRMWARE_TAG/modules/" 2>/dev/null || \\
        bsdtar -xf "$TARBALL" -C "$STAGING" --include='*/modules/*' || \\
        die "tarball has no modules/ directory"

    MODSRC="$STAGING/firmware-$FIRMWARE_TAG/modules"
    [ -d "$MODSRC" ] || die "extract left no modules dir at $MODSRC"
    for kdir in "$MODSRC"/*; do
        kver=$(basename "$kdir")
        log "installing /lib/modules/$kver (~$(du -sh "$kdir" | cut -f1))"
        mkdir -p /lib/modules
        # Preserve existing; copy new.
        cp -a "$kdir" /lib/modules/
    done
    rm -rf "$STAGING"
    # Regenerate module dependency maps if depmod exists.
    if command -v depmod >/dev/null 2>&1; then
        for kdir in /lib/modules/*/; do
            kver=$(basename "$kdir")
            log "depmod -a $kver"
            depmod -a "$kver" || log "depmod failed for $kver (non-fatal)"
        done
    else
        log "depmod not present; modules.dep shipped in tarball will be used"
    fi
fi

# --- WiFi firmware ------------------------------------------------------
if [ "$INSTALL_WIFI" = 1 ]; then
    log "downloading RPi-Distro/firmware-nonfree $NONFREE_TAG for WiFi blobs..."
    NONTARBALL="$CACHE/firmware-nonfree-$NONFREE_TAG.tar.gz"
    [ -s "$NONTARBALL" ] || curl -fL --retry 3 -o "$NONTARBALL" "$NONFREE_URL"

    STAGING=$(mktemp -d -p "$CACHE" wifi.XXXXXX)
    bsdtar -xf "$NONTARBALL" -C "$STAGING"
    # firmware-nonfree-$branch/ layout: brcm/, cypress/, and some others.
    NONSRC=$(find "$STAGING" -maxdepth 1 -mindepth 1 -type d | head -n1)
    [ -d "$NONSRC" ] || die "firmware-nonfree tarball empty"

    mkdir -p /lib/firmware/brcm /lib/firmware/cypress
    if [ -d "$NONSRC/brcm" ]; then
        cp -a "$NONSRC/brcm"/. /lib/firmware/brcm/
    fi
    if [ -d "$NONSRC/cypress" ]; then
        cp -a "$NONSRC/cypress"/. /lib/firmware/cypress/
    fi
    # Preserve the license file alongside the blobs so it's present on-disk.
    for lic in LICENCE.broadcom_bcm43xx LICENSE LICENSE.broadcom; do
        if [ -f "$NONSRC/$lic" ]; then
            install -Dm 644 "$NONSRC/$lic" "/lib/firmware/brcm/$lic"
        fi
    done
    rm -rf "$STAGING"

    # raspi5-fixups ships the brcmfmac->cyfmac symlinks; re-run its service
    # if it's present to wire them up for the newly installed blobs.
    if [ -x /etc/init.d/pi5-wifi ]; then
        log "running pi5-wifi to apply cyfmac -> brcmfmac symlinks"
        /etc/init.d/pi5-wifi start || log "pi5-wifi start failed (non-fatal)"
    fi
fi

: > "$DONE_MARKER"
log "done. Reboot or modprobe brcmfmac to bring up wlan0."
"""
    script_path = root / "usr" / "local" / "sbin" / "jonerix-pi5-restricted"
    script_path.parent.mkdir(parents=True, exist_ok=True)
    write_file(script_path, script, mode=0o755)


def write_restricted_motd(root: Path) -> None:
    """First-boot banner pointing users at jonerix-pi5-restricted.

    Lives at /etc/motd so it shows on SSH login and on any getty. The
    helper script drops a /var/lib/jonerix/pi5-restricted.done sentinel
    when it finishes; we key the /etc/profile.d banner off that so the
    message goes away once restricted components are installed.
    """
    motd = (
        "\n"
        "  jonerix Pi 5 -- base image (permissive-only)\n"
        "\n"
        "  WiFi, Bluetooth, and loadable kernel modules are NOT preinstalled.\n"
        "  Run 'sudo jonerix-pi5-restricted' to review the licences and opt\n"
        "  into downloading them from raspberrypi.org / RPi-Distro.\n"
        "\n"
    )
    write_file(root / "etc" / "motd", motd)

    # Also emit a reminder on interactive shells until the marker exists.
    profile_d = root / "etc" / "profile.d"
    profile_d.mkdir(parents=True, exist_ok=True)
    profile_script = (
        '# Added by image/pi5/build-image.py -- nudge on login until the\n'
        '# user has run jonerix-pi5-restricted at least once.\n'
        'if [ ! -e /var/lib/jonerix/pi5-restricted.done ] && [ -t 1 ]; then\n'
        '    printf "\\n  WiFi/BT/kernel modules not installed.\\n"\n'
        '    printf "  Run: sudo jonerix-pi5-restricted\\n\\n"\n'
        'fi\n'
    )
    write_file(profile_d / "pi5-restricted-nag.sh", profile_script, mode=0o644)


def _shell_quote(s: str) -> str:
    """POSIX-safe single-quote-wrapped literal for embedding in shell."""
    return "'" + s.replace("'", "'\\''") + "'"


def write_boot_config(boot_mnt: Path) -> None:
    """config.txt with Pi 5 essentials."""
    config_txt = (
        "# /boot/config.txt -- jonerix Pi 5 image\n"
        "# Generated by image/pi5/build-image.py\n"
        "\n"
        "# 64-bit kernel is mandatory for the aarch64 userland.\n"
        "arm_64bit=1\n"
        "\n"
        "# Pi 5 kernel image (BCM2712). The EEPROM bootloader looks for this\n"
        "# filename literally; do not rename without also updating start4.elf.\n"
        "kernel=kernel_2712.img\n"
        "\n"
        "# Serial console for headless bring-up.\n"
        "enable_uart=1\n"
        "\n"
        "# Minimal GPU split; jonerix is headless-server by default.\n"
        "gpu_mem=16\n"
        "\n"
        "# No rainbow splash.\n"
        "disable_splash=1\n"
        "\n"
        "# Onboard audio off (noisy and unused on a server image).\n"
        "dtparam=audio=off\n"
        "\n"
        "# Use 64-bit PL011 UART at /dev/ttyAMA0. Pi 5 has the real UART on\n"
        "# GPIO14/15; no need for the miniuart juggle that Pi 3 required.\n"
        "[pi5]\n"
        "dtoverlay=disable-bt\n"
    )
    write_file(boot_mnt / "config.txt", config_txt)


def write_boot_cmdline(boot_mnt: Path, root_partuuid: str) -> None:
    """cmdline.txt: a single line, no trailing newline weirdness.

    root=PARTUUID=... keeps the image SD/USB portable. init=/bin/openrc-init
    matches the rest of jonerix (see image/mkimage.sh).
    """
    cmdline = (
        f"root=PARTUUID={root_partuuid} rootfstype=ext4 rootwait rw "
        "init=/bin/openrc-init "
        "console=serial0,115200 console=tty1 quiet\n"
    )
    write_file(boot_mnt / "cmdline.txt", cmdline)


# Services wired into runlevels when their init scripts are present. Kept in
# step with jonerix-raspi5-fixups' post_install and install/pi5-install.sh.
BOOT_SERVICES = (
    "boot-trace",
    "dhcpcd",
    "disable-eee",
    "fan-control",
    "hostname",
    "hwclock",
    "localmount",
    "loopback",
    "netfilter-nft-modules",
    "pi5-cold-reboot",
    "pi5-hwmon",
    "pi5-wifi",
    "root",
    "sysctl",
)
DEFAULT_SERVICES = (
    "disable-eee-late",
    "ntp-bootstrap",
    "ntpd",
    "pi5-heartbeat",
    "shadow-login",
    "snooze-crond",
    "syslogd",
    "wpa_supplicant_wlan0",
)
# dropbear's OpenRC service. The dropbear package names it sshd; older
# builds that call it dropbear are accepted too. First one present wins.
SSH_SERVICES = ("sshd", "dropbear")


def ssh_service(root: Path) -> Optional[str]:
    for svc in SSH_SERVICES:
        if (root / "etc" / "init.d" / svc).is_file():
            return svc
    return None


def enable_default_services(root: Path) -> None:
    """Wire runlevels to match jonerix-tormenta's core Pi startup, plus the
    SSH daemon (the README promises dropbear on port 22).

    Host-specific apps such as Tailscale and syslog forwarding destinations
    are deliberately left out. Only enables services whose init scripts are
    present.
    """
    for svc in ("devfs", "modules"):
        disable_openrc_service(root, svc, "boot")
    for svc in ("dhcpcd", "local"):
        disable_openrc_service(root, svc, "default")

    for svc in BOOT_SERVICES:
        if (root / "etc" / "init.d" / svc).exists():
            enable_openrc_service(root, svc, runlevel="boot")

    for svc in DEFAULT_SERVICES:
        if (root / "etc" / "init.d" / svc).exists():
            enable_openrc_service(root, svc, runlevel="default")

    ssh = ssh_service(root)
    if ssh:
        enable_openrc_service(root, ssh, runlevel="default")

    if (root / "etc" / "init.d" / "reboot-trace-shutdown").exists():
        enable_openrc_service(root, "reboot-trace-shutdown", runlevel="shutdown")


def finalize_account_perms(root: Path) -> None:
    """shadow/gshadow hold password hashes: owner-only, whatever a package
    hook or seeding left behind (tormenta ended up with a 0664 gshadow)."""
    for name in ("shadow", "shadow-", "gshadow", "gshadow-"):
        f = root / "etc" / name
        if f.is_file() and not f.is_symlink():
            f.chmod(0o600)


# ----------------------------------------------------------------------------
# Output compression + checksums
# ----------------------------------------------------------------------------


def zstd_compress(src: Path, dst: Path, level: int = 19) -> None:
    log(f"compressing {src} -> {dst} (zstd -{level})")
    # -f: overwrite, --long=27 for better ratios on large sparse files.
    run([
        "zstd", "-f", f"-{level}", "--long=27",
        "-o", str(dst), str(src),
    ])


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fp:
        for chunk in iter(lambda: fp.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def write_sha256sums(paths: list[Path], out: Path) -> None:
    lines = []
    for p in paths:
        lines.append(f"{sha256_file(p)}  {p.name}\n")
    out.write_text("".join(lines))
    log(f"wrote {out}")


# ----------------------------------------------------------------------------
# Main build
# ----------------------------------------------------------------------------


def resolve_packages(extra: str, no_defaults: bool) -> list[str]:
    """--packages is additive: DEFAULT_PACKAGES (unless --no-default-packages)
    + the user's list + MANDATORY_PACKAGES, de-duplicated, order kept."""
    user = [p.strip() for p in (extra or "").split(",") if p.strip()]
    base = [] if no_defaults else list(DEFAULT_PACKAGES)
    return list(dict.fromkeys(base + user + MANDATORY_PACKAGES))


def print_plan(args: argparse.Namespace, packages: list[str]) -> None:
    late = [p for p in packages if p in LATE_PACKAGES]
    print(f"release tag:      {args.release_tag}")
    print(f"packages ({len(packages)}):   {' '.join(p for p in packages if p not in late)}")
    print(f"late (--force):   {' '.join(late) or '-'}")
    print(f"seeded accounts:  {' '.join('/etc/' + n for n, _ in BASE_ACCOUNT_FILES)}"
          f" (from config/defaults/etc, only if absent)")
    print(f"boot runlevel:    {' '.join(BOOT_SERVICES)}")
    print(f"default runlevel: {' '.join(DEFAULT_SERVICES)} + {'|'.join(SSH_SERVICES)}")
    print("fstab:            UUID= for / (ext4) and /boot (vfat); cmdline root=PARTUUID=")


def build(args: argparse.Namespace) -> int:
    if args.arch != "aarch64":
        die(f"only --arch aarch64 is supported (got {args.arch})")

    packages = resolve_packages(args.packages, args.no_default_packages)
    if args.dry_run:
        print_plan(args, packages)
        return 0

    require_root()
    require_cmd(
        "sfdisk", "mkfs.vfat", "mkfs.ext4", "mount", "umount",
        "losetup", "truncate", "zstd", "bsdtar",
    )

    out_img = Path(args.output).resolve()
    out_img.parent.mkdir(parents=True, exist_ok=True)

    size_bytes = parse_size(args.size)

    # Stage 1: allocate + partition the raw image.
    allocate_sparse(out_img, size_bytes)
    partition_mbr(out_img, args.boot_mb)

    # Stage 2: attach loop, format, capture PARTUUIDs.
    loop = losetup_attach(out_img)
    try:
        boot_part = f"{loop}p1"
        root_part = f"{loop}p2"
        format_boot(boot_part)
        format_root(root_part)
        # Compute PARTUUIDs from the image's MBR directly — works
        # identically whether the loop-device pipeline went through
        # the partscan path or the per-partition-offset fallback path
        # (the latter doesn't let blkid see a partition-table context).
        root_partuuid = read_mbr_partuuid(out_img, 2)
        log(f"root PARTUUID: {root_partuuid} (cmdline.txt)")
        # Filesystem UUIDs for fstab, read from the fresh superblocks.
        boot_uuid = read_fs_uuid(boot_part, "vfat")
        root_uuid = read_fs_uuid(root_part, "ext4")
        log(f"boot UUID: {boot_uuid}")
        log(f"root UUID: {root_uuid}")

        # Stage 3: populate rootfs via jpkg, then boot/ via firmware tarball.
        mnt_root = Path(tempfile.mkdtemp(prefix="pi5-root-"))
        mnt_boot = Path(tempfile.mkdtemp(prefix="pi5-boot-"))
        try:
            with mount(root_part, mnt_root), mount(boot_part, mnt_boot):
                # jpkg first -- it creates /etc, /lib, etc.
                jpkg_install(mnt_root, packages, args.release_tag)
                enforce_pi5_boot_defaults(mnt_root)

                # CA trust store for TLS-using daemons (tailscale,
                # curl, ntpd) comes from the ca-certificates package.
                check_ca_bundle(mnt_root, packages)

                # Pi 5 firmware/kernel. CI passes --firmware-cache so
                # Raspi Imager artifacts are self-contained; local
                # permissive-only builds can omit both firmware options
                # and complete the boot partition later with:
                #   pi5-install.sh --firmware-only -d /dev/sdX
                if args.firmware_dir:
                    copy_local_firmware(Path(args.firmware_dir), mnt_boot)
                    log("firmware: included from --firmware-dir (override)")
                    require_boot_firmware(mnt_boot)
                elif args.firmware_cache:
                    firmware_cache = Path(args.firmware_cache)
                    fetch_firmware(firmware_cache)
                    extract_firmware_to_boot(firmware_cache, mnt_boot)
                    log("firmware: included from --firmware-cache")
                    require_boot_firmware(mnt_boot)
                else:
                    log("firmware: NOT included (run pi5-install.sh "
                        "--firmware-only after dd'ing this image)")
                    # Drop a marker in /boot so the user gets a clear
                    # error message at first boot if they forget to
                    # complete the install.
                    (mnt_boot / "FIRMWARE_MISSING").write_text(
                        "This jonerix-pi5.img was built without the\n"
                        "raspberrypi/firmware payload. To complete the\n"
                        "install:\n"
                        "\n"
                        "  sudo pi5-install.sh --firmware-only -d /dev/sdX\n"
                        "\n"
                        "(or `--firmware-dir LOCAL` at build time if you\n"
                        "want a self-contained image).\n"
                    )

                # config.txt + cmdline.txt in the boot partition.
                write_boot_config(mnt_boot)
                write_boot_cmdline(mnt_boot, root_partuuid)

                # /etc/fstab, /etc/hostname, /etc/hosts in the rootfs.
                write_fstab(mnt_root, boot_uuid, root_uuid)
                write_hostname(mnt_root, args.hostname)

                if args.ssh_key:
                    write_ssh_key(mnt_root, args.ssh_key)

                # Restricted-firmware opt-in path: drop the helper + the
                # motd/login nag. Nothing is fetched at build time; the
                # user runs jonerix-pi5-restricted after first boot and
                # explicitly accepts each license before any GPL kernel
                # module or Broadcom blob touches the filesystem.
                write_restricted_installer(mnt_root)
                write_restricted_motd(mnt_root)

                enable_default_services(mnt_root)
                finalize_account_perms(mnt_root)
                validate_pi5_boot_defaults(mnt_root, packages)

                # Make sure /boot exists on rootfs for the fstab mount point.
                (mnt_root / "boot").mkdir(exist_ok=True)

                # Sync before unmount -- avoids sparse/hole truncation games.
                run(["sync"])
        finally:
            shutil.rmtree(mnt_root, ignore_errors=True)
            shutil.rmtree(mnt_boot, ignore_errors=True)
    finally:
        losetup_detach(loop)

    # Stage 4: compress + checksum.
    zst_path = out_img.with_suffix(out_img.suffix + ".zst")
    zstd_compress(out_img, zst_path)

    sums_path = out_img.parent / "SHA256SUMS"
    write_sha256sums([out_img, zst_path], sums_path)

    log("done:")
    log(f"  {out_img}")
    log(f"  {zst_path}")
    log(f"  {sums_path}")
    return 0


# ----------------------------------------------------------------------------
# CLI
# ----------------------------------------------------------------------------


def parse_args(argv: list[str]) -> argparse.Namespace:
    p = argparse.ArgumentParser(
        prog="build-image.py",
        description="Build a bootable jonerix Raspberry Pi 5 disk image.",
    )
    p.add_argument("--output", help="Output .img path (required unless --dry-run)")
    p.add_argument("--size", default=DEFAULT_SIZE,
                   help=f"Total image size (default {DEFAULT_SIZE}). Accepts K/M/G/T suffixes.")
    p.add_argument("--boot-mb", type=int, default=DEFAULT_BOOT_MB,
                   help=f"Size of FAT32 /boot partition in MiB (default {DEFAULT_BOOT_MB})")
    p.add_argument("--hostname", default=DEFAULT_HOSTNAME)
    p.add_argument("--packages", default="",
                   help="Comma-separated extra packages, added to the defaults. "
                        f"Defaults: {','.join(DEFAULT_PACKAGES)}. "
                        f"Always installed: {','.join(MANDATORY_PACKAGES)}.")
    p.add_argument("--no-default-packages", action="store_true",
                   help="Start from an empty package set: install only --packages "
                        "plus the mandatory packages.")
    p.add_argument("--dry-run", action="store_true",
                   help="Print the resolved package set, runlevels and fstab "
                        "scheme, then exit (no root needed).")
    p.add_argument("--arch", default=DEFAULT_ARCH,
                   help="Only 'aarch64' is supported right now")
    p.add_argument("--ssh-key", default=None,
                   help="Public SSH key to drop into /root/.ssh/authorized_keys")
    p.add_argument("--firmware-dir", default=None,
                   help="Local directory to copy firmware from (skips download). "
                        "Must contain kernel_2712.img and the bcm2712 DTB.")
    p.add_argument("--firmware-cache", default=None,
                   help="Path to cache/download the raspberrypi/firmware "
                        "tarball and include Pi 5 boot firmware in the image.")
    p.add_argument("--release-tag", default=DEFAULT_RELEASE_TAG,
                   help=(
                       "GitHub release tag whose pinned package set to install "
                       "from. Default is computed from the source tree's VERSION_ID "
                       f"(currently {DEFAULT_RELEASE_TAG!r}). Pass 'packages' to "
                       "build against the rolling mirror, or 'v1.1.5' / etc. to "
                       "build a previous release's image. The booted Pi is always "
                       "left pointing at the rolling mirror — pinning is install-"
                       "time only, for reproducibility."
                   ))
    args = p.parse_args(argv)
    if not args.dry_run and not args.output:
        p.error("--output is required")
    return args


def main() -> int:
    args = parse_args(sys.argv[1:])
    try:
        return build(args)
    except subprocess.CalledProcessError as e:
        die(f"command failed: {e}")
        return 1
    except KeyboardInterrupt:
        log("interrupted")
        return 130


if __name__ == "__main__":
    sys.exit(main())
