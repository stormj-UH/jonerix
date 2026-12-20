#!/usr/bin/env python3
"""Make disposable regular-file fixtures with installed reference utilities."""

from contextlib import chdir
from pathlib import Path
import struct
import subprocess
import sys
import tempfile


def output(*args):
    return subprocess.check_output(args)


def words(*values):
    return struct.pack(">" + "I" * len(values), *values)


def fat_images(out):
    Path("data").write_bytes(b"payload" + bytes(range(256)) * 8)
    output("mkfs.fat", "-C", "-F", "32", "fat", "40960")
    output("mmd", "-i", "fat", "::DIR")
    for dest in ("::DIR/FILE", "::LIVE.BIN"):
        output("mcopy", "-i", "fat", "data", dest)
    image = bytearray(Path("fat").read_bytes())
    width = int.from_bytes(image[11:13], "little")
    reserved = int.from_bytes(image[14:16], "little")
    fat_size = int.from_bytes(image[36:40], "little")
    root = (reserved + image[16] * fat_size) * width
    assert image[root:root+3] == b"DIR" and image[root+32:root+36] == b"LIVE"
    # End-of-directory and deleted-entry markers each hide allocated chains.
    for marker in (0, 229):
        image[root] = marker
        (out / f"fat{marker}").write_bytes(image)


def indexed_directory(out):
    folder = Path("seed/htree")
    (folder / "empty").mkdir(parents=True)
    for i in range(600):
        (folder / f"f{i}").write_bytes(b"document")
    output("mke2fs", "-q", "-F", "-t", "ext4", "-O", "metadata_csum,dir_index",
           "-d", "seed", "dir", "32M")
    rc = subprocess.run(["e2fsck", "-fyD", "dir"], stdout=subprocess.DEVNULL).returncode
    if rc not in (0, 1):
        raise RuntimeError(f"e2fsck -D failed ({rc})")
    stat = output("debugfs", "-R", "stat /htree", "dir").decode()
    assert int(stat.split("Flags: ")[1].split()[0], 16) & 0x1000, stat
    output("e2fsck", "-fn", "dir")
    (out / "dir").write_bytes(Path("dir").read_bytes())


def journal_image(out):
    output("mke2fs", "-q", "-F", "-b", "1024", "-t", "ext4",
           "-O", "^metadata_csum,^64bit,^orphan_file", "ext", "32M")
    image = bytearray(Path("ext").read_bytes())

    def offset(n):
        return int(output("debugfs", "-R", f"bmap <8> {n}", "ext").strip()) * 1024

    def block(n, data):
        pos = offset(n)
        image[pos:pos+1024] = data.ljust(1024, b"\x00")

    sb = offset(0)
    magic = 0xc03b3998
    assert image[sb:sb+8] == words(magic, 4)
    image[1024+96] |= 4  # needs recovery
    image[sb+24:sb+32] = words(7, 1)
    image[sb+36:sb+48] = words(1, 0, 0)  # COMPAT_CHECKSUM
    block(1, words(magic, 1, 7, 31000, 8) + image[sb+48:sb+64])
    block(2, b"corrupt payload")
    block(3, words(magic, 2, 7) + bytes([1, 4, 0, 0]) + words(0xdeadbeef))
    (out / "journal").write_bytes(image)


if __name__ == "__main__":
    dest = Path(sys.argv[1]).resolve()
    dest.mkdir(exist_ok=False)
    with tempfile.TemporaryDirectory() as temp:
        with chdir(temp):
            fat_images(dest)
            indexed_directory(dest)
            journal_image(dest)
