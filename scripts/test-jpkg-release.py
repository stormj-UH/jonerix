#!/usr/bin/env python3
"""Offline regression tests for the signed repository and image handoff."""
import hashlib
import io
import tarfile
from pathlib import Path
import os
import re
import runpy
import struct
import subprocess
import tempfile
import tomllib
import unittest

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
WORKFLOWS = ROOT / ".github" / "workflows"
PINS = (HERE / "check-builder-toolchain.sh").read_text()
missing_pins = runpy.run_path(str(HERE / "check-image-index.py"))["missing_pins"]


class Packaging(unittest.TestCase):
    def test_image_release(self):
        with tempfile.TemporaryDirectory() as temp:
            work = Path(temp)
            (work / "config/defaults/etc").mkdir(parents=True)
            (work / "config/defaults/etc/os-release").write_text("VERSION_ID=1.2.5\n")
            gh = work / "gh"
            gh.write_text('#!/bin/sh\n[ "$2" = repos/test/repo/commits/v1.2.5 ] && echo expected\n')
            gh.chmod(0o755)
            output = work / "output"

            def run(frozen, sha="expected", ref="refs/heads/main"):
                output.write_text("")
                env = dict(os.environ, PATH=f"{work}:{os.environ['PATH']}",
                           FROZEN=frozen, GITHUB_OUTPUT=str(output), GITHUB_SHA=sha,
                           GITHUB_REF=ref, GITHUB_REPOSITORY="test/repo")
                result = subprocess.run(["sh", HERE / "image-release.sh"], env=env, cwd=work)
                return result.returncode, output.read_text()

            self.assertEqual(run("false"), (0, "version=1.2.5\nrelease=packages\nsuffix=\n"))
            self.assertEqual(run("true"), (0, "version=1.2.5\nrelease=v1.2.5\nsuffix=-v1.2.5\n"))
            for result, data in (run("true", "wrong"), run("true", ref="refs/heads/other")):
                self.assertNotEqual(result, 0)
                self.assertEqual(data, "")

    def setUp(self):
        self.index = {}
        for pkg, ver in re.findall(r"^require_package_version (\S+) (\S+)$", PINS, re.M):
            recipe, = (ROOT / "packages").glob(f"*/{pkg}/recipe.toml")
            self.assertIn(f'version = "{ver}"', recipe.read_text().splitlines())
            deps = tomllib.loads(recipe.read_text().rsplit("[depends]", 1)[1])["runtime"]
            for arch in ("aarch64", "x86_64"):
                self.index[f"{pkg}-{arch}"] = dict(version=ver, arch=arch, depends=deps)

    def test_both_architectures_must_be_ready(self):
        self.assertFalse(list(missing_pins(self.index, PINS)))
        for arch in ("aarch64", "x86_64"):
            for name in ("jpkg", "jonerix-keys", "musl", "rust", "rustdoc", "rustfmt", "libllvm", "libcxx"):
                key = f"{name}-{arch}"
                incomplete = self.index.copy()
                incomplete.pop(key)
                self.assertTrue(list(missing_pins(incomplete, PINS)))
            for pkg, dep in (("rust", "libcurl"), ("rust", "libressl-libs"), ("rust", "ca-certificates"),
                             ("libcurl", "libressl-libs"), ("curl", "libcurl"), ("libressl", "libressl-libs")):
                key = f"{pkg}-{arch}"
                entry = dict(self.index[key])
                entry["depends"] = [d for d in entry["depends"] if d != dep]
                self.assertIn(f"{pkg} dependency on {dep} for {arch}",
                              list(missing_pins({**self.index, key: entry}, PINS)))
            key = f"jpkg-{arch}"
            for change in (dict(version="2.2.13"), dict(depends=[]), dict(arch="wrong")):
                old = {**self.index, key: {**self.index[key], **change}}
                self.assertTrue(list(missing_pins(old, PINS)))
            invalid = {**self.index, key: {**self.index[key], "depends": "jonerix-keys"}}
            with self.assertRaises(ValueError):
                list(missing_pins(invalid, PINS))

    def test_unchanged_key_and_bootstrap_order(self):
        keys = ROOT / "packages/core/jonerix-keys"
        public = (keys / "keys/jonerix.pub").read_bytes()
        self.assertEqual(len(public), 32)
        self.assertEqual(public, (ROOT / "config/defaults/etc/jpkg/keys/jonerix.pub").read_bytes())
        self.assertIn(hashlib.sha256(public).hexdigest(), (keys / "recipe.toml").read_text())
        minimal = re.search(r'^MINIMAL_PKGS="(.*)"', (HERE / "ci-full-bootstrap.sh").read_text(), re.M)
        for order in ((HERE / "build-order.txt").read_text().splitlines(), minimal[1].split()):
            self.assertEqual(order.count("jonerix-keys"), 1)
            self.assertLess(order.index("jonerix-keys"), order.index("jpkg"))
            chain = ["libressl-libs", "libressl", "libnghttp2", "libcurl", "curl"]
            self.assertEqual([item for item in order if item in chain], chain)

    def test_transition_recipes(self):
        # These two recipes declare LibreSSL but have no old ELF dependency.
        legacy = {"dropbear": "2026.94", "libevent": "2.1.12-stable"}
        for recipe in (ROOT / "packages").glob("*/*/recipe.toml"):
            text = recipe.read_text()
            version = re.search(r'^version = "([^"]+)"', text, re.M)
            if version and legacy.get(recipe.parent.name) == version[1]:
                continue
            for line in text.splitlines():
                if line.startswith(("runtime = [", "build = [")) and '"libressl"' in line:
                    self.assertIn('"libressl-libs"', line, str(recipe))
        core = ROOT / "packages/core"
        for name, runtime in (("libressl", "libressl-libs"), ("curl", "libcurl")):
            def source(pkg):
                return (core / pkg / "recipe.toml").read_text().split("[source]")[1].split("[build]")[0].strip()
            self.assertEqual(source(name), source(runtime))
        self.assertTrue((core / "libressl/patches").samefile(core / "libressl-libs/patches"))
        self.assertNotIn("COPY --from=jpkg-builder /lib/", (ROOT / "Dockerfile.minimal").read_text())

    def test_index_counts_payload_bytes(self):
        with tempfile.TemporaryDirectory() as work:
            work = Path(work)
            pool = work / "pool"
            pool.mkdir()
            recipe = ROOT / "packages/core/jpkg/recipe.toml"
            version = re.search(r'^version = "(.*)"', recipe.read_text(), re.M)[1]
            for arch in ("aarch64", "x86_64"):
                data = f'[package]\nname = "jpkg"\nversion = "{version}"\narch = "{arch}"\nlicense = "0BSD"\n'.encode()
                archive = b"JPKG\0\1\0\0" + struct.pack("<I", len(data)) + data + b"fixture" * 90
                dst = pool / f"jpkg-{version}-{arch}.jpkg"
                if arch == "aarch64":
                    dst.symlink_to(work / "payload")
                dst.write_bytes(archive)
            env = dict(os.environ, PKG_DIR=str(pool), OUT_INDEX=str(pool / "INDEX"),
                       RECIPES_ROOT=str(ROOT / "packages"), STALE_LIST=str(work / "stale"))
            subprocess.run(["sh", HERE / "gen-index.sh"], env=env, check=True, stdout=subprocess.DEVNULL)
            index = tomllib.loads((pool / "INDEX").read_text())
            for pkg in pool.glob("*.jpkg"):
                arch = pkg.stem.split("-")[-1]
                entry = index[f"jpkg-{arch}"]
                self.assertEqual(entry["size"], pkg.stat().st_size)
                self.assertEqual(entry["sha256"], hashlib.sha256(pkg.read_bytes()).hexdigest())
                self.assertIn("jonerix-keys", entry["depends"])

    def test_rust_archives_must_match_all_recipes(self):
        import shutil
        pin = runpy.run_path(str(HERE / "pin-rust-dist.py"))["pin"]
        version = dict(re.findall(r"^require_package_version (\S+) (\S+)$", PINS, re.M))["rust"]
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            dist = base / "packages/develop/rust/dist"
            dist.mkdir(parents=True)
            shutil.copyfile(ROOT / "packages/develop/rust/dist/build-dist.sh", dist / "build-dist.sh")
            recipes = []
            for name in ("rust", "rustdoc", "rustfmt"):
                path = base / "packages/develop" / name / "recipe.toml"
                path.parent.mkdir(exist_ok=True)
                text = (ROOT / path.relative_to(base)).read_text()
                for arch in ("aarch64", "x86_64"):
                    marker = f'PENDING_RUST_DIST_{version.replace(".", "_")}_{arch.upper()}_SHA256'
                    pattern = rf'(FILE="rust-{re.escape(version)}-{arch}-jonerix-linux-musl.tar.gz"\n\s*SHA=")([a-f0-9]{{64}}|{marker})"'
                    text, count = re.subn(pattern, rf'\g<1>{marker}"', text)
                    self.assertEqual(count, 1)
                path.write_text(text)
                recipes.append(path)
            originals = [p.read_bytes() for p in recipes]
            def fixture(arch, content_arch):
                prefix = f"rust-{version}-{arch}-jonerix-linux-musl"
                path = base / f"{prefix}.tar.gz"
                triple = f"{content_arch}-jonerix-linux-musl"
                with tarfile.open(path, "w:gz") as tar:
                    for member in ("rustc/bin/rustc", "rustc/bin/rustdoc", "cargo/bin/cargo",
                                   "rustfmt-preview/bin/rustfmt",
                                   f"rust-std-{triple}/lib/rustlib/{triple}/lib/self-contained/libc.a"):
                        info = tarfile.TarInfo(f"{prefix}/{member}")
                        info.size = 1
                        tar.addfile(info, io.BytesIO(b"x"))
                digest = hashlib.sha256(path.read_bytes()).hexdigest()
                path.with_suffix(".gz.sha256").write_text(f"{digest}  {path.name}\n")
                return path

            fixture("aarch64", "aarch64")
            with self.assertRaises(FileNotFoundError):
                pin(base, base)
            fixture("x86_64", "aarch64")
            with self.assertRaisesRegex(ValueError, "missing native components"):
                pin(base, base)
            self.assertEqual(originals, [p.read_bytes() for p in recipes])
            path = fixture("x86_64", "x86_64")
            hashes = pin(base, base)
            self.assertEqual(hashes, pin(base, base))
            for p in recipes:
                for digest in hashes.values():
                    self.assertIn(digest, p.read_text())
            path.write_bytes(b"\x1f\x8bchanged")
            with self.assertRaises(ValueError):
                pin(base, base)

    def test_offline_stage0_cache(self):
        build = (ROOT / "packages/develop/rust/dist/build-dist.sh").read_text()
        functions = build.split("ARCH=$(uname -m)", 1)[0]
        with tempfile.TemporaryDirectory() as tmp:
            cache = Path(tmp) / "cache"
            cache.mkdir()
            for arch in ("aarch64", "x86_64"):
                work = Path(tmp) / arch
                (work / "src").mkdir(parents=True)
                env = dict(os.environ, RUST_DIST_CACHE=str(cache), ARCH=arch)
                rows = ["compiler_date=2026-10-01"]
                for name in ("cargo", "rustc", "rust-std"):
                    path = cache / f"{name}-1.99.0-{arch}-unknown-linux-musl.tar.xz"
                    path.write_bytes(path.name.encode())
                    digest = hashlib.sha256(path.read_bytes()).hexdigest()
                    rows.append(f"dist/2026-10-01/{path.name}={digest}")
                (work / "src/stage0").write_text("\n".join(rows) + "\n")
                def seed():
                    return subprocess.run(["sh", "-c", functions + "seed_stage0\n"],
                                          env=env, cwd=work, text=True, capture_output=True)
                result = seed()
                self.assertEqual(result.returncode, 0, result.stderr)
                dest = work / "build/cache/2026-10-01"
                self.assertEqual(len(list(dest.glob("*.tar.xz"))), 3)
                good = path.read_bytes()
                path.write_bytes(b"corrupt")
                result = seed()
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("bad stage0 checksum", result.stderr)
                self.assertEqual((dest / path.name).read_bytes(), good)

    def test_rust_musl_guard(self):
        script = (HERE / "check-rust-musl.sh").read_text()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            lib = root / "lib"
            lib.mkdir()
            record = root / "metadata.toml"
            record.write_text('version = "1.2.6-r4"\n')
            script = script.replace("/var/db/jpkg/installed/musl/metadata.toml", str(record))
            script = script.replace('"/lib/$file"', f'"{lib}/$file"')
            script = script.replace('/lib/libc.so', str(lib / 'libc.so'))
            script = script.replace('/lib/ld-musl-$(uname -m).so.1', 'loader')
            stamp = b"1.2.6-jonerix-1.2.5-r4\0"
            (lib / "libc.so").write_bytes(stamp)
            for arch in ("aarch64", "x86_64"):
                triple = arch + "-jonerix-linux-musl"
                target = lib / "rustlib" / triple / "lib/self-contained"
                target.mkdir(parents=True)
                for name in ("libc.a", "crt1.o", "Scrt1.o", "rcrt1.o", "crti.o", "crtn.o"):
                    (lib / name).write_bytes(stamp)
                    (target / name).write_bytes(stamp)
                fixture = f'''uname() {{ echo {arch}; }}
cargo() {{ echo cargo 1.100.1; }}
curl() {{ :; }}
loader() {{ echo "libssl.so.60 libcrypto.so.57 libcurl.so.4 => /lib/libcurl.so.4"; }}
rustc() {{
    case "$1" in
        -vV) echo "host: {triple}"; echo "release: 1.100.1" ;;
        --print) echo "{root}" ;;
    esac
}}
'''
                def check(snippet, success):
                    result = subprocess.run(["sh", "-c", snippet + script], capture_output=True, text=True)
                    self.assertEqual(result.returncode == 0, success, result.stderr)
                check(fixture, True)
                check(fixture.replace("1.100.1", "1.95.0"), False)
                check(fixture.replace("jonerix", "unknown"), False)
                check(fixture.replace("libssl.so.60 ", "libssl.so.58 libssl.so.60 "), False)
                check(fixture.replace("libcrypto.so.57 ", ""), False)
                (target / "libc.a").write_bytes(b"musl-r3")
                check(fixture, False)
                (lib / "libc.a").write_bytes(b"musl-r3")
                check(fixture, False)

    def test_toolchain_batch(self):
        batch = runpy.run_path(str(HERE / "check-toolchain-batch.py"))
        check = batch["check"]
        members = batch["NAMES"]
        build = (HERE / "ci-build-toolchain.sh").read_text()
        dirs = build.split("for dir in ", 1)[1].split("; do", 1)[0]
        self.assertEqual([n.split("/")[1] for n in dirs.split() if "/" in n], members)
        with tempfile.TemporaryDirectory() as tmp:
            pool = Path(tmp)
            for name in members:
                for arch in ("x86_64", "aarch64"):
                    version = self.index[f"{name}-{arch}"]["version"]
                    meta = f'[package]\nname = "{name}"\nversion = "{version}"\narch = "{arch}"\n'.encode()
                    path = pool / f"{name}-{version}-{arch}.jpkg"
                    path.write_bytes(b"JPKG\0\1\0\0" + struct.pack("<I", len(meta)) + meta + b"payload")
            self.assertEqual(len(check(pool)), 2 * len(members))
            path.write_bytes(next(pool.glob("musl-*.jpkg")).read_bytes())
            with self.assertRaisesRegex(ValueError, "mislabeled"):
                check(pool)
            path.unlink()
            with self.assertRaisesRegex(ValueError, "missing"):
                check(pool)

    def test_runtime_batch(self):
        batch = runpy.run_path(str(HERE / "check-toolchain-batch.py"))
        names = batch["BATCHES"]["runtime"]
        build = (HERE / "ci-build-runtime.sh").read_text()
        dirs = build.split("for dir in ", 1)[1].split("; do", 1)[0]
        self.assertEqual([item.split("/")[1] for item in dirs.split()], names)
        with tempfile.TemporaryDirectory() as tmp:
            pool = Path(tmp)
            for name in names:
                for arch in ("x86_64", "aarch64"):
                    version = self.index[f"{name}-{arch}"]["version"]
                    meta = f'[package]\nname = "{name}"\nversion = "{version}"\narch = "{arch}"\n'.encode()
                    path = pool / f"{name}-{version}-{arch}.jpkg"
                    path.write_bytes(b"JPKG\0\1\0\0" + struct.pack("<I", len(meta)) + meta + b"payload")
            self.assertEqual(len(batch["check"](pool, "runtime")), 10)
            path.unlink()
            with self.assertRaisesRegex(ValueError, "missing"):
                batch["check"](pool, "runtime")

    def test_userland_batch(self):
        native = runpy.run_path(str(HERE / "ci-userland.py"))
        check = runpy.run_path(str(HERE / "check-toolchain-batch.py"))["check"]
        workflow = (WORKFLOWS / "publish-packages.yml").read_text()
        matrix = re.search(r"^        group: \[([^\]]+)\]", workflow, re.M)
        self.assertEqual(set(matrix[1].split(", ")), set(native["GROUPS"]) - {"foundation"})
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp)
            for arch in ("aarch64", "x86_64"):
                seen = set()
                for group in native["GROUPS"]:
                    jobs = list(native["plan"](group, arch))
                    self.assertTrue(jobs)
                    for name, deps in jobs:
                        if name in ("wlroots", "cage", "tinywl"):
                            self.assertTrue(any(d.startswith("/built/libpng-") for d in deps))
                        self.assertNotIn(name, seen)
                        seen.add(name)
                        version = native["field"](name, "version")
                        meta = (f'[package]\nname = "{name}"\nversion = "{version}"\n'
                                f'arch = "{arch}"\n').encode()
                        file = path / f"{name}-{version}-{arch}.jpkg"
                        file.write_bytes(b"JPKG\0\1\0\0" + struct.pack("<I", len(meta)) + meta + b"data")
                self.assertEqual("jonerix-raspi5-fixups" in seen, arch == "aarch64")
            self.assertEqual(len(check(path, "userland")), 163)
            file.rename(path / "extra.jpkg")
            with self.assertRaisesRegex(ValueError, "missing .*unexpected .*extra"):
                check(path, "userland")

    def test_userland_cleanup(self):
        inventory = runpy.run_path(str(HERE / "ci-publish-userland.py"))["inventory"]
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            manifest = root / "list"
            manifest.write_text("tmux-4-x86_64.jpkg\n")
            (root / "INDEX").write_text('[tmux-x86_64]\nversion="4"\narch="x86_64"\nsha256="abcd"\n')
            stale = root / ".stale-assets"
            stale.write_text("tmux-3-x86_64.jpkg\n")
            meta = b'[package]\nname="tmux"\nversion="3"\n'
            (root / "tmux-3-x86_64.jpkg").write_bytes(b"JPKG\0\1\0\0" + struct.pack("<I", len(meta)) + meta)
            self.assertEqual(inventory(root, manifest)[2], {"tmux-3-x86_64.jpkg"})
            stale.write_text("tmux-4-x86_64.jpkg\n")
            with self.assertRaisesRegex(ValueError, "unsafe deletion"):
                inventory(root, manifest)
            stale.write_text("tmux-3-aarch64.jpkg\n")
            (root / "tmux-3-x86_64.jpkg").rename(root / "tmux-3-aarch64.jpkg")
            with self.assertRaisesRegex(ValueError, "no replacement"):
                inventory(root, manifest)

    def test_inhouse_batch(self):
        batch = runpy.run_path(str(HERE / "check-toolchain-batch.py"))
        build = (HERE / "ci-build-inhouse.sh").read_text()
        for group in ("inhouse", "readlineoxide"):
            with self.subTest(group=group):
                self.check_inhouse_group(batch, build, group)

    def check_inhouse_group(self, batch, build, group):
        names = batch["BATCHES"][group]
        dirs = build.split(f"{group}) set -- ", 1)[1].split(" ;;", 1)[0]
        missing = runpy.run_path(str(HERE / "check-image-index.py"))["missing_batch"]
        index = {}
        self.assertEqual([item.split("/")[1] for item in dirs.split()], names)
        with tempfile.TemporaryDirectory() as tmp:
            pool = Path(tmp)
            for name in names:
                for arch in ("x86_64", "aarch64"):
                    recipe, = (ROOT / "packages").glob(f"*/{name}/recipe.toml")
                    version = tomllib.loads(recipe.read_text())["package"]["version"]
                    meta = f'[package]\nname = "{name}"\nversion = "{version}"\narch = "{arch}"\n'.encode()
                    index[f"{name}-{arch}"] = {"version": version, "arch": arch}
                    path = pool / f"{name}-{version}-{arch}.jpkg"
                    path.write_bytes(b"JPKG\0\1\0\0" + struct.pack("<I", len(meta)) + meta + b"payload")
            self.assertEqual(len(batch["check"](pool, group)), 2 * len(names))
            self.assertEqual(list(missing(index, group)), [])
            del index[f"{name}-{arch}"]
            self.assertEqual(list(missing(index, group)), [f"{name} {version} for {arch}"])
            path.unlink()
            with self.assertRaisesRegex(ValueError, "missing"):
                batch["check"](pool, group)

    def test_libressl_batches(self):
        batch = runpy.run_path(str(HERE / "check-toolchain-batch.py"))
        consumers = batch["CONSUMERS"]
        missing = runpy.run_path(str(HERE / "check-image-index.py"))["missing_consumers"]
        self.assertEqual(13, len(set(consumers)))
        index = {}
        for name in consumers:
            recipe, = (ROOT / "packages").glob(f"*/{name}/recipe.toml")
            text = recipe.read_text()
            version = re.search(r'^version = "([^"]+)"', text, re.M)[1]
            deps = tomllib.loads(text.rsplit("[depends]", 1)[1])["runtime"]
            for arch in ("x86_64", "aarch64"):
                index[f"{name}-{arch}"] = dict(version=version, arch=arch, depends=deps)
        self.assertFalse(list(missing(index)))
        for key in index:
            partial = dict(index)
            del partial[key]
            self.assertEqual(1, len(list(missing(partial))))
        index["ruby-x86_64"]["depends"] = ["libressl"]
        self.assertEqual(["ruby dependency on libressl-libs for x86_64"], list(missing(index)))
        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaisesRegex(ValueError, "missing"):
                batch["check"](Path(tmp), "tls-consumers")
            with self.assertRaises(ValueError):
                batch["check"](Path(tmp), "tls-retire")

    def test_libressl_retirement(self):
        text = (ROOT / "packages/core/libressl/recipe.toml").read_text()
        recipe = tomllib.loads(text)
        self.assertNotIn("libressl-4.0.0", text)
        self.assertFalse((ROOT / "sources/libressl-4.0.0.tar.gz").exists())
        self.assertIn("require_package_version libressl " + recipe["package"]["version"] + "\n", PINS)
        scan = runpy.run_path(str(HERE / "check-libressl-transition.py"))
        hook = recipe["hooks"]["pre_install"]
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "var/db/jpkg").mkdir(parents=True)
            (root / "bin").mkdir()
            (root / "lib").mkdir()

            def run_hook():
                return subprocess.run(["sh", "-c", hook], env=dict(os.environ, JPKG_ROOT=tmp),
                                      capture_output=True, text=True)

            for lib in scan["OLD_NAMES"]:
                with self.subTest(lib=lib):
                    self.assertTrue(scan["legacy_path"]("./lib/" + lib + ".0.0"))
                    self.assertTrue(scan["legacy_path"]("../lib/" + lib))
                    self.assertFalse(scan["legacy_path"](lib + "0"))
                    provider = root / "lib" / lib
                    provider.touch()
                    for program in ["toybox", "sudo_logsrvd", "wpa_passphrase"]:
                        exe = root / "bin" / program
                        exe.write_bytes(b"\x7fELF\0" + lib.encode() + b"\0")
                        result = run_hook()
                        self.assertEqual(result.returncode, 1)
                        self.assertIn(str(exe), result.stderr)
                        exe.unlink()
                    provider.unlink()
            (root / "lib/libssl.so.58").touch()
            (root / "bin/toybox").write_bytes(b"\x7fELF\0libcrypto.so.57\0libssl.so.60\0")
            self.assertEqual(run_hook().returncode, 0)

    def test_index_publication_order(self):
        for name in ("regen-tag-index", "package-release-state", "publish-packages"):
            workflow = (WORKFLOWS / f"{name}.yml").read_text()
            self.assertRegex(workflow, r"concurrency:\s+group: jpkg-index-writers\s+queue: max")
            self.assertNotIn("cancel-in-progress: true", workflow)
            signer = workflow.index("ci-build-jpkg-signer.sh")
            if name == "package-release-state":
                self.assertLess(signer, workflow.index("sync-open-package-release.sh"))
                writer = (HERE / "sync-open-package-release.sh").read_text()
            else:
                self.assertLess(signer, workflow.index("scripts/gen-index.sh"))
                writer = workflow
            publication = writer[writer.index("scripts/gen-index.sh"):]
            sign = publication.index("jpkg sign ")
            upload = publication.index("gh release upload")
            delete = publication.index("gh release delete-asset")
            self.assertLess(sign, upload)
            self.assertLess(upload, delete)


if __name__ == "__main__":
    unittest.main()
