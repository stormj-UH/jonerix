#!/bin/sh
# pi5-install.sh — install jonerix onto a Raspberry Pi 5 SD / USB / NVMe
#
# Meant to be run from another jonerix host (or any POSIX box with
# `curl`, `tar`, `mount`, `jpkg`). Pulls firmware + kernel from the
# upstream raspberrypi/firmware repo, lays down the jonerix userland
# from jpkg, and applies every current jonerix-raspi5-fixups setting.
#
# Usage:
#   pi5-install.sh [-y] [-d /dev/sdX] [--packages LIST] [--no-default-packages]
#
#   -y / --yes           Skip all interactive prompts (assume yes).
#   -d / --device PATH   Target block device. If omitted, prompts
#                        interactively from a list of removable disks.
#   --no-firmware        Don't redownload firmware / kernel (reuse
#                        whatever's already on the target's boot
#                        partition).
#   --no-userland        Don't install the jonerix userland; stop
#                        after the boot partition is populated.
#   --firmware-only      For users who dd'd a CI jonerix-pi5.img to
#                        a USB and need the (deliberately omitted)
#                        raspberrypi/firmware kernel + Broadcom blobs.
#                        Skips partition / format / userland install,
#                        and only downloads + extracts firmware to
#                        the existing FAT32 boot partition.
#   --packages LIST      Extra packages (comma- or space-separated),
#                        added to the default set.
#   --no-default-packages
#                        Install only --packages plus the mandatory
#                        jonerix-raspi5-fixups.
#   --branch NAME        Git branch of jonerix repo to pull recipes
#                        and helpers from. Default: main.
#   --release-tag TAG    GitHub release tag whose pinned package set
#                        to install from (e.g. v1.1.7). Default is
#                        VERSION_ID from the BRANCH's os-release.
#                        Pass 'packages' for the rolling mirror.
#                        The booted Pi is left pointing at rolling
#                        regardless — pinning is install-time only.
#
# What it does, in order:
#   1. Pick a target device (interactive or -d).
#   2. Make sure the two partitions it expects exist and are
#      formatted (p1 vfat, p2 ext4). Creates them only if tools are
#      available — bails otherwise so you can pre-partition by hand.
#   3. Ask before downloading the raspberrypi/firmware tarball from
#      github.com/raspberrypi/firmware. Extracts /boot payload to
#      partition 1 (Pi 5 kernel = kernel_2712.img, dtb =
#      bcm2712-rpi-5-b.dtb, start/fixup blobs, cmdline.txt template,
#      config.txt template).
#   4. Ask before installing the jonerix userland. Uses `jpkg -r
#      TARGET install` for a curated minimal-boot package set, then
#      installs jonerix-raspi5-fixups to apply cmdline / config /
#      hdmi / wake-on-power / wifi fixups to the target.
#   5. Rewrites cmdline.txt and config.txt on the target boot
#      partition with jonerix defaults (reboot=c, root PARTUUID,
#      hdmi_force_hotplug), and /etc/fstab with filesystem UUIDs.
#   6. Unmounts cleanly, verifies boot-critical paths, prints a
#      summary.
#
# POSIX shell only — tested on /bin/dash, /bin/mksh, /bin/ash. Avoids
# arrays, [[ ]], `local`, process substitution, and `set -o pipefail`.
# Part of jonerix — MIT License.

set -eu

# ── Defaults ─────────────────────────────────────────────────────────
BRANCH="${BRANCH:-main}"
GH_RAW="https://raw.githubusercontent.com/stormj-UH/jonerix/${BRANCH}"
FIRMWARE_URL="https://github.com/raspberrypi/firmware/archive/refs/heads/stable.tar.gz"
# Default release tag the install pins to. Resolved at runtime from
# the BRANCH's config/defaults/etc/os-release (curl'd) so a plain
# `pi5-install.sh -d /dev/sdX` lays down the same pinned package set
# the matching CI image would. Override with --release-tag if you want
# a different release or 'packages' (rolling).
RELEASE_TAG="${RELEASE_TAG:-}"
ASSUME_YES=0
TARGET=""
DO_FIRMWARE=1
DO_USERLAND=1
FIRMWARE_ONLY=0     # --firmware-only: skip partition/format/userland,
                    # just download + lay down raspberrypi firmware
                    # into the existing vfat boot partition. For users
                    # who dd'd a CI jonerix-pi5.img and need to fill
                    # in the (deliberately omitted) Broadcom blobs.

