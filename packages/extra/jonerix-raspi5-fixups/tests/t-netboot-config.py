#!/usr/bin/env python3
"""Tests for bin/pi5-netboot-config.

Everything runs against synthetic bootloader images, a fake device tree
and a plain directory standing in for the boot partition. No bootloader
tool runs, nothing is mounted, no network is used (the "download" is a
file:// URL).

Optional: PIEEPROM_REAL=/path/to/pieeprom-2026-12-02.bin adds a check of
the pinned image itself: its hash, and that `enable 192.168.1.42` yields
the same bytes the Raspberry Pi tool produces for that configuration.
"""
import contextlib
import hashlib
import importlib.util
import io
import os
import struct
import sys
import tempfile
import unittest
from importlib.machinery import SourceFileLoader
from pathlib import Path

sys.dont_write_bytecode = True
TOOL = Path(__file__).resolve().parent.parent / "bin" / "pi5-netboot-config"
_loader = SourceFileLoader("pi5_netboot_config", str(TOOL))
nb = importlib.util.module_from_spec(importlib.util.spec_from_loader(_loader.name, _loader))
_loader.exec_module(nb)

SIZE = nb.IMAGE_SIZE
DEFAULT_CONF = b"[all]\nBOOT_UART=1\nBOOT_ORDER=0xf461\nNET_INSTALL_AT_POWER_ON=1\n"


def sec(magic, body):
    return struct.pack(">II", magic, len(body)) + body


def filesec(name, content):
    return sec(nb.FILE_MAGIC, name.encode().ljust(12, b"\0") + b"\0\0\0\0" + content)


def put(img, off, blob):
    img[off:off + len(blob)] = blob
    return (off + len(blob) + 7) & ~7


def pad_to(img, off, end):
    img[off:off + 8] = struct.pack(">II", nb.PAD_MAGIC, end - off - 8)
    return end


def make_image(layout, ts=1800000000, conf=DEFAULT_CONF, stamp=True, mfg=3, extra=b""):
    """A 2 MiB image in one of the two layouts real images use."""
    img = bytearray(b"\xff" * SIZE)
    code = bytes(range(256)) * 4
    if stamp:
        code += b"BUILD_TIMESTAMP=%d\0" % ts
        if mfg is not None:
            code += b"MFG_VER: %d\0" % mfg
    code += extra
    o = put(img, 0, sec(nb.MAGIC, code))
    o = pad_to(img, o, 0x2000)
    o = put(img, o, filesec("pubkey.bin", b"\x01" * 64))
    o = pad_to(img, o, 0x3000)
    o = put(img, o, filesec("bootconf.txt", conf))
    if layout == "ab":
        o = pad_to(img, o, 0x100000)
        o = put(img, o, filesec("slotb.bin", b"\x02" * 300))
        o = pad_to(img, o, 0x1fe000)
    return bytes(img)


def layout_of(img):
    return [(s.magic, s.offset, s.length, s.filename) for s in nb.parse_image(img)]


class Sandbox(unittest.TestCase):
    """Points every path of the tool into a temporary directory."""

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)
        self.boot = self.tmp / "boot"
        self.boot.mkdir()
        self.dt = self.tmp / "dt"
        self.dt.mkdir()
        self.saved = {k: getattr(nb, k) for k in
                      ("DT_BOOTLOADER", "CACHE_DIR", "SEARCH_DIRS", "PIN_URL",
                       "PIN_SHA256", "PIN_NAME", "PROC_MOUNTS")}
        nb.DT_BOOTLOADER = self.dt
        nb.CACHE_DIR = self.tmp / "cache"
        nb.SEARCH_DIRS = [self.tmp / "fw"]
        nb.PROC_MOUNTS = str(self.tmp / "no-mounts")
        self.pin = make_image("ab", ts=1800000000)
        self.src = self.tmp / "upstream.bin"
        self.src.write_bytes(self.pin)
        nb.PIN_URL = self.src.as_uri()
        nb.PIN_SHA256 = hashlib.sha256(self.pin).hexdigest()
        self.running(1700000000)

    def tearDown(self):
        for k, v in self.saved.items():
            setattr(nb, k, v)
        self._tmp.cleanup()

    def running(self, ts):
        f = self.dt / "build-timestamp"
        if ts is None:
            f.unlink(missing_ok=True)
        else:
            f.write_bytes(struct.pack(">I", ts))

    def cli(self, *args):
        """Run the tool; returns (status, stdout, stderr)."""
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            try:
                rc = nb.main(["pi5-netboot-config", "--boot", str(self.boot), *args])
            except SystemExit as e:
                rc = e.code
        return rc, out.getvalue(), err.getvalue()

    def queued(self):
        return (self.boot / "pieeprom.upd").read_bytes()

    def boot_files(self):
        return sorted(p.name for p in self.boot.iterdir())


