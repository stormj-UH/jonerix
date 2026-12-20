#!/usr/bin/env python3
"""Pin both tested Jonerix dist archives across the split Rust packages."""
import argparse
import hashlib
import re
import tarfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
ARCHES = ("aarch64", "x86_64")
PACKAGES = ("rust", "rustdoc", "rustfmt")


def checked_archive(directory, version, arch):
    triple = f"{arch}-jonerix-linux-musl"
    prefix = f"rust-{version}-{triple}"
    archive = directory / f"{prefix}.tar.gz"
    # Accept only the pair from the corresponding native build.
    # Never pin a renamed upstream archive, LFS pointer or partial download.
    expected = archive.with_suffix(".gz.sha256").read_text().split()
    with archive.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    if expected != [digest, archive.name]:
        raise ValueError(f"checksum or filename mismatch for {archive.name}")
    required = {f"{prefix}/{path}" for path in (
        "rustc/bin/rustc", "rustc/bin/rustdoc", "cargo/bin/cargo",
        f"rust-std-{triple}/lib/rustlib/{triple}/lib/self-contained/libc.a",
    )}
    fmt = {f"{prefix}/{part}/bin/rustfmt" for part in ("rustfmt", "rustfmt-preview")}
    with tarfile.open(archive, "r|gz") as tar:
        for member in tar:
            if member.isfile() and member.size > 0:
                required.discard(member.name)
                fmt.discard(member.name)
    if required or len(fmt) == 2:
        raise ValueError(f"missing native components for {triple} in {archive.name}")
    return digest


def pin(root, archives):
    base = root / "packages/develop"
    version = re.search(r"^RUST_VERSION_PINNED=([0-9.]+)$",
                        (base / "rust/dist/build-dist.sh").read_text(), re.M)[1]
    changes = {}
    sums = {arch: checked_archive(archives, version, arch) for arch in ARCHES}
    if len(set(sums.values())) != 2:
        raise ValueError("the architectures have identical archives")
    for pkg in PACKAGES:
        path = base / pkg / "recipe.toml"
        text = path.read_text()
        if f'version = "{version}"' not in text.splitlines():
            raise ValueError(f"version mismatch in {path}")
        for arch, digest in sums.items():
            filename = f"rust-{version}-{arch}-jonerix-linux-musl.tar.gz"
            pending = f'PENDING_RUST_DIST_{version.replace(".", "_")}_{arch.upper()}_SHA256'
            pattern = rf'(FILE="{re.escape(filename)}"\n[ \t]*SHA=")({pending}|{digest})"'
            text, count = re.subn(pattern, rf'\g<1>{digest}"', text)
            if count != 1:
                raise ValueError(f"missing or conflicting {arch} pin in {path}")
        changes[path] = text
    for path, text in changes.items():
        if text != path.read_text():
            path.write_text(text)
    return sums


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archives", type=Path, help="directory with both tested .tar.gz and .sha256 files")
    for arch, digest in pin(ROOT, parser.parse_args().archives).items():
        print(arch, digest)