# Minimal package set for a bootable headless Pi 5. Anything else is
# additive — you can `jpkg -r /mnt/usb-root add <pkg>` after boot.
# `reforger` — MIT clean-room mkfs.ext4 / mkfs.vfat / e2fsck / fsck.vfat
# / dumpe2fs / tune2fs / resize2fs / debugfs / blkid / chattr / lsattr /
# e2image / e2label / e2freefrag / e4defrag / filefrag / findfs /
# logsave / mklost+found. Pulled in by default so every Pi 5 image
# can format, check, and inspect its own filesystems without needing
# the GPL e2fsprogs + dosfstools stack.
DEFAULT_PACKAGES="musl toybox mksh openrc dhcpcd openresolv ifupdown-ng dropbear bsdtar openntpd jonerix-ntp-http-bootstrap sudo python3 reforger raspi-config shadow jonerix-raspi5-fixups jonerix-netutils zsh gitredoxide ripgrep pico fastfetch ca-certificates"
MANDATORY_PACKAGES="jonerix-raspi5-fixups jpkg"
# Installed last with --force so their files and `replaces` ownership land
# after the main transaction (ca-certificates owns /etc/ssl/cert.pem).
# This only orders packages already selected above: ca-certificates is in
# DEFAULT_PACKAGES too (since 1.2.4e), or curl, which reads only
# /etc/ssl/certs/ca-certificates.crt, would have no CA bundle.
LATE_PACKAGES="ca-certificates"
EXTRA_PACKAGES=""
NO_DEFAULT_PACKAGES=0
# Kept identical to image/pi5/build-image.py's DEFAULT_PACKAGES so a
# Pi installed by hand via this script lands at the same package set
# as a CI-built jonerix-pi5.img. Beyond the minimal boot core (musl,
# toybox, mksh, openrc, dhcpcd, dropbear, ifupdown-ng, bsdtar,
# openntpd, sudo, python3, reforger, raspi-config), the list adds:
#   openresolv  — resolvconf(8), so dhcpcd and tailscaled share /etc/resolv.conf
#   shadow      — proper /bin/login + shadow-getty on tty1
#   jonerix-netutils  — u-root ip(8) (toybox ip can't enumerate TUN devs)
#   zsh, gitredoxide, ripgrep, pico, fastfetch — interactive niceties
#   ca-certificates — package-owned Mozilla CA bundle (no ad-hoc download)
# jonerix-raspi5-fixups is mandatory regardless of this list (Pi 5
# hardware bring-up — EEE, fan, modprobe-shim, cold-reboot).

# ── RTC battery pre-check: jonerix-ntp-http-bootstrap is default ─────
# The Pi 5 carries an RTC whose SRAM keeps wall clock across power
# cuts IF a coin cell is wired to J5. Cells dead or absent →
# the kernel clock boots at UNIX epoch and openntpd refuses to
# step time by more than a few seconds, so ntp won't converge
# without a prior HTTP-date bootstrap. That bootstrap lives in
# the split-out package jonerix-ntp-http-bootstrap. It is now in
# the default image set; it no-ops when hwclock already made time sane.
#
# Thresholds match bin/pi5-rtc-battery-check in raspi5-fixups:
#   ≥ 2.400 V → cell healthy (ML2032 rechargeable sweet spot);
#               HTTP bootstrap not needed
#   <  2.400 V or absent → HTTP bootstrap is worth the disk space
#
# Unit note: /sys/class/rtc/rtc0/battery_voltage reports microvolts
# (raspberrypi/linux drivers/rtc/rtc-rpi.c — battery_voltage_show
# reads RTC_BBAT_VOLTS via the videocore mailbox in µV). A healthy
# 3.07 V cell reads 3070082 µV. The earlier version of this check
# compared the raw µV value against 2400 ("millivolts") and treated
# every populated healthy cell as "missing/weak" — the correct
# threshold in these units is 2_400_000 µV.
_needs_http_time_bootstrap() {
    # Only relevant when running live on a Pi 5. If we're not on
    # a Pi (e.g. developer laptop), err on the side of inclusion
    # since the target hardware is unknown.
    if ! grep -q "Raspberry Pi 5" /proc/device-tree/model 2>/dev/null; then
        return 0
    fi
    _bv=$(cat /sys/class/rtc/rtc0/battery_voltage 2>/dev/null | tr -d ' \t\r\n')
    # Non-numeric / empty → no readable ADC → treat as no battery.
    if [ -z "$_bv" ] || ! [ "$_bv" -eq "$_bv" ] 2>/dev/null; then
        return 0
    fi
    [ "$_bv" -ge 2400000 ] && return 1  # ≥ 2.4 V → healthy → skip
    return 0                            # missing/weak → include
}
if _needs_http_time_bootstrap; then
    case " $DEFAULT_PACKAGES " in
        *" jonerix-ntp-http-bootstrap "*) ;;
        *) DEFAULT_PACKAGES="$DEFAULT_PACKAGES jonerix-ntp-http-bootstrap" ;;
    esac
fi

# ── Logging helpers ─────────────────────────────────────────────────
msg()  { printf '==> %s\n' "$*"; }
warn() { printf '!!  %s\n' "$*" >&2; }
die()  { printf 'error: %s\n' "$*" >&2; exit 1; }
ask()  {
    # ask "question" [default-y|default-n] → echoes y or n
    _q="$1"; _d="${2:-y}"
    if [ "$ASSUME_YES" = 1 ]; then
        # --yes means "assume yes to everything" — always answer y,
        # even to prompts whose default was n.
        echo y
        return 0
    fi
    printf '%s ' "$_q" >&2
    case "$_d" in
        y) printf '[Y/n] ' >&2 ;;
        n) printf '[y/N] ' >&2 ;;
    esac
    read _ans || _ans=""
    [ -z "$_ans" ] && _ans="$_d"
    case "$_ans" in
        y|Y|yes|YES) echo y ;;
        *) echo n ;;
    esac
}

# ── Arg parsing ─────────────────────────────────────────────────────
while [ $# -gt 0 ]; do
    case "$1" in
        -y|--yes) ASSUME_YES=1 ;;
        -d|--device) TARGET="${2:-}"; shift ;;
        --no-firmware) DO_FIRMWARE=0 ;;
        --no-userland) DO_USERLAND=0 ;;
        --firmware-only)
            # Used after dd'ing a CI jonerix-pi5.img to a USB drive:
            # the rootfs + jonerix boot config are already in place;
            # we just need to download the raspberrypi/firmware
            # tarball and lay kernel_2712.img / DTBs / start4.elf /
            # fixup4.dat into the existing vfat boot partition. No
            # partitioning, no formatting, no userland install.
            FIRMWARE_ONLY=1
            DO_FIRMWARE=1
            DO_USERLAND=0
            ;;
        --branch) BRANCH="${2:-main}"; GH_RAW="https://raw.githubusercontent.com/stormj-UH/jonerix/${BRANCH}"; shift ;;
        --release-tag) RELEASE_TAG="${2:-}"; shift ;;
        --packages) EXTRA_PACKAGES="$EXTRA_PACKAGES $(printf '%s' "${2:-}" | tr ',' ' ')"; shift ;;
        --no-default-packages) NO_DEFAULT_PACKAGES=1 ;;
        -h|--help) sed -n '2,39p' "$0"; exit 0 ;;
        *) die "unknown arg: $1" ;;
    esac
    shift