class Patch(unittest.TestCase):
    def test_partitioned_layout_keeps_every_other_section(self):
        base = make_image("ab")
        before = layout_of(base)
        for text in (b"[all]\nA=1\n", DEFAULT_CONF, DEFAULT_CONF + b"TFTP_IP=10.0.0.1\n",
                     b"[all]\n" + b"K=xxxxxxxx\n" * 300, b"x" * nb.MAX_BOOTCONF):
            out = nb.patch_bootconf(base, text)
            self.assertEqual(len(out), SIZE)
            self.assertEqual(nb.read_bootconf(out).encode(), text)
            after = layout_of(out)
            # same sections, same places, except the padding behind bootconf
            self.assertEqual([s for s in after if s[1] < 0x3000 or s[1] >= 0x100000],
                             [s for s in before if s[1] < 0x3000 or s[1] >= 0x100000])
            pad = [s for s in nb.parse_image(out) if 0x3000 < s.offset < 0x100000]
            self.assertEqual(len(pad), 1)
            self.assertEqual(pad[0].magic, nb.PAD_MAGIC)
            self.assertEqual(pad[0].end, 0x100000)
            self.assertEqual(pad[0].offset, (0x3000 + 24 + len(text) + 7) & ~7)
            self.assertEqual(out[:0x3000], base[:0x3000])
            self.assertEqual(out[0x100000:], base[0x100000:])
            self.assertEqual(set(out[pad[0].offset + 8:0x100000]), {0xFF})

    def test_same_config_gives_same_image(self):
        for layout in ("flat", "ab"):
            base = make_image(layout)
            self.assertEqual(nb.patch_bootconf(base, DEFAULT_CONF), base)

    def test_flat_layout(self):
        base = make_image("flat")
        short = nb.patch_bootconf(base, b"[all]\nA=1\n")
        self.assertEqual(nb.read_bootconf(short), "[all]\nA=1\n")
        self.assertEqual(layout_of(short)[:-1], layout_of(base)[:-1])
        self.assertEqual(set(short[0x3000 + 24 + 10:]), {0xFF})
        longer = nb.patch_bootconf(base, DEFAULT_CONF + b"TFTP_IP=10.0.0.1\n")
        self.assertEqual(nb.read_bootconf(longer).encode(), DEFAULT_CONF + b"TFTP_IP=10.0.0.1\n")
        self.assertEqual(longer[:0x3000], base[:0x3000])

    def test_size_limit(self):
        for layout in ("flat", "ab"):
            base = make_image(layout)
            nb.patch_bootconf(base, b"x" * nb.MAX_BOOTCONF)
            with self.assertRaises(nb.ImageError):
                nb.patch_bootconf(base, b"x" * (nb.MAX_BOOTCONF + 1))

    def test_no_room_and_unknown_layouts_are_refused(self):
        # bootconf directly followed by another file section
        img = bytearray(b"\xff" * SIZE)
        o = put(img, 0, sec(nb.MAGIC, b"BUILD_TIMESTAMP=1800000000\0"))
        o = put(img, o, filesec("bootconf.txt", DEFAULT_CONF))
        o = put(img, o, filesec("after.bin", b"\x03" * 16))
        with self.assertRaises(nb.ImageError):
            nb.patch_bootconf(bytes(img), DEFAULT_CONF + b"MORE=1\n")
        # flat layout with data (not erased flash) behind bootconf
        img = bytearray(make_image("flat"))
        img[0x3000 + 0x80:0x3000 + 0x90] = b"\x00" * 16
        with self.assertRaises(nb.ImageError):
            nb.patch_bootconf(bytes(img), b"y" * 400)
        # padding too small for the new text
        img = bytearray(b"\xff" * SIZE)
        o = put(img, 0, sec(nb.MAGIC, b"BUILD_TIMESTAMP=1800000000\0"))
        o = put(img, o, filesec("bootconf.txt", DEFAULT_CONF))
        o = pad_to(img, o, o + 64)
        put(img, o, filesec("after.bin", b"\x03" * 16))
        with self.assertRaises(nb.ImageError):
            nb.patch_bootconf(bytes(img), b"y" * 400)
        with self.assertRaises(nb.ImageError):
            nb.patch_bootconf(b"\xff" * 100, DEFAULT_CONF)
        with self.assertRaises(nb.ImageError):
            nb.patch_bootconf(bytes(SIZE - 8) + b"\x55\xaa\xf0\x0f\0\0\0\0", DEFAULT_CONF)

    def test_build_timestamp(self):
        self.assertEqual(nb.image_build_timestamp(make_image("ab", ts=1796195647)), 1796195647)
        self.assertEqual(nb.image_build_timestamp(make_image("flat", ts=1776201624)), 1776201624)
        self.assertIsNone(nb.image_build_timestamp(make_image("ab", stamp=False)))
        two = make_image("ab", ts=1800000000, extra=b"BUILD_TIMESTAMP=1900000000\0")
        self.assertIsNone(nb.image_build_timestamp(two))
        # a setting that looks like a build time is not one
        posing = make_image("ab", ts=1700000000,
                            conf=b"[all]\nX=BUILD_TIMESTAMP=1999999999\n")
        self.assertEqual(nb.image_build_timestamp(posing), 1700000000)
        self.assertEqual(nb.image_mfg_version(make_image("ab", mfg=3)), 3)
        self.assertIsNone(nb.image_mfg_version(make_image("ab", mfg=None)))


