#!/usr/bin/env python3
"""Find remaining LibreSSL 4.0 libraries and consumers in a verified INDEX and package pool."""
import argparse
import hashlib
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import tempfile
import tomllib

OLD = (b"libcrypto.so.55", b"libssl.so.58", b"libtls.so.31")
ARCHES = ("aarch64", "x86_64")
OLD_NAMES = tuple(lib.decode() for lib in OLD)
BRIDGE_FILES = {"lib/" + lib + ".0.0" for lib in OLD_NAMES}


def legacy_path(path):
    base = Path(path).name
    return any(base == lib or base.startswith(lib + ".") for lib in OLD_NAMES)


def consumers(pkg, name, readelf, allow_bridge=False):
    # Never unpack package paths or run a binary.
    with pkg.open("rb", buffering=0) as stream:
        if stream.read(8) != b"JPKG\0\1\0\0":
            raise ValueError(f"invalid package header in {pkg}")
        size = int.from_bytes(stream.read(4), "little")
        if not 0 < size <= 16 * 1024 * 1024:
            raise ValueError(f"invalid metadata size in {pkg}")
        stream.seek(12 + size)
        with subprocess.Popen(["zstd", "-dc"], stdin=stream, stdout=subprocess.PIPE) as src:
            with tarfile.open(fileobj=src.stdout, mode="r|") as tar:
                for entry in tar:
                    if not allow_bridge and (legacy_path(entry.name) or
                                             (entry.linkname and legacy_path(entry.linkname))):
                        raise ValueError(f"obsolete LibreSSL file or link in {pkg}: {entry.name}")
                    if not entry.isfile() or entry.size < 4:
                        continue
                    f = tar.extractfile(entry)
                    if f.read(4) != b"\x7fELF":
                        continue
                    if (allow_bridge and name == "libressl" and
                            entry.name.removeprefix("./") in BRIDGE_FILES):
                        # Only the three temporary providers themselves are exempt.
                        continue
                    data = f.read()
                    if not any(soname in data for soname in OLD):
                        continue
                    with tempfile.NamedTemporaryFile() as elf:
                        elf.write(b"\x7fELF")
                        elf.write(data)
                        elf.flush()
                        dynamic = subprocess.check_output([readelf, "-d", elf.name])
                    for lib in re.findall(rb"\(NEEDED\).*?\[([^]]+)\]", dynamic):
                        if lib in OLD:
                            yield entry.name, lib.decode()
            while src.stdout.read(65536):
                pass
            if src.wait():
                raise ValueError(f"corrupt compressed payload in {pkg}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("index", type=Path, help="uncompressed, previously verified INDEX")
    parser.add_argument("pools", nargs="+", type=Path, help="directories of .jpkg archives")
    parser.add_argument("--allow-bridge", action="store_true",
                        help="check consumers only for a historical bridge index")
    args = parser.parse_args()
    readelf = shutil.which("llvm-readelf") or shutil.which("readelf")
    if not readelf:
        parser.error("install llvm-readelf or readelf")
    with args.index.open("rb") as f:
        index = tomllib.load(f)
    counts = dict.fromkeys(ARCHES, 0)
    blocked = set()
    for key, row in index.items():
        if key == "meta":
            continue
        arch = row["arch"]
        name = key.removesuffix("-" + arch)
        version = row["version"]
        if arch not in counts or name == key or "/" in name + version:
            raise ValueError(f"bad index entry {key}")
        filename = f"{name}-{version}-{arch}.jpkg"
        pkg = next((pool / filename for pool in args.pools if (pool / filename).is_file()), None)
        if not pkg:
            raise FileNotFoundError(filename)
        with pkg.open("rb") as f:
            if hashlib.file_digest(f, "sha256").hexdigest() != row["sha256"]:
                raise ValueError(f"INDEX checksum mismatch for {pkg}")
        for path, soname in consumers(pkg, name, readelf, args.allow_bridge):
            print(filename, path, soname)
            blocked.add((name, arch))
        counts[arch] += 1
    if not all(counts.values()):
        raise ValueError("expected packages for both architectures")
    print(f"Scanned {counts}, {len(blocked)} packages still use LibreSSL 4.0")
    return int(bool(blocked))


if __name__ == "__main__":
    raise SystemExit(main())
