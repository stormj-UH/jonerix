#!/usr/bin/env python3
"""Tests for bin/pi5-wake-on-power. The mailbox is replaced by a function
returning a canned configuration. pi5-netboot-config is either a recorder
or the real tool working on a synthetic image, a fake device tree and a
plain directory as the boot partition: no /dev/vcio access, nothing
queued for real."""
import contextlib
import importlib.util
import io
import json
import os
import struct
import subprocess
import sys
import tempfile
import unittest
from importlib.machinery import SourceFileLoader
from pathlib import Path

sys.dont_write_bytecode = True
TOOL = Path(__file__).resolve().parent.parent / "bin" / "pi5-wake-on-power"
_loader = SourceFileLoader("pi5_wake_on_power", str(TOOL))
wp = importlib.util.module_from_spec(importlib.util.spec_from_loader(_loader.name, _loader))
_loader.exec_module(wp)

# Stands in for pi5-netboot-config. `queued` prints REC.queued (exit 0),
# else exits with REC.queued-rc, else 3 (nothing queued); any other
# command is recorded in REC and exits with REC.rc.
RECORDER = r'''
import json, os, sys
args = sys.argv[2:]
if args == ["queued"]:
    q = sys.argv[1] + ".queued"
    if os.path.exists(q):
        sys.stdout.write(open(q).read())
        sys.exit(0)
    if os.path.exists(q + "-rc"):
        sys.stderr.write("stub problem\n")
        sys.exit(int(open(q + "-rc").read()))
    sys.exit(3)
rec = {"argv": args, "config": None}
if "--config" in args:
    rec["config"] = open(args[args.index("--config") + 1]).read()
    rec["config_path"] = args[args.index("--config") + 1]
open(sys.argv[1], "w").write(json.dumps(rec))
sys.exit(int(open(sys.argv[1] + ".rc").read()))
'''


