#!/usr/bin/env python3
"""Require both complete native package sets before signing or publishing."""
from pathlib import Path
import re
import sys
import tomllib

HERE = Path(__file__).resolve().parent
NAMES = ("musl zlib toybox ca-certificates libressl-libs libressl libnghttp2 "
         "libcurl curl rust rustdoc rustfmt jonerix-keys jpkg").split()


CONSUMERS = ("nloxide libngtcp2 hostapd wpa_supplicant openntpd unbound nginx "
             "sudo libarchive valkey python3 ruby erlang").split()
USERLAND = [name for line in (HERE / "userland-groups.txt").read_text().splitlines()
            for name in line.split()[1:]]
BATCHES = {
    "userland": USERLAND,
    "zsh": ["zsh"],
    "readlineoxide": ["readlineoxide"],
    "inhouse": ["jfsck", "reforger", "m4oxide", "jmake", "readlineoxide"],
    "toolchain": NAMES,
    "tls-consumers": CONSUMERS,
    "tls-retire": ["libressl"],
    "runtime": ["jpkg", "go", "zstd", "sqlite", "nodejs"],
}


def check(directory, batch="toolchain"):
    pins = dict(re.findall(r"^require_package_version (\S+) (\S+)$",
                           (HERE / "check-builder-toolchain.sh").read_text(), re.M))
    names = BATCHES[batch]
    arches = {name: ("x86_64", "aarch64") for name in names}
    if len(arches) != len(names):
        raise ValueError("duplicate package in batch")
    if batch not in ("toolchain", "runtime"):
        for name in names:
            recipe, = (HERE.parent / "packages").glob(f"*/{name}/recipe.toml")
            restriction = re.search(r'^arch = "([^"]+)"', recipe.read_text(), re.M)
            if restriction:
                if restriction[1] not in arches[name]:
                    raise ValueError(f"unknown architecture for {name}")
                arches[name] = (restriction[1],)
            pins[name] = re.search(r'^version = "([^"]+)"', recipe.read_text(), re.M)[1]
        if batch == "tls-retire" and pins["libressl"] == "4.4.1":
            raise ValueError("the compatibility recipe is still active")
    expected = {f"{name}-{pins[name]}-{arch}.jpkg": (name, pins[name], arch)
                for name in names for arch in arches[name]}
    found = {p.name for p in directory.iterdir()}
    if found != expected.keys():
        raise ValueError(f"missing {sorted(expected.keys() - found)}, unexpected {sorted(found - expected.keys())}")
    for filename, identity in expected.items():
        path = directory / filename
        if path.is_symlink() or not path.is_file():
            raise ValueError(f"invalid file {filename}")
        with path.open("rb") as stream:
            if stream.read(8) != b"JPKG\x00\x01\x00\x00":
                raise ValueError(f"invalid header in {filename}")
            size = int.from_bytes(stream.read(4), "little")
            if not 0 < size <= 16 * 1024 * 1024:
                raise ValueError(f"invalid metadata size in {filename}")
            meta = tomllib.loads(stream.read(size).decode())
            pkg = meta["package"]
            if tuple(pkg[k] for k in ("name", "version", "arch")) != identity:
                raise ValueError(f"mislabeled package {filename}")
            if not stream.read(1) or "signature" in meta:
                raise ValueError(f"expected an unsigned package with a payload in {filename}")
    return sorted(found)


if __name__ == "__main__":
    for asset in check(Path(sys.argv[1]), *sys.argv[2:]):
        print(asset)