class Pin(Sandbox):
    def test_pin_is_immutable(self):
        url, digest = self.saved["PIN_URL"], self.saved["PIN_SHA256"]
        self.assertRegex(url, r"^https://raw\.githubusercontent\.com/raspberrypi/rpi-eeprom/"
                              r"[0-9a-f]{40}/firmware-2712/default/pieeprom-2026-12-02\.bin$")
        self.assertRegex(digest, r"^[0-9a-f]{64}$")
        self.assertEqual(digest, "fe6328c136ec79210c8f025b2889b3b924e0a04b1af6f427d7cf078295ca1adc")

    def test_download_is_verified_and_cached(self):
        rc, out, err = self.cli("set", "BOOT_ORDER=0xf41")
        self.assertEqual(rc, 0, err)
        cached = nb.CACHE_DIR / nb.PIN_NAME
        self.assertEqual(cached.read_bytes(), self.pin)
        # second run: no download needed even if the source is gone
        self.src.unlink()
        rc, out, err = self.cli("set", "BOOT_UART=0")
        self.assertEqual(rc, 0, err)
        self.assertNotIn("downloading", err)

    def test_wrong_download_is_refused(self):
        self.src.write_bytes(make_image("ab", ts=1800000001))
        rc, out, err = self.cli("set", "BOOT_ORDER=0xf41")
        self.assertEqual(rc, 1)
        self.assertIn("does not match the pin", err)
        self.assertEqual(self.boot_files(), [])
        self.assertEqual(list(nb.CACHE_DIR.iterdir()), [])

    def test_short_download_is_refused(self):
        self.src.write_bytes(self.pin[:1000])
        rc, out, err = self.cli("enable", "10.0.0.1")
        self.assertEqual(rc, 1)
        self.assertEqual(self.boot_files(), [])

    def test_tampered_cache_and_installed_copies_are_not_used(self):
        evil = make_image("ab", ts=1800000000, conf=b"[all]\nEVIL=1\n")
        nb.CACHE_DIR.mkdir()
        (nb.CACHE_DIR / nb.PIN_NAME).write_bytes(evil)
        nb.SEARCH_DIRS[0].mkdir()
        (nb.SEARCH_DIRS[0] / nb.PIN_NAME).write_bytes(evil)
        # a newer-looking file with another name is not picked up either
        (nb.SEARCH_DIRS[0] / "pieeprom-2099-01-01.bin").write_bytes(evil)
        rc, out, err = self.cli("set", "BOOT_UART=0")
        self.assertEqual(rc, 0, err)
        self.assertIn("ignoring", err)
        self.assertNotIn("EVIL", nb.read_bootconf(self.queued()))
        self.assertEqual((nb.CACHE_DIR / nb.PIN_NAME).read_bytes(), self.pin)

    def test_installed_pinned_copy_is_used_without_download(self):
        nb.SEARCH_DIRS[0].mkdir()
        (nb.SEARCH_DIRS[0] / nb.PIN_NAME).write_bytes(self.pin)
        nb.PIN_URL = (self.tmp / "missing.bin").as_uri()
        rc, out, err = self.cli("set", "BOOT_UART=0")
        self.assertEqual(rc, 0, err)
        self.assertFalse(nb.CACHE_DIR.exists())

    def test_download_failure_names_the_way_out(self):
        nb.PIN_URL = (self.tmp / "missing.bin").as_uri()
        rc, out, err = self.cli("set", "BOOT_UART=0")
        self.assertEqual(rc, 1)
        self.assertIn("--bin", err)
        self.assertIn(nb.PIN_SHA256, err)
        self.assertEqual(self.boot_files(), [])