class WakeOnPower(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)
        self.rec = self.tmp / "rec.json"
        (self.tmp / "rec.json.rc").write_text("0")
        (self.tmp / "recorder.py").write_text(RECORDER)
        self.saved = (wp.mbox_call, wp.NETBOOT_CMD, wp.VCIO_PATH)
        wp.NETBOOT_CMD = [sys.executable, "-B", str(self.tmp / "recorder.py"), str(self.rec)]
        self.tags = []

    def tearDown(self):
        wp.mbox_call, wp.NETBOOT_CMD, wp.VCIO_PATH = self.saved
        self._tmp.cleanup()

    def firmware(self, config: str):
        def fake(tag, data=b""):
            self.tags.append(tag)
            raw = config.encode()
            return 0x8000_0000, struct.pack("<I", len(raw)) + raw
        wp.mbox_call = fake

    def run_cmd(self, fn):
        out, err = io.StringIO(), io.StringIO()
        rc = 0
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            try:
                fn()
            except SystemExit as e:
                rc = e.code
        return rc, out.getvalue(), err.getvalue()

    def recorded(self):
        return json.loads(self.rec.read_text()) if self.rec.exists() else None

    def test_show_follows_the_documented_rule(self):
        cases = [
            ("", "yes"),
            ("[all]\nBOOT_UART=1\nBOOT_ORDER=0xf461\n", "yes"),
            ("[all]\nWAKE_ON_GPIO=0\n", "yes"),                       # no effect on a Pi 5
            ("[all]\nPOWER_OFF_ON_HALT=1\n", "yes"),
            ("[all]\nWAIT_FOR_POWER_BUTTON=1\n", "yes"),
            ("[all]\nPOWER_OFF_ON_HALT=1\nWAIT_FOR_POWER_BUTTON=1\n", "NO"),
        ]
        for config, want in cases:
            self.firmware(config)
            rc, out, err = self.run_cmd(wp.show)
            self.assertEqual(rc, 0)
            self.assertIn(f"boots by itself when power returns: {want}", out, config)
        self.assertIsNone(self.recorded())

    def test_disable_queues_running_config_with_one_change(self):
        running = "[all]\nBOOT_UART=1\nBOOT_ORDER=0xf416\n"
        self.firmware(running)
        rc, out, err = self.run_cmd(wp.disable)
        self.assertEqual(rc, 0, err)
        rec = self.recorded()
        self.assertEqual(rec["argv"][0], "--config")
        self.assertEqual(rec["argv"][2:], ["set", "POWER_OFF_ON_HALT=1"])
        self.assertEqual(rec["config"], running)
        self.assertFalse(os.path.exists(rec["config_path"]))
        self.assertFalse(os.path.exists(os.path.dirname(rec["config_path"])))
        self.assertIn("still boots by itself", out)

    def test_enable(self):
        self.firmware("[all]\nPOWER_OFF_ON_HALT=1\nWAIT_FOR_POWER_BUTTON=1\n")
        rc, out, err = self.run_cmd(wp.enable)
        self.assertEqual(rc, 0, err)
        self.assertEqual(self.recorded()["argv"][2:], ["set", "POWER_OFF_ON_HALT=0"])

    def test_nothing_to_do(self):
        self.firmware("[all]\nBOOT_UART=1\n")
        rc, out, err = self.run_cmd(wp.enable)
        self.assertEqual(rc, 0)
        self.assertIn("nothing to do", out)
        self.firmware("[all]\nPOWER_OFF_ON_HALT=1\n")
        rc, out, err = self.run_cmd(wp.disable)
        self.assertIn("nothing to do", out)
        self.assertIsNone(self.recorded())

    def test_empty_running_config_passes_no_file(self):
        self.firmware("")
        rc, out, err = self.run_cmd(wp.disable)
        self.assertEqual(rc, 0, err)
        self.assertEqual(self.recorded()["argv"], ["set", "POWER_OFF_ON_HALT=1"])

    def test_failure_to_queue_is_reported(self):
        (self.tmp / "rec.json.rc").write_text("1")
        self.firmware("[all]\nBOOT_UART=1\n")
        rc, out, err = self.run_cmd(wp.disable)
        self.assertEqual(rc, 1)
        self.assertIn("nothing was queued", err)
        wp.NETBOOT_CMD = [str(self.tmp / "no-such-tool")]
        rc, out, err = self.run_cmd(wp.disable)
        self.assertEqual(rc, 1)
        self.assertIn("cannot run", err)

    def queue_file(self, text=None, rc=None):
        """What the stub reports as queued: bootconf text, or a status."""
        if text is not None:
            (self.tmp / "rec.json.queued").write_text(text)
        if rc is not None:
            (self.tmp / "rec.json.queued-rc").write_text(str(rc))

    def test_a_queued_update_is_changed_not_replaced(self):
        self.firmware("[all]\nBOOT_UART=1\nPOWER_OFF_ON_HALT=0\nBOOT_ORDER=0xf461\n")
        self.queue_file("[all]\nBOOT_ORDER=0xf124\nTFTP_IP=192.168.1.42\n")
        rc, out, err = self.run_cmd(wp.disable)
        self.assertEqual(rc, 0, err)
        # no --config: pi5-netboot-config starts from the queued update
        self.assertEqual(self.recorded()["argv"], ["set", "POWER_OFF_ON_HALT=1"])
        self.assertIn("queueing POWER_OFF_ON_HALT=1 in the update already queued", out)

    def test_nothing_to_do_is_judged_on_the_queued_update(self):
        # running 0, queued 1: enable has something to do, disable not
        self.firmware("[all]\nPOWER_OFF_ON_HALT=0\n")
        self.queue_file("[all]\nPOWER_OFF_ON_HALT=1\nTFTP_IP=10.0.0.1\n")
        rc, out, err = self.run_cmd(wp.disable)
        self.assertEqual(rc, 0, err)
        self.assertIn("POWER_OFF_ON_HALT is 1 already in the update already queued", out)
        self.assertIsNone(self.recorded())
        rc, out, err = self.run_cmd(wp.enable)
        self.assertEqual(rc, 0, err)
        self.assertNotIn("nothing to do", out)
        self.assertEqual(self.recorded()["argv"], ["set", "POWER_OFF_ON_HALT=0"])
        # running 1, queued 0: the other way round
        self.rec.unlink()
        self.firmware("[all]\nPOWER_OFF_ON_HALT=1\n")
        self.queue_file("[all]\nPOWER_OFF_ON_HALT=0\n")
        rc, out, err = self.run_cmd(wp.enable)
        self.assertIn("POWER_OFF_ON_HALT is 0 already in the update already queued", out)
        self.assertIsNone(self.recorded())

    def test_unusable_queued_file_falls_back_to_the_running_config(self):
        running = "[all]\nBOOT_UART=1\n"
        self.firmware(running)
        self.queue_file(rc=4)
        rc, out, err = self.run_cmd(wp.disable)
        self.assertEqual(rc, 0, err)
        self.assertIn("not a usable image", out)
        self.assertEqual(self.recorded()["config"], running)

    def test_unreadable_boot_partition_queues_nothing(self):
        self.firmware("[all]\nPOWER_OFF_ON_HALT=1\n")
        self.queue_file(rc=1)
        rc, out, err = self.run_cmd(wp.enable)
        self.assertEqual(rc, 1)
        self.assertIn("cannot read the queued update", err)
        self.assertIsNone(self.recorded())
        rc, out, err = self.run_cmd(wp.show)            # show still works
        self.assertEqual(rc, 0, err)
        self.assertIn("queued update: cannot read the queued update", out)

    def test_show_reports_the_queued_update(self):
        self.firmware("[all]\nPOWER_OFF_ON_HALT=0\n")
        rc, out, err = self.run_cmd(wp.show)
        self.assertNotIn("queued update", out)
        self.queue_file("[all]\nPOWER_OFF_ON_HALT=1\nWAIT_FOR_POWER_BUTTON=1\n")
        rc, out, err = self.run_cmd(wp.show)
        self.assertEqual(rc, 0, err)
        self.assertIn("boots by itself when power returns: yes", out)
        self.assertIn("queued update for the next boot", out)
        self.assertIn("boots by itself when power returns once it is applied: NO", out)

    def test_help_says_a_queued_update_is_kept(self):
        self.assertIn("change that update, so the settings it queues are kept", wp.__doc__)

    def test_the_mailbox_is_only_read(self):
        for config in ("", "[all]\nPOWER_OFF_ON_HALT=1\n", "[all]\nBOOT_UART=1\n"):
            self.firmware(config)
            for fn in (wp.show, wp.enable, wp.disable):
                self.run_cmd(fn)
        self.assertEqual(set(self.tags), {wp.TAG_GET_CONFIG})
        self.assertFalse(hasattr(wp, "TAG_SET_CONFIG"))
        self.assertFalse(hasattr(wp, "write_config"))
        self.assertNotIn("8084", TOOL.read_text().replace("_", ""))

    def test_no_mailbox_device(self):
        wp.mbox_call = self.saved[0]
        wp.VCIO_PATH = str(self.tmp / "no-vcio")
        rc, out, err = self.run_cmd(wp.show)
        self.assertEqual(rc, 1)
        self.assertIn("cannot query the firmware", err)