done

# Resolve the package list: defaults (unless --no-default-packages) +
# --packages + mandatory, de-duplicated in order.
if [ "$NO_DEFAULT_PACKAGES" = 1 ]; then
    _pkgs_in="$EXTRA_PACKAGES $MANDATORY_PACKAGES"
else
    _pkgs_in="$DEFAULT_PACKAGES $EXTRA_PACKAGES $MANDATORY_PACKAGES"
fi
INSTALL_PACKAGES=""
INSTALL_LATE=""
for _p in $_pkgs_in; do
    case " $INSTALL_PACKAGES $INSTALL_LATE " in *" $_p "*) continue ;; esac
    case " $LATE_PACKAGES " in
        *" $_p "*) INSTALL_LATE="$INSTALL_LATE $_p" ;;
        *) INSTALL_PACKAGES="$INSTALL_PACKAGES $_p" ;;
    esac
done

# Resolve --release-tag: if unset, pull config/defaults/etc/os-release
# from the current BRANCH and use VERSION_ID. This makes the install
# automatically track the source tree's declared version. Pass
# --release-tag packages to use the rolling mirror instead.
if [ -z "$RELEASE_TAG" ]; then
    _osr=$(curl -fsSL "${GH_RAW}/config/defaults/etc/os-release" 2>/dev/null \
        | awk -F= '/^VERSION_ID=/ { gsub(/"/,"",$2); print $2 }')
    if [ -n "$_osr" ]; then
        RELEASE_TAG="v${_osr}"
    else
        RELEASE_TAG="packages"  # rolling fallback if the os-release fetch fails
    fi
fi
RELEASE_BASE_URL="https://github.com/stormj-UH/jonerix/releases/download"
ROLLING_TAG="packages"

# ── Root check ──────────────────────────────────────────────────────
if [ "$(id -u)" -ne 0 ]; then
    die "must be run as root (re-run under sudo)"
fi

# ── Tool check ──────────────────────────────────────────────────────
for t in mount umount curl; do
    command -v "$t" >/dev/null 2>&1 || die "missing required tool: $t"
done
# Prefer bsdtar — toybox's tar doesn't handle long-name pax headers
# cleanly, and some jonerix hosts ship a /bin/tar wrapper that was
# written with un-interpreted printf \n (literal 4-char sequence,
# unrunnable). bsdtar has no such quirks.
if command -v bsdtar >/dev/null 2>&1; then
    TAR=bsdtar
elif command -v tar >/dev/null 2>&1; then
    TAR=tar
else
    die "missing required tool: tar (or bsdtar)"
fi
HAVE_MKFS_EXT4=0; HAVE_MKFS_VFAT=0
command -v mkfs.ext4 >/dev/null 2>&1 && HAVE_MKFS_EXT4=1
command -v mkfs.vfat >/dev/null 2>&1 && HAVE_MKFS_VFAT=1