class Downgrade(Sandbox):
    def test_older_image_is_refused(self):
        self.running(1800000001)
        for args in (("enable", "10.0.0.1"), ("disable",), ("set", "BOOT_UART=0")):
            rc, out, err = self.cli(*args)
            self.assertEqual(rc, 1, args)
            self.assertIn("refusing to stage a downgrade", err)
            self.assertIn("--bin", err)
            self.assertEqual(self.boot_files(), [])

    def test_older_image_from_bin_option_is_refused(self):
        old = self.tmp / "old.bin"
        old.write_bytes(make_image("flat", ts=1600000000))
        rc, out, err = self.cli("--bin", str(old), "set", "BOOT_UART=0")
        self.assertEqual(rc, 1)
        self.assertIn("refusing to stage a downgrade", err)
        self.assertIn("not the pinned image", err)
        self.assertEqual(self.boot_files(), [])

    def test_same_and_newer_images_are_accepted(self):
        for ts in (1800000000, 1799999999, 1):
            self.running(ts)
            rc, out, err = self.cli("set", "BOOT_UART=0")
            self.assertEqual(rc, 0, err)

    def test_unknown_running_bootloader_is_refused(self):
        self.running(None)
        rc, out, err = self.cli("set", "BOOT_UART=0")
        self.assertEqual(rc, 1)
        self.assertIn("cannot read the running bootloader's build time", err)
        self.assertEqual(self.boot_files(), [])
        (self.dt / "build-timestamp").write_bytes(b"\0\0\0\0")
        self.assertEqual(self.cli("set", "BOOT_UART=0")[0], 1)
        (self.dt / "build-timestamp").write_bytes(b"\x01\x02")
        self.assertEqual(self.cli("set", "BOOT_UART=0")[0], 1)
        self.assertEqual(self.boot_files(), [])

    def test_image_without_build_time_is_refused(self):
        img = self.tmp / "nostamp.bin"
        img.write_bytes(make_image("ab", stamp=False))
        rc, out, err = self.cli("--bin", str(img), "disable")
        self.assertEqual(rc, 1)
        self.assertIn("BUILD_TIMESTAMP", err)
        self.assertEqual(self.boot_files(), [])


