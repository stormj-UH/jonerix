#!/usr/bin/env python3
"""GitHub Actions host driver for the split LLVM packages."""
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import time

ARCHES = ("x86_64", "aarch64")
POOL = Path("/tmp/jpkg-published")
OUTPUT = Path("/tmp/jpkg-output")


def packages(value):
    names = [name.strip() for name in value.split(",")]
    if len(set(names)) != len(names) or any(
        not re.fullmatch(r"[a-z0-9][a-z0-9+._-]*", name) for name in names
    ):
        raise ValueError("expected a comma-separated list of distinct package names")
    return names


def filename(name, arch):
    # Match the single-package path in ci-build-*.sh. Recipe shell blocks
    # aren't necessarily valid TOML, so only read the package header.
    for tier in ("core", "develop", "extra"):
        recipe = Path("packages", tier, name, "recipe.toml")
        if recipe.is_file():
            match = re.search(r'^version\s*=\s*"([^"/]+)"', recipe.read_text(), re.M)
            if match:
                return f"{name}-{match[1]}-{arch}.jpkg"
    raise ValueError(f"missing recipe or version for {name}")


def published():
    raw = subprocess.check_output([
        "gh", "release", "view", "packages", "--repo", os.environ["GITHUB_REPOSITORY"],
        "--json", "assets",
    ])
    return {a["name"]: a for a in json.loads(raw)["assets"]
            if a["state"] == "uploaded" and a["size"] > 0 and a["name"].endswith(".jpkg")}


def stages(names, arch, assets):
    pending = [name for name in names if filename(name, arch) not in assets]
    # Keep adjacent pairs for the full six-package chain. Longer custom
    # lists still run in order, spread as evenly as possible over three jobs.
    width = max(2, (len(pending) + 2) // 3)
    return [",".join(pending[i * width:(i + 1) * width]) for i in range(3)]


def plan(names, requested):
    assets = {} if os.environ["REBUILD"] == "true" else published()
    with open(os.environ["GITHUB_OUTPUT"], "a") as out:
        for arch in ARCHES:
            selected = names if requested in ("all", arch) else []
            groups = stages(selected, arch, assets)
            print(f"{arch}={json.dumps(groups)}", file=out)
            print(arch, groups)


def verify(path, asset):
    if not path.is_file() or path.stat().st_size != asset["size"]:
        return False
    digest = asset.get("digest")
    if not digest:
        return True  # Older release assets may only have a byte count.
    with path.open("rb") as src:
        return "sha256:" + hashlib.file_digest(src, "sha256").hexdigest() == digest


def prerequisites(requested, current, arch):
    # Earlier stages and skipped packages must all be present even though
    # the rolling INDEX still lists the previous versions.
    before = requested[:requested.index(current[-1])]
    return [filename(name, arch) for name in before if name not in current]


def download(arch, current):
    POOL.mkdir(exist_ok=True)
    wanted = {n: a for n, a in published().items() if n.endswith(f"-{arch}.jpkg")}
    for required in prerequisites(packages(os.environ["REQUESTED"]), current, arch):
        if required not in wanted:
            raise RuntimeError(f"missing dependency from earlier stage: {required}")
    if not wanted:
        raise RuntimeError(f"no published packages for {arch}")
    for attempt in range(3):
        # Each job has a fresh runner. Missing a previous job's output
        # would silently fall back to the compiler in the old INDEX.
        subprocess.run(["gh", "release", "download", "packages", "--repo",
                        os.environ["GITHUB_REPOSITORY"], "--pattern", f"*-{arch}.jpkg",
                        "--dir", str(POOL), "--skip-existing"], check=False)
        missing = []
        for name, asset in wanted.items():
            if not verify(POOL / name, asset):
                (POOL / name).unlink(missing_ok=True)
                missing.append(name)
        if not missing:
            print(f"Verified {len(wanted)} packages for {arch}")
            return
        print("Missing or invalid packages:", *missing, flush=True)
        if attempt < 2:
            time.sleep(15 * (attempt + 1))
    raise RuntimeError("incomplete build dependency pool")


def upload(path):
    for attempt in range(5):
        try:
            subprocess.run(["gh", "release", "upload", "packages", "--repo",
                            os.environ["GITHUB_REPOSITORY"], "--clobber", str(path)], check=True)
            return
        except subprocess.CalledProcessError:
            if attempt == 4:
                raise
            time.sleep(30 * 2**attempt)


def build(names, arch):
    key = os.environ["JPKG_SIGN_KEY"]
    if not Path(key).stat().st_size:
        raise ValueError("empty signing key")
    for name in names:
        target = OUTPUT / filename(name, arch)
        print(f"Building {target.name}", flush=True)
        # Never mistake an earlier package's downloaded dependency for
        # this step's output. jpkg update also purges unindexed cache files.
        target.unlink(missing_ok=True)
        signature = Path(str(target) + ".sig")
        signature.unlink(missing_ok=True)
        options = ["docker", "run", "--rm", "--privileged", "--entrypoint", "",
                   "-v", f"{Path.cwd()}:/workspace", "-w", "/workspace",
                   "-v", f"{OUTPUT}:/var/cache/jpkg", "-v", f"{POOL}:/var/cache/jpkg-published",
                   "-v", "/tmp/jpkg-bin:/jpkg-bin", "-v", "/tmp/sccache:/bin/sccache:ro",
                   "-v", "/tmp/sccache-cache:/var/cache/sccache", "-v", f"{key}:{key}:ro",
                   "-e", f"JPKG_SIGN_KEY={key}", "-e", f"PKG_INPUT={name}",
                   "-e", "REBUILD_INPUT=true", "-e", "SCCACHE_DIR=/var/cache/sccache",
                   "-e", "SCCACHE_IDLE_TIMEOUT=0", "-e", "CMAKE_C_COMPILER_LAUNCHER=sccache",
                   "-e", "CMAKE_CXX_COMPILER_LAUNCHER=sccache"]
        if arch == "x86_64":
            options.extend(["-e", "LLVM_BUILD_JOBS=2", "-e", "BUILD_JOBS=2"])
        subprocess.run(options + ["ghcr.io/stormj-uh/jonerix:builder", "/bin/sh",
                                  f"/workspace/scripts/ci-build-{arch}.sh"], check=True)
        if not target.is_file() or not target.stat().st_size:
            raise RuntimeError(f"build produced no {target.name}")
        upload(target)
        if signature.is_file():
            upload(signature)
        shutil.move(str(target), POOL / target.name)
        print(f"Published {target.name}", flush=True)


def main():
    arch = os.environ["ARCH"]
    task = sys.argv[1]
    if os.environ["GITHUB_REF"] != "refs/heads/main":
        raise ValueError("only main can publish packages")
    if arch not in ARCHES and not (task == "plan" and arch == "all"):
        raise ValueError("invalid build architecture")
    names = packages(os.environ["PACKAGES"])
    if task == "plan":
        plan(names, arch)
    elif task == "download":
        download(arch, names)
    elif task == "build":
        build(names, arch)
    else:
        raise ValueError("invalid LLVM chain step")


if __name__ == "__main__":
    main()
