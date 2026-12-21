#!/usr/bin/env python3
"""Exercise the Actions host driver without Docker or publishing anything."""
import hashlib
import os
from pathlib import Path
import runpy
import tempfile
import unittest
from unittest.mock import patch

driver = runpy.run_path(str(Path(__file__).with_name("llvm-chain.py")))
chain = driver["build"].__globals__


class LLVMChain(unittest.TestCase):
    def test_resume(self):
        names = driver["packages"]("libllvm,clang,lld,llvm,llvm-extra,libcxx")
        done = {driver["filename"](n, "x86_64") for n in names[:4]}
        self.assertEqual(driver["stages"](names, "x86_64", done), ["llvm-extra,libcxx", "", ""])
        self.assertEqual(driver["stages"](names, "aarch64", done),
                         ["libllvm,clang", "lld,llvm", "llvm-extra,libcxx"])
        self.assertEqual(driver["stages"](names[:4], "x86_64", done), ["", "", ""])
        self.assertEqual(driver["stages"](["llvm"], "x86_64", {"llvm-0-x86_64.jpkg"}),
                         ["llvm", "", ""])

    def test_resume_llvm22_after_core(self):
        names = ["libcxx22", "libllvm22", "clang22", "lld22", "llvm22-extra"]
        for arch in ("x86_64", "aarch64"):
            done = {driver["filename"](n, arch) for n in names[:2]}
            # The previous Clang and LLD packages share files with libllvm22.
            # A resume must select their new revisions, even with r1 in the pool.
            done.update(f"{n}-22.1.5-r1-{arch}.jpkg" for n in names[2:])
            self.assertEqual(driver["stages"](names, arch, done),
                             ["clang22,lld22", "llvm22-extra", ""])
            self.assertEqual(driver["prerequisites"](names, names[2:4], arch),
                             [driver["filename"](n, arch) for n in names[:2]])

    def test_prerequisites(self):
        names = ["libllvm", "clang", "lld", "llvm"]
        prior = driver["prerequisites"](names, ["clang", "llvm"], "x86_64")
        self.assertEqual(prior, [driver["filename"](n, "x86_64") for n in ("libllvm", "lld")])

    def test_inputs(self):
        for bad in ("", "llvm,", "llvm,llvm", "../llvm", "llvm *", "llvm\nclang"):
            with self.assertRaises(ValueError):
                driver["packages"](bad)

    def test_download_integrity(self):
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / "libllvm.jpkg"
            meta = {"size": 4, "digest": "sha256:" + hashlib.sha256(b"good").hexdigest()}
            for data in (b"", b"go", b"evil", b"good"):
                path.write_bytes(data)
                self.assertEqual(driver["verify"](path, meta), data == b"good")

    def test_publish_only_the_target(self):
        with tempfile.TemporaryDirectory() as root:
            out, pool, key = [Path(root) / n for n in ("out", "pool", "dummy")]
            out.mkdir()
            pool.mkdir()
            key.write_text("test")
            arch = "x86_64"
            names = ["libllvm", "clang"]
            targets = [driver["filename"](n, arch) for n in names]
            (out / targets[0]).write_bytes(b"stale")
            (out / "unrelated.jpkg").write_bytes(b"cache")
            uploaded = []

            def docker(args, check):
                i = len(uploaded)
                self.assertTrue(check)
                self.assertIn("PKG_INPUT=" + names[i], args)
                self.assertFalse((out / targets[i]).exists())
                if i:
                    self.assertTrue((pool / targets[i-1]).is_file())
                (out / targets[i]).write_bytes(b"fresh")

            with patch.dict(os.environ, JPKG_SIGN_KEY=str(key)), \
                 patch.dict(chain, OUTPUT=out, POOL=pool, upload=lambda f: uploaded.append(f.name)), \
                 patch("subprocess.run") as run:
                with self.assertRaises(RuntimeError):
                    driver["build"](names, arch)
                self.assertFalse(uploaded)
                run.side_effect = docker
                driver["build"](names, arch)
                self.assertEqual(uploaded, targets)


if __name__ == "__main__":
    unittest.main()