class Commands(Sandbox):
    def test_enable_set_disable_cancel(self):
        rc, out, err = self.cli("enable", "192.168.1.42")
        self.assertEqual(rc, 0, err)
        self.assertEqual(self.boot_files(), ["pieeprom.sig", "pieeprom.upd"])
        upd = self.queued()
        self.assertEqual(len(upd), SIZE)
        sig = (self.boot / "pieeprom.sig").read_text().splitlines()
        self.assertEqual(sig[0], hashlib.sha256(upd).hexdigest())
        self.assertRegex(sig[1], r"^ts: [0-9]+$")
        self.assertEqual(len(sig), 2)
        self.assertEqual(nb.read_bootconf(upd),
                         "[all]\nBOOT_UART=1\nBOOT_ORDER=0xf124\nNET_INSTALL_AT_POWER_ON=1\n"
                         "TFTP_IP=192.168.1.42\nTFTP_PREFIX=2\n")
        self.assertEqual(upd, nb.patch_bootconf(self.pin, nb.read_bootconf(upd).encode()))
        self.assertIn("settings stored in the\nEEPROM are not read", out)
        self.assertIn("manufacturing version 3", out)

        # a second edit starts from the queued update, not from the defaults
        rc, out, err = self.cli("set", "BOOT_UART=0")
        self.assertEqual(rc, 0, err)
        conf = nb.read_bootconf(self.queued())
        self.assertIn("TFTP_IP=192.168.1.42\n", conf)
        self.assertIn("BOOT_UART=0\n", conf)
        self.assertNotIn("BOOT_UART=1", conf)
        self.assertIn("already queued", out)

        rc, out, err = self.cli("show")
        self.assertEqual(rc, 0, err)
        self.assertIn("running bootloader: built 2023-11-14 22:13:20 UTC (1700000000)", out)
        self.assertIn("image built: 2027-01-15 08:00:00 UTC (1800000000)", out)
        self.assertIn("pieeprom.sig: matches", out)
        self.assertIn("TFTP_IP=192.168.1.42", out)
        self.assertIn("EEPROM configuration: not read", out)

        rc, out, err = self.cli("disable")
        self.assertEqual(rc, 0, err)
        conf = nb.read_bootconf(self.queued())
        self.assertIn("BOOT_ORDER=0xf461\n", conf)
        self.assertNotIn("TFTP", conf)
        self.assertIn("BOOT_UART=0\n", conf)

        rc, out, err = self.cli("cancel")
        self.assertEqual(rc, 0, err)
        self.assertEqual(self.boot_files(), [])
        rc, out, err = self.cli("cancel")
        self.assertEqual(rc, 0)
        self.assertIn("no queued update", out)
        rc, out, err = self.cli("show")
        self.assertEqual(rc, 0)
        self.assertIn("queued update: none", out)

    def test_config_file_is_the_starting_point(self):
        conf = self.tmp / "running.txt"
        conf.write_text("[all]\nBOOT_UART=1\nBOOT_ORDER=0xf416\n# kept\nPOWER_OFF_ON_HALT=0\n")
        rc, out, err = self.cli("enable", "10.9.8.7")        # something queued first
        self.assertEqual(rc, 0, err)
        rc, out, err = self.cli("--config", str(conf), "set", "POWER_OFF_ON_HALT=1")
        self.assertEqual(rc, 0, err)
        self.assertEqual(nb.read_bootconf(self.queued()),
                         "[all]\nBOOT_UART=1\nBOOT_ORDER=0xf416\n# kept\nPOWER_OFF_ON_HALT=1\n")
        self.assertIn(f"started from the file {conf}", out)
        before = self.queued()
        for bad in (b"", b"\n\n", b"[all]\nnot a setting\n", b"[all]\nA=1\n\xff\n",
                    b"[all]\nA=\x01\n", b"[all]\nBAD KEY=1\n"):
            conf.write_bytes(bad)
            rc, out, err = self.cli("--config", str(conf), "set", "A=1")
            self.assertEqual(rc, 1, bad)
            self.assertEqual(self.queued(), before)
        rc, out, err = self.cli("--config", str(self.tmp / "missing"), "set", "A=1")
        self.assertEqual(rc, 1)

    def test_show_flags_a_stale_or_broken_update(self):
        (self.boot / "pieeprom.upd").write_bytes(make_image("flat", ts=1600000000))
        rc, out, err = self.cli("show")
        self.assertEqual(rc, 0)
        self.assertIn("WARNING: older than the running bootloader", out)
        self.assertIn("MISSING OR WRONG", out)
        (self.boot / "pieeprom.upd").write_bytes(b"junk")
        rc, out, err = self.cli("show")
        self.assertEqual(rc, 1)
        self.assertIn("not a usable bootloader image", out)
        # a broken queued file does not stop a new update from being built
        rc, out, err = self.cli("set", "BOOT_UART=0")
        self.assertEqual(rc, 0, err)
        self.assertIn("will be replaced", err)
        self.assertEqual(nb.read_bootconf(self.queued()),
                         "[all]\nBOOT_UART=0\nBOOT_ORDER=0xf461\nNET_INSTALL_AT_POWER_ON=1\n")

    def test_bad_arguments_write_nothing(self):
        for args in (("enable",), ("enable", "not-an-ip"), ("enable", "10.0.0.1", "7"),
                     ("enable", "10.0.0.1\nEVIL=1"), ("set",), ("set", "NOEQUALS"),
                     ("set", "BAD KEY=1"), ("set", "K=a\nEVIL=1"), ("set", "K="),
                     ("set", "A=1", "B=2"), ("disable", "x"), ("frobnicate",)):
            rc, out, err = self.cli(*args)
            self.assertNotEqual(rc, 0, args)
            self.assertEqual(self.boot_files(), [], args)
        rc, out, err = self.cli("set", "K=" + "v" * 5000)
        self.assertEqual(rc, 1)
        self.assertIn("maximum is 4076", err)
        self.assertEqual(self.boot_files(), [])

    def test_help(self):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            with self.assertRaises(SystemExit) as cm:
                nb.main(["pi5-netboot-config", "--help"])
        self.assertEqual(cm.exception.code, 0)
        for word in ("enable", "disable", "set KEY=VALUE", "cancel", "show", "queued", "--bin",
                     "--boot", "refuses to queue an image older than the running bootloader",
                     "already queued is replaced: none of its settings are"):
            self.assertIn(word, out.getvalue())

    def test_write_commands_need_root_without_boot_option(self):
        if os.geteuid() == 0:
            self.skipTest("running as root")
        err = io.StringIO()
        with contextlib.redirect_stderr(err):
            with self.assertRaises(SystemExit) as cm:
                nb.main(["pi5-netboot-config", "set", "A=1"])
        self.assertEqual(cm.exception.code, 1)
        self.assertIn("must run as root", err.getvalue())


