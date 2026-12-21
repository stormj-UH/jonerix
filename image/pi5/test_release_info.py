"""Check Pi image, netboot and direct install release metadata offline."""
import io
import runpy
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from release_info import seed_release

REPO = Path(__file__).resolve().parents[2]
LOCAL = (REPO / "config/defaults/etc/os-release").read_bytes()
VERSION = next(line.split("=")[1] for line in LOCAL.decode().splitlines() if line.startswith("VERSION_ID="))


class PiRelease(unittest.TestCase):
    def test_installer_has_package_manager(self):
        module = runpy.run_path(str(REPO / "image/pi5/build-netboot-rootfs.py"))
        for minimal in (True, False):
            packages = module["resolve_packages"]("", minimal)
            self.assertEqual(packages.count("jpkg"), 1)
        direct = (REPO / "install/pi5-install.sh").read_text()
        required = direct.split('MANDATORY_PACKAGES="', 1)[1].split('"', 1)[0]
        self.assertIn("jpkg", required.split())

    def test_rolling_and_current(self):
        with tempfile.TemporaryDirectory() as tmp, patch("urllib.request.urlopen") as fetch:
            root = Path(tmp)
            for tag in ("packages", "v" + VERSION):
                seed_release(root, tag)
                self.assertEqual((root / "etc/os-release").read_bytes(), LOCAL)
            fetch.assert_not_called()

    def test_historical(self):
        with tempfile.TemporaryDirectory() as tmp, patch("urllib.request.urlopen") as fetch:
            root = Path(tmp)
            old = b"ID=jonerix\nVERSION_ID=1.2.4e\n"
            fetch.return_value = io.BytesIO(old)
            seed_release(root, "v1.2.4e")
            self.assertEqual((root / "etc/os-release").read_bytes(), old)
            fetch.return_value = io.BytesIO(LOCAL)
            with self.assertRaises(ValueError):
                seed_release(root, "v1.2.4e")
            self.assertEqual((root / "etc/os-release").read_bytes(), old)

    def test_direct_install(self):
        path = REPO / "install/pi5-install.sh"
        script = path.read_text().split("_seed_release() {", 1)[1].split("\n}", 1)[0]
        with tempfile.TemporaryDirectory() as tmp:
            dest = Path(tmp) / "etc"
            dest.mkdir()
            for tag in ("packages", "v" + VERSION, "v1.2.4e"):
                cmd = ('set -eu\nWORK=$1; ROOT_MNT=$1; GH_RAW=unused; RELEASE_TAG=$2\n'
                       'die() { exit 3; }\ncurl() { return 1; }\n_seed_release() {' +
                       script + '\n}\n_seed_release')
                status = subprocess.run(["sh", "-c", cmd, path, tmp, tag]).returncode
                self.assertEqual(status, 3 if tag == "v1.2.4e" else 0)
                self.assertEqual((dest / "os-release").read_bytes(), LOCAL)


if __name__ == "__main__":
    unittest.main()