# The real pi5-netboot-config, run as a separate program the way
# pi5-wake-on-power runs it, on a synthetic image newer than a fake
# running bootloader, with a temporary directory as the boot partition.
NETBOOT = TOOL.parent / "pi5-netboot-config"
WRAPPER = r'''
import struct, sys
from importlib.machinery import SourceFileLoader
import importlib.util
from pathlib import Path
tool, img, boot, dt = sys.argv[1:5]
l = SourceFileLoader("nb", tool)
nb = importlib.util.module_from_spec(importlib.util.spec_from_loader("nb", l))
l.exec_module(nb)
nb.DT_BOOTLOADER = Path(dt)
nb.CACHE_DIR = Path(boot).parent / "cache"
nb.SEARCH_DIRS = []
nb.PROC_MOUNTS = "/nonexistent"
sys.exit(nb.main(["pi5-netboot-config", "--bin", img, "--boot", boot] + sys.argv[5:]))
'''


def load_netboot_tests():
    """make_image() from t-netboot-config.py: a synthetic 2 MiB image."""
    path = Path(__file__).resolve().parent / "t-netboot-config.py"
    l = SourceFileLoader("t_netboot_config", str(path))
    m = importlib.util.module_from_spec(importlib.util.spec_from_loader(l.name, l))
    l.exec_module(m)
    return m