@unittest.skipUnless(os.environ.get("PIEEPROM_REAL"), "PIEEPROM_REAL not set")
class RealImage(Sandbox):
    """The pinned release itself (not shipped; supplied by the tester)."""

    def test_pinned_image_and_reference_output(self):
        real = Path(os.environ["PIEEPROM_REAL"]).read_bytes()
        self.assertEqual(hashlib.sha256(real).hexdigest(), self.saved["PIN_SHA256"])
        self.assertEqual(nb.image_build_timestamp(real), 1796195647)
        self.assertEqual(nb.image_mfg_version(real), 3)
        self.assertEqual(nb.read_bootconf(real).encode(), DEFAULT_CONF)
        self.src.write_bytes(real)
        nb.PIN_SHA256 = self.saved["PIN_SHA256"]
        self.running(1764250826)          # a 2025-11-27 bootloader
        rc, out, err = self.cli("enable", "192.168.1.42")
        self.assertEqual(rc, 0, err)
        # sha256 of what `rpi-eeprom-config --config ... --out` (rpi-eeprom
        # 28.33) writes for the same configuration and image
        self.assertEqual(hashlib.sha256(self.queued()).hexdigest(),
                         "72e73e45bc0077b531d8177a07da81070a8b5827d695128750b2db06f3bdd39c")
        self.running(1796195648)          # one second newer than the image
        self.assertEqual(self.cli("disable")[0], 1)


if __name__ == "__main__":
    unittest.main(verbosity=1)