# ── Target device selection ─────────────────────────────────────────
list_candidates() {
    # Emit one "size name" per line for removable block devices. Avoids
    # lsblk (not always present) by walking /sys/block.
    for _bd in /sys/block/*/; do
        _n=$(basename "$_bd")
        # Skip loop, ram, zram, mmc internal (we don't overwrite the
        # running root; allow mmcblkN only when explicitly asked).
        case "$_n" in
            loop*|ram*|zram*|mmcblk*) continue ;;
        esac
        _rem=$(cat "${_bd}removable" 2>/dev/null || echo 0)
        [ "$_rem" = 1 ] || continue
        _sz=$(cat "${_bd}size" 2>/dev/null || echo 0)
        _sz_gb=$(( _sz * 512 / 1024 / 1024 / 1024 ))
        printf '%s\t%sGiB\n' "/dev/$_n" "$_sz_gb"
    done
}

if [ -z "$TARGET" ]; then
    msg "Scanning for removable block devices"
    _cands=$(list_candidates)
    if [ -z "$_cands" ]; then
        die "no removable block devices found. Use -d /dev/sdX to override."
    fi
    echo "$_cands" | awk '{ printf "  [%d] %s (%s)\n", NR, $1, $2 }' >&2
    if [ "$ASSUME_YES" = 1 ]; then
        TARGET=$(echo "$_cands" | head -n 1 | awk '{print $1}')
        msg "auto-selected $TARGET (--yes)"
    else
        printf 'Pick [1]: ' >&2
        read _pick || _pick=1
        [ -z "$_pick" ] && _pick=1
        TARGET=$(echo "$_cands" | awk -v n="$_pick" 'NR==n {print $1}')
    fi
fi
[ -b "$TARGET" ] || die "not a block device: $TARGET"

# Guard: never overwrite the device holding /.
_root_dev=$(awk '$2=="/" {print $1}' /proc/mounts)
case "$_root_dev" in
    "$TARGET"|"${TARGET}"[0-9]*) die "refusing to install over running root ($_root_dev)" ;;
esac

msg "Target device: $TARGET"
if [ "$FIRMWARE_ONLY" = 1 ]; then
    msg "--firmware-only: existing data on $TARGET will be preserved."
else
    msg "Everything on $TARGET will be overwritten."
fi
if [ "$(ask 'Proceed?' n)" != y ]; then
    die "aborted"
fi

# ── Partitioning / formatting ───────────────────────────────────────
# /dev/sda -> /dev/sda1; /dev/nvme0n1 and /dev/mmcblk0 -> ...p1.
case "$TARGET" in
    *[0-9]) P1="${TARGET}p1"; P2="${TARGET}p2" ;;
    *)      P1="${TARGET}1";  P2="${TARGET}2" ;;
esac
if [ ! -b "$P1" ] || [ ! -b "$P2" ]; then
    die "$TARGET lacks p1/p2. Pre-partition with \`sfdisk\` or install \
util-linux + dosfstools + e2fsprogs on this host and re-run so we can \
create them automatically."
fi

# Filesystem sanity. Don't auto-mkfs unless tools exist AND the user
# confirms. blkid is the preferred probe, but on jonerix blkid is
# whatever reforger ships — currently ext-only and reports "unrecognized
# filesystem" on FAT partitions. Always cross-check with magic bytes
# so reforger's blkid doesn't cause a false-negative FAT32 detection.
_have_fat32=0; _have_ext4=0
if command -v blkid >/dev/null 2>&1; then
    case "$(blkid -s TYPE -o value "$P1" 2>/dev/null)" in
        vfat|fat12|fat16|fat32|msdos) _have_fat32=1 ;;
    esac
    case "$(blkid -s TYPE -o value "$P2" 2>/dev/null)" in
        ext2|ext3|ext4) _have_ext4=1 ;;
    esac
fi
# Magic-byte fallback — FAT signature "FAT3" at offset 82 (FAT32)
# or "FAT1" at offset 54 (FAT12/16); ext* magic 0xEF53 at sb
# offset 0x438 = byte 1080 from partition start.
if [ "$_have_fat32" = 0 ]; then
    _fat_sig32=$(dd if="$P1" bs=1 skip=82 count=5 2>/dev/null)
    _fat_sig16=$(dd if="$P1" bs=1 skip=54 count=5 2>/dev/null)
    case "$_fat_sig32$_fat_sig16" in
        *FAT3*|*FAT1*) _have_fat32=1 ;;
    esac
fi
if [ "$_have_ext4" = 0 ]; then
    _magic=$(dd if="$P2" bs=1 skip=1080 count=2 2>/dev/null | od -An -tx1 | tr -d ' \n')
    [ "$_magic" = "53ef" ] && _have_ext4=1
fi

if [ "$_have_fat32" = 0 ]; then
    if [ "$HAVE_MKFS_VFAT" = 1 ]; then
        if [ "$(ask "Format $P1 as FAT32?" y)" = y ]; then
            mkfs.vfat -F 32 -n BOOT "$P1" >/dev/null
        else die "aborted: $P1 not FAT32"; fi
    else
        die "$P1 is not FAT32 and mkfs.vfat is unavailable. Pre-format it."
    fi
fi
if [ "$_have_ext4" = 0 ]; then
    if [ "$HAVE_MKFS_EXT4" = 1 ]; then
        if [ "$(ask "Format $P2 as ext4?" y)" = y ]; then
            mkfs.ext4 -F -L jonerix "$P2" >/dev/null
        else die "aborted: $P2 not ext4"; fi
    else
        die "$P2 is not ext4 and mkfs.ext4 is unavailable. Pre-format it."
    fi
fi

# ── Base account files ──────────────────────────────────────────────
# Copied into the target's /etc only when absent. Source order: a jonerix
# checkout next to this script, then the BRANCH on GitHub, then a minimal
# built-in root/nobody set.
_seed_one() {
    _name=$1
    _mode=$2
    _dst="$ROOT_MNT/etc/$_name"
    [ -e "$_dst" ] && return 0
    _here=$(dirname "$0")
    if [ -f "$_here/../config/defaults/etc/$_name" ]; then
        cp "$_here/../config/defaults/etc/$_name" "$_dst"
    elif curl -fsSL -o "$_dst.tmp" "${GH_RAW}/config/defaults/etc/$_name" 2>/dev/null; then
        mv -f "$_dst.tmp" "$_dst"
    else
        rm -f "$_dst.tmp"
        case "$_name" in
            passwd) printf '%s\n' 'root:x:0:0:root:/root:/bin/sh' \
                        'nobody:x:65534:65534:nobody:/nonexistent:/bin/false' > "$_dst" ;;
            group)  printf '%s\n' 'root:x:0:root' 'tty:x:5:' 'wheel:x:10:' \
                        'nobody:x:65534:' > "$_dst" ;;
            shadow) printf '%s\n' 'root:!:19808:0:99999:7:::' \
                        'nobody:!:19808:0:99999:7:::' > "$_dst" ;;
            shells) printf '%s\n' /bin/sh /bin/mksh > "$_dst" ;;
        esac
        warn "could not fetch config/defaults/etc/$_name; wrote a minimal one"
    fi
    chmod "$_mode" "$_dst"
}
# Match the release metadata to the package set before running package hooks.
_seed_release() {
    _rel=config/defaults/etc/os-release
    _local=$(dirname "$0")/../$_rel
    _url="$GH_RAW/$_rel"
    _expected=
    if [ "$RELEASE_TAG" != packages ]; then
        printf '%s\n' "$RELEASE_TAG" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+[a-z]?$' || die "invalid release tag"
        _expected="VERSION_ID=${RELEASE_TAG#v}"
        _url="https://raw.githubusercontent.com/stormj-UH/jonerix/$RELEASE_TAG/$_rel"
    fi
    if [ -f "$_local" ] && { [ -z "$_expected" ] || grep -Fxq "$_expected" "$_local"; }; then
        cp "$_local" "$WORK/os-release"
    else
        curl -fsSL -o "$WORK/os-release" "$_url" || die "cannot fetch os-release for $RELEASE_TAG"
    fi
    grep -Fxq ID=jonerix "$WORK/os-release" || die "invalid OS identity"
    grep -Eq '^VERSION_ID=[0-9]+\.[0-9]+\.[0-9]+[a-z]?$' "$WORK/os-release" || die "invalid OS version"
    if [ -n "$_expected" ]; then
        grep -Fxq "$_expected" "$WORK/os-release" || die "OS version does not match $RELEASE_TAG"
    fi
    cp "$WORK/os-release" "$ROOT_MNT/etc/os-release.new"
    chmod 644 "$ROOT_MNT/etc/os-release.new"
    mv -f "$ROOT_MNT/etc/os-release.new" "$ROOT_MNT/etc/os-release"
}

_seed_accounts() {
    mkdir -p "$ROOT_MNT/etc"
    _seed_one passwd 644
    _seed_one group 644
    _seed_one shadow 600
    _seed_one shells 644
}

# ── Mount targets ───────────────────────────────────────────────────
WORK=$(mktemp -d /tmp/jonerix-pi5-install.XXXXXX)
BOOT_MNT="$WORK/boot"
ROOT_MNT="$WORK/root"
mkdir -p "$BOOT_MNT" "$ROOT_MNT"

_cleanup() {
    umount "$BOOT_MNT" 2>/dev/null || true
    umount "$ROOT_MNT" 2>/dev/null || true
    rmdir "$BOOT_MNT" "$ROOT_MNT" 2>/dev/null || true
    rmdir "$WORK" 2>/dev/null || true
}
trap _cleanup EXIT INT HUP TERM

mount "$P2" "$ROOT_MNT"
mount "$P1" "$BOOT_MNT"

# ── Boot partition (firmware + kernel) ──────────────────────────────
if [ "$DO_FIRMWARE" = 1 ]; then
    cat <<'LICENSE_NOTICE'

------------------------------------------------------------------------
The Pi 5 firmware tarball from raspberrypi/firmware contains two
categories of third-party software, each under its own license:

  1. Linux kernel (kernel_2712.img, device-tree blobs)
     License: GNU General Public License v2.0
     Source:  https://github.com/raspberrypi/linux

  2. VideoCore / Broadcom firmware blobs (start4.elf, fixup4.dat, etc.)
     License: proprietary Broadcom binary — see LICENCE.broadcom in
              the tarball. Free to redistribute with Raspberry Pi
              hardware; may NOT be modified or used outside Pi boards.
     Source:  closed-source

Installing either means you have reviewed and accept BOTH licenses.
LICENSE_NOTICE
    if [ "$(ask 'Accept the Linux kernel GPL-2.0 and Broadcom firmware licenses and proceed with download?' n)" != y ]; then
        die "declined firmware / kernel license — aborting"
    fi
    if [ "$(ask 'Download Raspberry Pi 5 firmware and kernel from raspberrypi/firmware?' y)" = y ]; then
        msg "Fetching $FIRMWARE_URL (~500 MiB — this takes a while)"
        _fw_tar="$WORK/firmware.tar.gz"
        curl -fsSL -o "$_fw_tar" "$FIRMWARE_URL" \
            || die "firmware download failed"
        msg "Extracting boot payload"
        # Firmware tarball layout: firmware-stable/boot/*. We only
        # want what's under boot/ and only the Pi 5 bits.
        _tmpx="$WORK/fw-extract"; mkdir "$_tmpx"
        "$TAR" -C "$_tmpx" -xzf "$_fw_tar" \
            --include='*/boot/*' \
            || die "firmware extract failed"
        _fwboot=$(find "$_tmpx" -type d -name boot | head -1)
        [ -d "$_fwboot" ] || die "firmware tarball missing boot/"
        # Wipe existing boot and lay down fresh firmware. Keep any
        # pre-existing .pre-pi5-fixups backups.
        find "$BOOT_MNT" -mindepth 1 -maxdepth 1 \
            ! -name '*.pre-pi5-fixups' -exec rm -rf {} +
        cp -a "$_fwboot"/. "$BOOT_MNT"/
        rm -rf "$_tmpx" "$_fw_tar"
        # Record the license acceptance alongside the files it
        # covers — makes "what did I agree to" auditable on the
        # installed volume.
        if [ -f "$BOOT_MNT/LICENCE.broadcom" ]; then
            msg "Broadcom firmware license placed at $BOOT_MNT/LICENCE.broadcom"
        fi
        printf 'Firmware + kernel installed %s by pi5-install.sh.\nKernel license: GPL-2.0 (raspberrypi/linux).\nFirmware license: see LICENCE.broadcom in this directory.\n' \
            "$(date -u +%Y-%m-%dT%H:%M:%SZ)" > "$BOOT_MNT/LICENSES-ACCEPTED.txt"
    fi
fi

# Ensure Pi 5 specific assets are in place. If user said --no-firmware
# but the partition is empty, complain.
for _need in kernel_2712.img bcm2712-rpi-5-b.dtb; do
    [ -f "$BOOT_MNT/$_need" ] || warn "$BOOT_MNT/$_need missing — the Pi 5 won't boot without it"
done

# ── Root partition (jonerix userland) ───────────────────────────────
if [ "$DO_USERLAND" = 1 ]; then
    if [ "$(ask 'Install jonerix userland (jpkg) into the root partition?' y)" = y ]; then
        command -v jpkg >/dev/null 2>&1 \
            || die "jpkg not found. Run this from a jonerix host, or install jpkg first."

        # Make sure the host's jpkg index is current, then seed the
        # target root so `jpkg -r` can resolve packages against its
        # *own* /var/cache. With `-r TARGET`, jpkg reads INDEX and
        # the installed-files db from TARGET, not from the host.
        # A freshly-mkfs'd root has neither, so every package lookup
        # fails with "no cached INDEX found". Populate both from the
        # host's state.
        msg "Pinning target jpkg mirror to ${RELEASE_TAG}"
        # Write the target's repos.conf to point at the release tag for
        # the duration of the install. Reproducible: same RELEASE_TAG
        # → same package versions, regardless of when the install runs.
        # The "Switch to rolling" step below restores the rolling
        # mirror before unmount so the booted Pi tracks main.
        mkdir -p "$ROOT_MNT/etc/jpkg/keys" "$ROOT_MNT/var/cache/jpkg" "$ROOT_MNT/var/db/jpkg"
        cat > "$ROOT_MNT/etc/jpkg/repos.conf" <<REPOSEOF
# Generated by pi5-install.sh — pinned to release tag $RELEASE_TAG
# for a reproducible install. Rewritten to the rolling mirror below
# before the target is unmounted.
[repo]
url = "${RELEASE_BASE_URL}/${RELEASE_TAG}"
REPOSEOF

        # Trust keys: copy from host so INDEX signatures verify.
        if [ -d /etc/jpkg/keys ]; then
            cp -a /etc/jpkg/keys/. "$ROOT_MNT/etc/jpkg/keys/" 2>/dev/null || true
        fi
        if [ -d /var/db/jpkg/keys ]; then
            cp -a /var/db/jpkg/keys "$ROOT_MNT/var/db/jpkg/" 2>/dev/null || true
        fi

        msg "Refreshing jpkg index against $RELEASE_TAG"
        jpkg -r "$ROOT_MNT" update 2>&1 \
            || die "jpkg index refresh failed for $RELEASE_TAG"

        # merged-usr: create /usr -> . symlink before any package installs.
        # jonerix flattens /usr into / everywhere, but anything that
        # hard-codes /usr paths (notably python3 built with
        # --prefix=/usr, which reads sys.prefix via /proc/self/exe)
        # needs this symlink to resolve to the flat tree. Without it,
        # jpkg 1.0.8's chrooted post_install for python3 errors with
        # "Fatal Python error: Failed to import encodings module".
        if [ ! -L "$ROOT_MNT/usr" ]; then
            # Promote a pre-existing /usr directory's contents into the
            # flat tree, then replace it with a relative symlink.
            if [ -d "$ROOT_MNT/usr" ]; then
                (cd "$ROOT_MNT/usr" && tar cf - .) \
                    | (cd "$ROOT_MNT" && tar xf -) 2>/dev/null || true
                rm -rf "$ROOT_MNT/usr"
            fi
            ln -sf . "$ROOT_MNT/usr"
        fi

        # Base accounts before the first package hook: no package ships a
        # root account, hooks only append service users (openntpd's _ntp,
        # unbound), and addgroup-safe refuses to touch a missing
        # /etc/group. Never overwrite files that are already there.
        msg "Seeding base account files"
        _seed_accounts
        _seed_release

        msg "Installing core packages into $ROOT_MNT (pinned to $RELEASE_TAG)"
        # shellcheck disable=SC2086  # word-split is intentional
        jpkg -r "$ROOT_MNT" install $INSTALL_PACKAGES || die "core package installation failed"
        for _p in $INSTALL_LATE; do
            msg "Installing $_p last (--force) so it owns its shared paths"
            jpkg -r "$ROOT_MNT" install --force "$_p" || die "could not install $_p"
        done

        [ -x "$ROOT_MNT/bin/jpkg" ] || die "the installed system has no jpkg"

        # Switch the booted system to the rolling mirror so post-install
        # `jpkg update` / `upgrade` follow main rather than staying
        # frozen on the release snapshot. To pin the host forever:
        # `jpkg conform <ver>` after first boot.
        msg "Sealing target jpkg mirror to rolling ($ROLLING_TAG)"
        cat > "$ROOT_MNT/etc/jpkg/repos.conf" <<REPOSEOF
# Default jonerix package mirror. Tracks the rolling \`$ROLLING_TAG\` release.
# To pin this host to a specific release version: jpkg conform 1.1.7
[repo]
url = "${RELEASE_BASE_URL}/${ROLLING_TAG}"
REPOSEOF
    fi
fi

# ── Configure /etc/fstab, cmdline.txt, config.txt ───────────────────
# cmdline.txt needs the root PARTITION's PARTUUID (the kernel resolves
# root=PARTUUID= itself; there is no initramfs). /etc/fstab needs the
# FILESYSTEM UUIDs: toybox mount resolves only UUID= (via `blkid -U`), and a
# PARTUUID= line never mounts. Both are read straight off the disk with
# dd + od, so this works whichever blkid the host has (reforger's blkid
# knows neither PARTUUID nor FAT). blkid stays as a cross-check fallback.

# Hex dump of COUNT bytes at byte OFFSET of FILE, lowercase, no spaces.
_hex_at() {
    dd if="$1" bs=1 skip="$2" count="$3" 2>/dev/null | od -An -tx1 | tr -d ' \n'
}
# Byte N (1-based) of a hex string as two hex digits.
_hexbyte() {
    printf '%s' "$1" | cut -c"$(( $2 * 2 - 1 ))-$(( $2 * 2 ))"
}

_probe_blkid() {
    # Reforger's blkid prints "unrecognized filesystem" on stdout and exits
    # non-zero; keep only UUID-shaped output.
    command -v blkid >/dev/null 2>&1 || return 0
    _out=$(blkid -s "$1" -o value "$2" 2>/dev/null || true)
    case "$_out" in
        ''|*[!0-9a-fA-F-]*) _out="" ;;
    esac
    printf '%s' "$_out"
}

# ext2/3/4 filesystem UUID: magic 0xEF53 at 1024+0x38, s_uuid at 1024+0x68.
_ext4_uuid() {
    [ "$(_hex_at "$1" 1080 2)" = "53ef" ] || return 1
    _h=$(_hex_at "$1" 1128 16)
    [ "${#_h}" -eq 32 ] || return 1
    printf '%s-%s-%s-%s-%s\n' "$(printf '%s' "$_h" | cut -c1-8)" \
        "$(printf '%s' "$_h" | cut -c9-12)" "$(printf '%s' "$_h" | cut -c13-16)" \
        "$(printf '%s' "$_h" | cut -c17-20)" "$(printf '%s' "$_h" | cut -c21-32)"
}

# FAT volume ID as blkid prints it (uppercase XXXX-XXXX): BS_VolID at 67
# on FAT32 ("FAT32" at 82), at 39 on FAT12/16 ("FAT" at 54).
_vfat_uuid() {
    [ "$(_hex_at "$1" 510 2)" = "55aa" ] || return 1
    if [ "$(dd if="$1" bs=1 skip=82 count=5 2>/dev/null)" = "FAT32" ]; then
        _off=67
    elif [ "$(dd if="$1" bs=1 skip=54 count=3 2>/dev/null)" = "FAT" ]; then
        _off=39
    else
        return 1
    fi
    _h=$(_hex_at "$1" "$_off" 4)
    [ "${#_h}" -eq 8 ] || return 1
    printf '%s%s-%s%s\n' "$(_hexbyte "$_h" 4)" "$(_hexbyte "$_h" 3)" \
        "$(_hexbyte "$_h" 2)" "$(_hexbyte "$_h" 1)" | tr 'a-f' 'A-F'
}

# PARTUUID of partition N on DISK. MBR: <disk signature>-<NN>. GPT: the
# partition entry's unique GUID (mixed-endian, as the kernel prints it).
_partuuid() {
    _disk=$1
    _n=$2
    [ "$(_hex_at "$_disk" 510 2)" = "55aa" ] || return 1
    if [ "$(_hex_at "$_disk" 450 1)" != "ee" ]; then
        _s=$(_hex_at "$_disk" 440 4)
        [ "${#_s}" -eq 8 ] || return 1
        printf '%s%s%s%s-%02x\n' "$(_hexbyte "$_s" 4)" "$(_hexbyte "$_s" 3)" \
            "$(_hexbyte "$_s" 2)" "$(_hexbyte "$_s" 1)" "$_n"
        return 0
    fi
    # GPT: header at LBA 1.
    _ss=$(cat "/sys/block/${_disk##*/}/queue/logical_block_size" 2>/dev/null || echo 512)
    case "$_ss" in ''|*[!0-9]*) _ss=512 ;; esac
    [ "$(dd if="$_disk" bs=1 skip="$_ss" count=8 2>/dev/null)" = "EFI PART" ] || return 1
    _h=$(_hex_at "$_disk" $(( _ss + 72 )) 4)
    _lba=$(( 0x$(_hexbyte "$_h" 4)$(_hexbyte "$_h" 3)$(_hexbyte "$_h" 2)$(_hexbyte "$_h" 1) ))
    _h=$(_hex_at "$_disk" $(( _ss + 84 )) 4)
    _esz=$(( 0x$(_hexbyte "$_h" 4)$(_hexbyte "$_h" 3)$(_hexbyte "$_h" 2)$(_hexbyte "$_h" 1) ))
    _g=$(_hex_at "$_disk" $(( _lba * _ss + (_n - 1) * _esz + 16 )) 16)
    [ "${#_g}" -eq 32 ] || return 1
    printf '%s%s%s%s-%s%s-%s%s-%s-%s\n' \
        "$(_hexbyte "$_g" 4)" "$(_hexbyte "$_g" 3)" "$(_hexbyte "$_g" 2)" "$(_hexbyte "$_g" 1)" \
        "$(_hexbyte "$_g" 6)" "$(_hexbyte "$_g" 5)" "$(_hexbyte "$_g" 8)" "$(_hexbyte "$_g" 7)" \
        "$(printf '%s' "$_g" | cut -c17-20)" "$(printf '%s' "$_g" | cut -c21-32)"
}

