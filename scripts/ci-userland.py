#!/usr/bin/env python3
"""Build native userland groups in isolated, offline Jonerix containers."""
from pathlib import Path
import os
import platform
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parent.parent
ARCH = platform.machine()
GROUPS = {}
for line in (ROOT / "scripts/userland-groups.txt").read_text().splitlines():
    group, *names = line.split()
    GROUPS[group] = names
PACKAGES = [n for names in GROUPS.values() for n in names]
if len(PACKAGES) != len(set(PACKAGES)):
    raise ValueError("duplicate userland package")

# Signed packages that are missing or out of date in older builder images.
PREREQS = ("jmake m4oxide reforger byacc jonerix-headers onetrueawk pixman "
           "seatd mtdev hwdata-stub xkeyboard-config snooze openssh-sftp-server").split()
PROBES = "base cmake git go misc net raspi shadow tools utils uutils ui font container ctr markers".split()


def recipe(name):
    path, = (ROOT / "packages").glob(f"*/{name}/recipe.toml")
    return path


def field(name, key):
    match = re.search(r'^' + key + r'\s*=\s*"([^"]+)"', recipe(name).read_text(), re.M)
    return match[1] if match else None


def dependencies(name, key):
    # Several historical recipe commands use escapes outside strict TOML.
    text = recipe(name).read_text().split("[depends]")[-1]
    m = re.search(r'^' + key + r'\s*=\s*\[([^\]]*)\]', text, re.M)
    return re.findall(r'"([^"]+)"', m[1]) if m else []


def plan(group, arch):
    # XZ uses the builder's CMake to break the XZ -> CMake -> XZ cycle.
    ready = set() if group == "foundation" else set(GROUPS["foundation"])
    for name in GROUPS[group]:
        if field(name, "arch") not in (None, arch):
            continue
        seen = {name}
        install = []

        def visit(dep):
            if dep in seen:
                return
            seen.add(dep)
            if dep in PACKAGES:
                if (name, dep) == ("xz", "cmake"):
                    return
                if dep not in ready:
                    raise ValueError(f"{name} needs {dep} before it can build")
                for child in dependencies(dep, "runtime"):
                    visit(child)
                install.append(f"/built/{dep}-{field(dep, 'version')}-{arch}.jpkg")
            elif dep in PREREQS and dep not in ("jmake", "byacc", "m4oxide", "reforger"):
                for child in dependencies(dep, "runtime"):
                    visit(child)
                install.append(f"/pool/{dep}-{field(dep, 'version')}-{arch}.jpkg")

        if name != "onetrueawk":
            visit("onetrueawk")
        for dep in dependencies(name, "build"):
            visit(dep)
        yield name, install
        ready.add(name)


def fetch(pool):
    args = ["gh", "release", "download", "packages", "--dir", str(pool)]
    for dep in PREREQS:
        # The bootstrap awk is from rolling, which still has the old revision.
        version = "[0-9]*" if dep == "onetrueawk" else field(dep, "version")
        args += ["--pattern", f"{dep}-{version}-{ARCH}.jpkg"]
    subprocess.run(args, check=True)


def run(mode, pool, built, out):
    if ARCH not in ("x86_64", "aarch64") or ARCH != os.environ["ARCH"]:
        raise ValueError("expected a native runner")
    if mode == "fetch":
        fetch(pool)
        return
    builder = os.environ["BUILDER"]
    args = ["docker", "run", "--rm", "--network", "none", "--entrypoint", "/bin/sh",
            "-v", f"{ROOT}:/workspace:ro", "-v", f"{pool}:/pool:ro"]
    if mode == "test":
        for probe in PROBES:
            print(f"Testing {probe} on {ARCH}", flush=True)
            subprocess.run([*args, "-v", f"{built}:/out/{ARCH}:ro", builder,
                            f"/workspace/scripts/userland-tests/{probe}.sh"], check=True)
        return
    # Keep previous outputs read-only while executing the next recipe.
    out.mkdir(parents=True, exist_ok=True)
    built.mkdir(parents=True, exist_ok=True)
    for name, deps in plan(mode, ARCH):
        path = recipe(name).parent.relative_to(ROOT)
        print(f"Building {name} on {ARCH}", flush=True)
        filename = f"{name}-{field(name, 'version')}-{ARCH}.jpkg"
        subprocess.run([*args, "-v", f"{built}:/built:ro", "-v", f"{out}:/out",
                        "-w", "/workspace", builder, "/workspace/scripts/ci-build-userland.sh",
                        ARCH, str(path), *deps], check=True)
        (out / filename).rename(built / filename)
    for name, _ in plan(mode, ARCH):
        filename = f"{name}-{field(name, 'version')}-{ARCH}.jpkg"
        (built / filename).rename(out / filename)


if __name__ == "__main__":
    run(sys.argv[1], Path("/tmp/pool"), Path("/tmp/built"), Path("/tmp/out"))
