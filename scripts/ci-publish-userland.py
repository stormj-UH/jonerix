#!/usr/bin/env python3
"""Publish a large signed batch within the Actions API budget."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import time
import tomllib


def inventory(root, manifest):
    batch = set(manifest.read_text().splitlines())
    current = {}
    replacements = set()
    for key, pkg in tomllib.loads((root / "INDEX").read_text()).items():
        if key == "meta":
            continue
        arch = pkg["arch"]
        name = key.removesuffix("-" + arch)
        filename = f"{name}-{pkg['version']}-{arch}.jpkg"
        current[filename] = "sha256:" + pkg["sha256"]
        if filename in batch:
            replacements.add((name, arch))
    if not batch or batch - current.keys():
        raise ValueError("some built packages are absent from the new index")
    stale = root / ".stale-assets"
    obsolete = set(stale.read_text().splitlines()) if stale.exists() else set()
    for asset in obsolete:
        if asset in current or Path(asset).name != asset:
            raise ValueError(f"unsafe deletion {asset}")
        with (root / asset).open("rb") as stream:
            if stream.read(8) != b"JPKG\0\1\0\0":
                raise ValueError(asset)
            size = int.from_bytes(stream.read(4), "little")
            if not 0 < size <= 16 * 1024 * 1024:
                raise ValueError(asset)
            pkg = tomllib.loads(stream.read(size).decode())["package"]
        # Early x86_64 packages omitted arch, as in gen-index.sh.
        pkg.setdefault("arch", "x86_64")
        prefix, suffix = pkg["name"] + "-", "-" + pkg["arch"] + ".jpkg"
        if (asset != prefix + pkg["version"] + suffix or
                (pkg["name"], pkg["arch"]) not in replacements):
            raise ValueError(f"no replacement in this batch for {asset}")
    return batch, current, obsolete


def assets():
    data = json.loads(subprocess.check_output([
        "gh", "api", "repos/" + os.environ["GITHUB_REPOSITORY"] + "/releases/tags/packages"]))
    return {a["name"]: a for a in data["assets"]}


def digest(path):
    with path.open("rb") as stream:
        return "sha256:" + hashlib.file_digest(stream, "sha256").hexdigest()


def check(remote, expected):
    for name, value in expected.items():
        asset = remote.get(name, {})
        if asset.get("digest") != value or asset.get("state") != "uploaded":
            raise ValueError(f"unverified release asset {name}")


def publish(mode, root, manifest):
    batch, current, obsolete = inventory(root, manifest)
    remote = assets()
    if mode == "stage":
        check(remote, {n: h for n, h in current.items() if n not in batch})
        for name in batch:
            if digest(root / name) != current[name]:
                raise ValueError(name)
        for attempt in range(3):
            missing = sorted(batch - remote.keys())
            check(remote, {n: current[n] for n in batch & remote.keys()})
            if not missing:
                break
            for i in range(0, len(missing), 6):
                files = [root / n for n in missing[i:i + 6]]
                if subprocess.call(["gh", "release", "upload", "packages", *files]):
                    break
            time.sleep(5)
            remote = assets()
        check(remote, current)
        print(f"Verified {len(current)} packages before index publication")
    elif mode == "prune":
        check(remote, current)
        check(remote, {n: digest(root / n) for n in ("INDEX.zst", "INDEX.zst.sig")})
        check(remote, {n: digest(root / n) for n in obsolete & remote.keys()})
        base = "repos/" + os.environ["GITHUB_REPOSITORY"] + "/releases/assets/"
        for name in sorted(obsolete | {n + ".sig" for n in obsolete}):
            if name in remote:
                subprocess.run(["gh", "api", "--method", "DELETE", base + str(remote[name]["id"])],
                               check=True)
        remote = assets()
        check(remote, current)
        if {n for n in remote if n.endswith(".jpkg")} != current.keys():
            raise ValueError("release and index differ")
        print(f"Verified {len(current)} packages after cleanup")
    else:
        raise ValueError(mode)


if __name__ == "__main__":
    publish(sys.argv[1], Path("/tmp/jpkg-index"), Path("/tmp/published-assets/toolchain"))