_root_partuuid=$(_partuuid "$TARGET" 2 || true)
[ -n "$_root_partuuid" ] || _root_partuuid=$(_probe_blkid PARTUUID "$P2")
if [ -z "$_root_partuuid" ]; then
    die "could not determine PARTUUID for $P2; root=UUID is not valid for this initramfs-free boot"
fi
_root_uuid=$(_ext4_uuid "$P2" || true)
[ -n "$_root_uuid" ] || _root_uuid=$(_probe_blkid UUID "$P2")
_boot_uuid=$(_vfat_uuid "$P1" || true)
[ -n "$_boot_uuid" ] || _boot_uuid=$(_probe_blkid UUID "$P1")
msg "root PARTUUID=$_root_partuuid UUID=${_root_uuid:-?}; boot UUID=${_boot_uuid:-?}"

msg "Patching $BOOT_MNT/cmdline.txt"
_cmdline="$BOOT_MNT/cmdline.txt"
_root_arg="root=PARTUUID=$_root_partuuid"
cat > "$_cmdline" <<EOF
reboot=c console=serial0,115200 console=tty1 $_root_arg rootfstype=ext4 rootwait rw init=/bin/openrc-init loglevel=3 quiet
EOF

msg "Patching $BOOT_MNT/config.txt"
_config="$BOOT_MNT/config.txt"
cat > "$_config" <<'EOF'
# jonerix — Raspberry Pi 5 configuration
# Laid down by pi5-install.sh; user edits welcome.