class WithRealNetbootConfig(unittest.TestCase):
    RUNNING = "[all]\nBOOT_UART=1\nPOWER_OFF_ON_HALT=0\nBOOT_ORDER=0xf461\n"

    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.tmp = Path(self._tmp.name)
        self.boot = self.tmp / "boot"
        self.boot.mkdir()
        dt = self.tmp / "dt"
        dt.mkdir()
        (dt / "build-timestamp").write_bytes(struct.pack(">I", 1700000000))
        self.tn = load_netboot_tests()
        self.img = self.tmp / "pieeprom.bin"
        self.img.write_bytes(self.tn.make_image("ab", ts=1800000000))
        (self.tmp / "wrapper.py").write_text(WRAPPER)
        self.cmd = [sys.executable, "-B", str(self.tmp / "wrapper.py"), str(NETBOOT),
                    str(self.img), str(self.boot), str(dt)]
        self.saved = (wp.mbox_call, wp.NETBOOT_CMD)
        wp.NETBOOT_CMD = list(self.cmd)
        self.firmware(self.RUNNING)

    def tearDown(self):
        wp.mbox_call, wp.NETBOOT_CMD = self.saved
        self._tmp.cleanup()

    def firmware(self, config):
        raw = config.encode()
        wp.mbox_call = lambda tag, data=b"": (0x8000_0000, struct.pack("<I", len(raw)) + raw)

    def netboot(self, *args):
        return subprocess.run(self.cmd + list(args), capture_output=True, text=True)

    def wake(self, fn):
        out, err = io.StringIO(), io.StringIO()
        rc = 0
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            try:
                fn()
            except SystemExit as e:
                rc = e.code
        return rc, out.getvalue(), err.getvalue()

    def queued(self):
        nb = self.tn.nb
        return nb.read_bootconf((self.boot / "pieeprom.upd").read_bytes())

    def test_netboot_settings_survive_wake_on_power(self):
        r = self.netboot("enable", "192.168.1.42")
        self.assertEqual(r.returncode, 0, r.stderr)
        netboot = self.queued()
        self.assertIn("TFTP_IP=192.168.1.42\n", netboot)

        rc, out, err = self.wake(wp.disable)
        self.assertEqual(rc, 0, err)
        conf = self.queued()
        for kept in ("BOOT_ORDER=0xf124\n", "TFTP_IP=192.168.1.42\n", "TFTP_PREFIX=2\n"):
            self.assertIn(kept, conf)
        self.assertIn("POWER_OFF_ON_HALT=1\n", conf)

        # the queued update says 1 while the running configuration says 0:
        # enable has something to do
        rc, out, err = self.wake(wp.enable)
        self.assertEqual(rc, 0, err)
        self.assertNotIn("nothing to do", out)
        conf = self.queued()
        self.assertIn("POWER_OFF_ON_HALT=0\n", conf)
        self.assertIn("TFTP_IP=192.168.1.42\n", conf)
        rc, out, err = self.wake(wp.enable)
        self.assertIn("0 already in the update already queued", out)

        rc, out, err = self.wake(wp.show)
        self.assertEqual(rc, 0, err)
        self.assertIn("queued update for the next boot", out)

    def test_without_a_queued_update_the_running_config_is_used(self):
        rc, out, err = self.wake(wp.disable)
        self.assertEqual(rc, 0, err)
        self.assertEqual(self.queued(),
                         "[all]\nBOOT_UART=1\nPOWER_OFF_ON_HALT=1\nBOOT_ORDER=0xf461\n")
        r = self.netboot("cancel")
        self.assertEqual(r.returncode, 0, r.stderr)
        rc, out, err = self.wake(wp.enable)
        self.assertIn("0 already in the running configuration, and no update is queued", out)
        self.assertFalse((self.boot / "pieeprom.upd").exists())

    def test_queued_command(self):
        r = self.netboot("queued")
        self.assertEqual((r.returncode, r.stdout), (3, ""))
        self.netboot("set", "POWER_OFF_ON_HALT=1")
        r = self.netboot("queued")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(r.stdout, self.queued())
        (self.boot / "pieeprom.upd").write_bytes(b"junk")
        r = self.netboot("queued")
        self.assertEqual((r.returncode, r.stdout), (4, ""))
        self.assertIn("not a usable bootloader image", r.stderr)

    def test_config_option_says_it_replaces_a_queued_update(self):
        self.netboot("enable", "10.0.0.1")
        conf = self.tmp / "running.txt"
        conf.write_text(self.RUNNING)
        r = self.netboot("--config", str(conf), "set", "BOOT_UART=0")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("is replaced; none of its settings are kept", r.stderr)
        self.assertNotIn("TFTP_IP", self.queued())


if __name__ == "__main__":
    unittest.main(verbosity=1)
