"""Install the OS identity for the package set used by a Pi build."""

from pathlib import Path
import re
import urllib.request


def seed_release(root: Path, tag: str) -> None:
    source = Path(__file__).resolve().parents[2] / "config/defaults/etc/os-release"
    data = source.read_bytes()
    if tag != "packages":
        if not re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+[a-z]?", tag):
            raise ValueError(f"invalid OS release tag {tag!r}")
        expected = b"VERSION_ID=" + tag[1:].encode()
        if expected not in data.splitlines():
            url = f"https://raw.githubusercontent.com/stormj-UH/jonerix/{tag}/config/defaults/etc/os-release"
            with urllib.request.urlopen(url, timeout=30) as response:
                data = response.read(16384)
        if expected not in data.splitlines():
            raise ValueError(f"os-release does not match {tag}")
    if b"ID=jonerix" not in data.splitlines() or not re.search(rb"^VERSION_ID=[0-9]+\.[0-9]+\.[0-9]+[a-z]?$", data, re.M):
        raise ValueError("invalid jonerix os-release")
    target = root / "etc/os-release"
    target.parent.mkdir(parents=True, exist_ok=True)
    if target.is_symlink():
        raise ValueError(f"unexpected symlink at {target}")
    target.write_bytes(data)
    target.chmod(0o644)