arm_64bit=1
kernel=kernel_2712.img
enable_uart=1
gpu_mem=16
disable_splash=1
dtparam=audio=off

# HDMI hot-plug on both ports: see jonerix-raspi5-fixups for rationale.
hdmi_force_hotplug:0=1
hdmi_force_hotplug:1=1

# RTC coin-cell trickle charging is OFF by default — wrong cell
# chemistry can vent a non-rechargeable cell. Uncomment to enable
# at 3.0 V (safe for ML2032 / MS621FE):
# dtparam=rtc_bbat_vchg=3000000
EOF

msg "Writing $ROOT_MNT/etc/fstab"
mkdir -p "$ROOT_MNT/etc"
# UUID= (toybox mount resolves it); fall back to the device node if a
# superblock could not be read. Never put noatime into cmdline rootflags=.
if [ -n "$_root_uuid" ]; then _root_spec="UUID=$_root_uuid"; else _root_spec="$P2"; fi
if [ -n "$_boot_uuid" ]; then _boot_spec="UUID=$_boot_uuid"; else _boot_spec="$P1"; fi
cat > "$ROOT_MNT/etc/fstab" <<EOF
# /etc/fstab — jonerix Pi 5 (generated by pi5-install.sh)
$_root_spec  /      ext4  defaults,noatime,errors=remount-ro  0 1
$_boot_spec  /boot  vfat  defaults,noatime                    0 2
devpts   /dev/pts   devpts   gid=5,mode=0620,ptmxmode=0666  0 0
sysfs    /sys       sysfs    defaults                       0 0
tracefs  /sys/kernel/tracing  tracefs  nosuid,nodev,noexec,relatime  0 0
tmpfs    /run       tmpfs    defaults,size=20%              0 0
tmpfs    /tmp       tmpfs    defaults,size=20%              0 0
EOF

