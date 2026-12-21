#!/usr/bin/env python3
"""Check the rolling package set before any image tags are updated."""
from pathlib import Path
import re
import sys
import runpy
import tomllib


REQUIRED_DEPS = {
    "jpkg": {"jonerix-keys"},
    "libressl": {"libressl-libs"},
    "libcurl": {"libressl-libs", "libnghttp2", "zlib"},
    "curl": {"libcurl", "libressl-libs"},
    "rust": {"musl", "libcurl", "libressl-libs", "ca-certificates"},
}


def missing_pins(index, toolchain):
    pins = re.findall(r'^require_package_version (\S+) (\S+)$', toolchain, re.M)
    required = set(REQUIRED_DEPS).union(*REQUIRED_DEPS.values(), {"toybox"})
    missing = required - dict(pins).keys()
    if missing:
        raise ValueError(f"missing builder pins for {sorted(missing)}")
    for arch in ("aarch64", "x86_64"):
        for name, want in pins:
            entry = index.get(f"{name}-{arch}", {})
            if entry.get("version") != want or entry.get("arch") != arch:
                yield f"{name} {want} for {arch}"
            elif name in REQUIRED_DEPS:
                dependencies = entry.get("depends", [])
                if not isinstance(dependencies, list) or not all(isinstance(d, str) for d in dependencies):
                    raise ValueError(f"invalid dependency list for {name}-{arch}")
                for dep in sorted(REQUIRED_DEPS[name].difference(dependencies)):
                    yield f"{name} dependency on {dep} for {arch}"


def missing_batch(index, group):
    base = Path(__file__).resolve().parent
    for name in runpy.run_path(str(base / "check-toolchain-batch.py"))["BATCHES"][group]:
        recipe, = (base.parent / "packages").glob(f"*/{name}/recipe.toml")
        version = re.search(r'^version = "([^"]+)"', recipe.read_text(), re.M)[1]
        for arch in ("aarch64", "x86_64"):
            entry = index.get(f"{name}-{arch}", {})
            if entry.get("version") != version or entry.get("arch") != arch:
                yield f"{name} {version} for {arch}"
            elif group == "tls-consumers" and name not in ("nloxide", "sudo") and "libressl-libs" not in entry.get("depends", []):
                yield f"{name} dependency on libressl-libs for {arch}"


def missing_consumers(index):
    return missing_batch(index, "tls-consumers")


def main():
    with Path(sys.argv[1]).open("rb") as stream:
        index = tomllib.load(stream)
    if not index.get("meta", {}).get("timestamp"):
        raise ValueError("missing INDEX timestamp")
    pins = Path(__file__).with_name("check-builder-toolchain.sh").read_text()
    missing = list(missing_pins(index, pins)) + list(missing_consumers(index))
    missing.extend(missing_batch(index, "inhouse"))
    if missing:
        print("Waiting for the rolling INDEX to include " + ", ".join(missing), file=sys.stderr)
        return 10
    return 0


if __name__ == "__main__":
    sys.exit(main())