msg "Wiring OpenRC runlevels"
_enable_openrc_service() {
    _svc="$1"
    _runlevel="$2"
    [ -f "$ROOT_MNT/etc/init.d/$_svc" ] || return 0
    mkdir -p "$ROOT_MNT/etc/runlevels/$_runlevel"
    ln -sf "/etc/init.d/$_svc" "$ROOT_MNT/etc/runlevels/$_runlevel/$_svc"
}
rm -f "$ROOT_MNT/etc/runlevels/boot/devfs" "$ROOT_MNT/etc/runlevels/boot/modules"
rm -f "$ROOT_MNT/etc/runlevels/default/dhcpcd" "$ROOT_MNT/etc/runlevels/default/local"
# Kept in step with image/pi5/build-image.py BOOT_SERVICES/DEFAULT_SERVICES.
for _svc in boot-trace dhcpcd disable-eee fan-control hostname hwclock localmount loopback netfilter-nft-modules pi5-cold-reboot pi5-hwmon pi5-wifi root sysctl; do
    _enable_openrc_service "$_svc" boot
done
for _svc in disable-eee-late ntp-bootstrap ntpd pi5-heartbeat shadow-login snooze-crond syslogd wpa_supplicant_wlan0; do
    _enable_openrc_service "$_svc" default
done
# dropbear's service (sshd; older builds called it dropbear): first one present.
for _svc in sshd dropbear; do
    if [ -f "$ROOT_MNT/etc/init.d/$_svc" ]; then
        _enable_openrc_service "$_svc" default
        break
    fi
done
_enable_openrc_service reboot-trace-shutdown shutdown

# Password hashes: owner-only, whatever a hook left behind.
for _f in shadow shadow- gshadow gshadow-; do
    [ -f "$ROOT_MNT/etc/$_f" ] && chmod 600 "$ROOT_MNT/etc/$_f"
done

# ── Verify ──────────────────────────────────────────────────────────
msg "Verifying"
_fails=0
for _f in kernel_2712.img bcm2712-rpi-5-b.dtb cmdline.txt config.txt; do
    if [ -s "$BOOT_MNT/$_f" ]; then
        printf '  [ok]   %s\n' "$BOOT_MNT/$_f"
    else
        printf '  [MISS] %s\n' "$BOOT_MNT/$_f"
        _fails=$(( _fails + 1 ))
    fi
done
for _f in bin/mksh bin/openrc-init etc/init.d/pi5-cold-reboot; do
    if [ -e "$ROOT_MNT/$_f" ]; then
        printf '  [ok]   %s\n' "$ROOT_MNT/$_f"
    else
        printf '  [MISS] %s\n' "$ROOT_MNT/$_f"
        _fails=$(( _fails + 1 ))
    fi
done

msg "Sync + unmount"
sync
umount "$BOOT_MNT"
umount "$ROOT_MNT"
rmdir  "$BOOT_MNT" "$ROOT_MNT" 2>/dev/null || true
rmdir  "$WORK"      2>/dev/null || true
trap - EXIT INT HUP TERM

if [ "$_fails" -gt 0 ]; then
    warn "$_fails file(s) missing — the resulting image may not boot."
    exit 1
fi
msg "Done. Swap $TARGET into the Pi 5 and power it up."
