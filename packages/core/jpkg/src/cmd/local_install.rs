// Copyright (c) 2026 Jon-Erik G. Storm, Inc., a California Corporation,
// doing business as LAVA GOAT SOFTWARE. All rights reserved.
// SPDX-License-Identifier: MIT

use std::io::{self, Read};
use std::path::Path;

use crate::archive::{JpkgArchive, MAX_METADATA_BYTES};
use crate::cmd::common::{extract_and_register, make_install_stage_dir, resolve_rootfs, run_hook};
use crate::cmd::install::{verify_jpkg_signature, verify_signature_parts, SignatureError, VerifyOutcome};
use crate::db::InstalledDb;
use crate::fetch::{download_to_limited, is_remote_url, MAX_PACKAGE_BYTES};
use crate::recipe::Metadata;
use crate::repo::{signature_policy_for_root, SignaturePolicy};
use crate::sign::PublicKeySet;

const USAGE: &str = "usage: jpkg-local install <file.jpkg|url|-> [--root <dir>] [--allow-unsigned]";

// ─── public entry point ───────────────────────────────────────────────────────

/// `jpkg-local install <file.jpkg|url|-> [--root <dir>] [--allow-unsigned]`
///
/// Installs a single .jpkg without dependency resolution.  A package
/// downloaded from a URL must pass the signature check `jpkg install`
/// applies (keyring of the root, or the host's for a `--root` target that
/// has none; `signature_policy` from its repos.conf) unless
/// `--allow-unsigned` is given.  A local file and standard input are the
/// operator's own bytes and are not checked (bootstrap installs them into
/// an empty root that has no keyring yet).
/// Returns 0 on success, 1 on failure.
pub fn run(args: &[String]) -> i32 {
    // ── Parse args ────────────────────────────────────────────────────────
    let mut source: Option<String> = None;
    let mut root_arg: Option<String> = None;
    let mut allow_unsigned = false;

    let mut iter = args.iter();
    while let Some(a) = iter.next() {
        match a.as_str() {
            "--root" | "-r" => {
                root_arg = iter.next().map(|s| s.clone());
                if root_arg.is_none() {
                    eprintln!("jpkg-local install: --root requires an argument");
                    return 1;
                }
            }
            "-" => {
                source = Some("-".to_string());
            }
            "--allow-unsigned" => allow_unsigned = true,
            other if other.starts_with('-') => {
                eprintln!("jpkg-local install: unknown option: {other}");
                eprintln!("{USAGE}");
                return 1;
            }
            other => {
                source = Some(other.to_string());
            }
        }
    }

    let source = match source {
        Some(s) => s,
        None => {
            eprintln!("{USAGE}");
            return 1;
        }
    };

    // ── Resolve rootfs ────────────────────────────────────────────────────
    let rootfs = resolve_rootfs(root_arg.as_deref());

    // ── Signature policy for URL sources ──────────────────────────────────
    let remote = is_remote_url(&source);
    let url_check = if remote && !allow_unsigned {
        match PublicKeySet::load_for_root(&rootfs) {
            Ok(k) => Some((k, signature_policy_for_root(&rootfs))),
            Err(e) => {
                eprintln!("jpkg-local install: cannot read the keyring: {e}");
                return 1;
            }
        }
    } else {
        None
    };

    // ── Load archive ──────────────────────────────────────────────────────
    // A URL is streamed into a private staging directory (at most
    // MAX_PACKAGE_BYTES) and, unless --allow-unsigned, its signature is
    // checked from that file before the package is read into memory: a
    // server cannot make jpkg allocate gigabytes for a package it then
    // refuses.  The in-memory bytes are checked again below.
    let mut _download_dir: Option<tempfile::TempDir> = None;
    let loaded = if remote {
        match fetch_url_to_stage(&source, &rootfs, url_check.as_ref()) {
            Ok((archive, dir)) => {
                _download_dir = Some(dir);
                Ok(archive)
            }
            Err(UrlLoadError::Signature(e)) => {
                eprintln!("jpkg-local install: {source}: {e}");
                eprintln!(
                    "jpkg-local install: refusing a package from a URL without a valid signature \
                     (--allow-unsigned installs it anyway)"
                );
                return 1;
            }
            Err(UrlLoadError::Other(e)) => Err(e),
        }
    } else {
        load_archive(&source)
    };
    let archive = match loaded {
        Ok(a) => a,
        Err(e) => {
            eprintln!("jpkg-local install: failed to load {source}: {e}");
            return 1;
        }
    };

    // ── Parse metadata (for logging + hooks) ──────────────────────────────
    // Use metadata_str() rather than metadata() so a corrupt archive with
    // non-UTF-8 metadata bytes returns an error exit instead of panicking.
    let meta_str = match archive.metadata_str() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("jpkg-local install: metadata in {source} is not valid UTF-8: {e}");
            return 1;
        }
    };
    let metadata = match Metadata::from_str(meta_str) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("jpkg-local install: failed to parse metadata from {source}: {e}");
            return 1;
        }
    };
    // The name becomes a database directory: check it before any hook runs.
    if let Err(e) = metadata.validate_identity() {
        eprintln!("jpkg-local install: {source}: {e}");
        return 1;
    }

    // ── Signature (URL sources), on the bytes that will be installed ──────
    if remote {
        match &url_check {
            None => log::warn!(
                "jpkg-local install: --allow-unsigned: {source} is installed without a signature check"
            ),
            Some((keys, policy)) => {
                if let Err(e) = check_downloaded_signature(&archive, keys, *policy) {
                    eprintln!("jpkg-local install: {source}: {e}");
                    eprintln!(
                        "jpkg-local install: refusing a package from a URL without a valid signature \
                         (--allow-unsigned installs it anyway)"
                    );
                    return 1;
                }
            }
        }
    }

    let pkg_name = metadata
        .package
        .name
        .as_deref()
        .unwrap_or("(unnamed)")
        .to_string();
    let pkg_version = metadata
        .package
        .version
        .as_deref()
        .unwrap_or("?")
        .to_string();

    log::info!("jpkg-local: installing {pkg_name}-{pkg_version} from {source}...");

    // FIXME: warn about unsatisfied runtime dependencies (mirrors main_local.c:550-556).
    // Omitted because local-install is used during bootstrap when the db is empty.

    // ── Open DB + lock (create if missing — main_local.c:547-556) ────────
    let db = match InstalledDb::open(&rootfs) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("jpkg-local install: failed to open database: {e}");
            return 1;
        }
    };
    let _lock = match db.lock() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("jpkg-local install: {e}");
            return 1;
        }
    };

    // ── pre_install hook ──────────────────────────────────────────────────
    if let Some(ref body) = metadata.hooks.pre_install {
        match run_hook(&rootfs, body) {
            Ok(status) if !status.success() => {
                eprintln!(
                    "jpkg-local install: pre_install hook failed (exit {})",
                    status.code().unwrap_or(-1)
                );
                return 1;
            }
            Err(e) => {
                eprintln!("jpkg-local install: pre_install hook I/O error: {e}");
                return 1;
            }
            Ok(_) => {}
        }
    }

    // ── Extract, flatten, install, register ──────────────────────────────
    let pkg = match extract_and_register(&archive, &rootfs, &db) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("jpkg-local install: installation failed: {e}");
            return 1;
        }
    };

    // ── post_install hook ─────────────────────────────────────────────────
    if let Some(ref body) = pkg.metadata.hooks.post_install {
        match run_hook(&rootfs, body) {
            Ok(status) if !status.success() => {
                log::warn!(
                    "jpkg-local install: post_install hook for {pkg_name} exited {}",
                    status.code().unwrap_or(-1)
                );
                // Non-fatal (mirrors C behaviour: cmd_install.c:555 ignores return value).
            }
            Err(e) => {
                log::warn!("jpkg-local install: post_install hook I/O error: {e}");
            }
            Ok(_) => {}
        }
    }

    println!("installed {pkg_name}-{pkg_version}");
    0
}

// ─── signature check ─────────────────────────────────────────────────────────

/// The signature rule for a package fetched from a URL: what `jpkg install`
/// applies to a package from a mirror.  A valid signature by a key of the
/// keyring passes; a bad signature or an unknown key never does; a missing
/// signature passes only when `policy` is `warn` or `ignore`.  With the
/// default `require`, an empty keyring is an error before anything else.
pub(crate) fn check_downloaded_signature(
    archive: &JpkgArchive,
    keys: &PublicKeySet,
    policy: SignaturePolicy,
) -> Result<(), String> {
    if policy == SignaturePolicy::Require {
        keys.require_usable().map_err(|e| e.to_string())?;
    }
    signature_outcome(verify_jpkg_signature(archive, keys, policy), true)
}

/// [`check_downloaded_signature`] for a package file that has not been
/// loaded: the metadata is read and the payload hashed from the file.
pub(crate) fn check_downloaded_file_signature(
    path: &Path,
    keys: &PublicKeySet,
    policy: SignaturePolicy,
) -> Result<(), String> {
    if policy == SignaturePolicy::Require {
        keys.require_usable().map_err(|e| e.to_string())?;
    }
    let (meta, payload_sha256) = JpkgArchive::read_metadata_and_payload_sha256(path, MAX_METADATA_BYTES)
        .map_err(|e| format!("not a readable package: {e}"))?;
    // Quiet: the loaded bytes are checked (and logged) again.
    signature_outcome(verify_signature_parts(&meta, &payload_sha256, keys, policy), false)
}

fn signature_outcome(outcome: Result<VerifyOutcome, SignatureError>, report: bool) -> Result<(), String> {
    match outcome {
        Ok(VerifyOutcome::Verified { key_id }) => {
            if report {
                log::info!("jpkg-local install: signature verified (key {key_id})");
            }
            Ok(())
        }
        Ok(VerifyOutcome::UnsignedAccepted) => {
            if report {
                log::warn!("jpkg-local install: package is unsigned; accepted because signature_policy is \"warn\"");
            }
            Ok(())
        }
        Ok(VerifyOutcome::UnsignedIgnored) => Ok(()),
        Err(SignatureError::Missing) => Err("the package is not signed".to_owned()),
        Err(SignatureError::UnknownKey(k)) => Err(format!("signed with key {k:?}, which is not in the keyring")),
        Err(SignatureError::Invalid(why)) => Err(format!("invalid signature: {why}")),
    }
}

// ─── load_archive ────────────────────────────────────────────────────────────

/// Resolve a local source string to a loaded `JpkgArchive`:
/// - `"-"`: read stdin.
/// - anything else: treat as a filesystem path.
///
/// URLs go through [`fetch_url_to_stage`].
fn load_archive(source: &str) -> Result<JpkgArchive, String> {
    if source == "-" {
        let mut bytes = Vec::new();
        io::stdin()
            .read_to_end(&mut bytes)
            .map_err(|e| format!("reading stdin: {e}"))?;
        JpkgArchive::from_bytes(bytes).map_err(|e| format!("parsing stdin archive: {e}"))
    } else {
        JpkgArchive::open(Path::new(source)).map_err(|e| format!("opening {source}: {e}"))
    }
}

enum UrlLoadError {
    /// The signature check refused the downloaded file.
    Signature(String),
    /// Download or parse trouble.
    Other(String),
}

/// Download `url` into a new private directory in the root's staging area,
/// check the file's signature when `check` is given (keyring and policy),
/// and only then load it.  The directory (returned with the archive) is
/// removed when dropped.
fn fetch_url_to_stage(
    url: &str,
    rootfs: &Path,
    check: Option<&(PublicKeySet, SignaturePolicy)>,
) -> Result<(JpkgArchive, tempfile::TempDir), UrlLoadError> {
    if let Some((keys, policy)) = check {
        // Fail closed on an empty keyring before downloading anything.
        if *policy == SignaturePolicy::Require {
            keys.require_usable().map_err(|e| UrlLoadError::Signature(e.to_string()))?;
        }
    }
    let dir = make_install_stage_dir(rootfs).map_err(|e| UrlLoadError::Other(e.to_string()))?;
    fetch_url_into(url, dir, check)
}

/// [`fetch_url_to_stage`] into the given private directory.
fn fetch_url_into(
    url: &str,
    dir: tempfile::TempDir,
    check: Option<&(PublicKeySet, SignaturePolicy)>,
) -> Result<(JpkgArchive, tempfile::TempDir), UrlLoadError> {
    let file = dir.path().join("download.jpkg");
    download_to_limited(url, &file, MAX_PACKAGE_BYTES)
        .map_err(|e| UrlLoadError::Other(format!("downloading {url}: {e}")))?;
    if let Some((keys, policy)) = check {
        check_downloaded_file_signature(&file, keys, *policy).map_err(UrlLoadError::Signature)?;
    }
    let archive = JpkgArchive::open(&file).map_err(|e| UrlLoadError::Other(format!("parsing downloaded archive: {e}")))?;
    Ok((archive, dir))
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::JpkgArchive;
    use crate::cmd::common::{extract_and_register, run_hook_with, tests as common_tests, HookPlan};
    use crate::db::InstalledDb;
    use std::fs;
    use tempfile::TempDir;

    // ── 1. local_install from file path ───────────────────────────────────────

    #[test]
    fn test_local_install_from_file() {
        let tmp = TempDir::new().unwrap();
        let rootfs = tmp.path().join("rootfs");
        fs::create_dir_all(&rootfs).unwrap();

        let jpkg_path = common_tests::build_test_jpkg(tmp.path(), "localpkg", "1.0.0");

        // Exercise load_archive with a file path.
        let archive = load_archive(jpkg_path.to_str().unwrap()).unwrap();
        let db = InstalledDb::open(&rootfs).unwrap();
        let _lock = db.lock().unwrap();

        let _pkg = extract_and_register(&archive, &rootfs, &db).unwrap();

        // Verify on-disk files.
        assert!(
            rootfs.join("bin/foo").exists(),
            "bin/foo should be installed"
        );
        assert!(
            rootfs.join("lib/bar").exists(),
            "lib/bar should be installed"
        );

        // Verify DB state.
        let got = db
            .get("localpkg")
            .unwrap()
            .expect("localpkg should be in db");
        assert_eq!(got.metadata.package.name.as_deref(), Some("localpkg"));
        assert_eq!(got.metadata.package.version.as_deref(), Some("1.0.0"));
        assert!(!got.files.is_empty(), "files manifest should be non-empty");
    }

    // ── 2. local_install post_install hook ────────────────────────────────────

    #[test]
    fn test_local_install_post_hook_runs() {
        let _env = crate::test_env_lock();
        let tmp = TempDir::new().unwrap();
        let rootfs = tmp.path().join("rootfs");
        fs::create_dir_all(&rootfs).unwrap();

        let hook = "touch \"$JPKG_ROOT/local_hook_marker\"";
        let jpkg_path =
            common_tests::build_test_jpkg_with_hook(tmp.path(), "hooklocal", "1.0.0", hook);

        let archive = load_archive(jpkg_path.to_str().unwrap()).unwrap();

        let db = InstalledDb::open(&rootfs).unwrap();
        let _lock = db.lock().unwrap();

        let pkg = extract_and_register(&archive, &rootfs, &db).unwrap();

        std::env::set_var("JPKG_ROOT", rootfs.to_str().unwrap());
        if let Some(ref body) = pkg.metadata.hooks.post_install {
            let _ = run_hook_with(&rootfs, body, HookPlan::HostForRoot).unwrap();
        }
        std::env::remove_var("JPKG_ROOT");

        assert!(
            rootfs.join("local_hook_marker").exists(),
            "post_install hook should have created local_hook_marker"
        );
    }

    // ── 3. local_install replaces transfer ────────────────────────────────────

    #[test]
    fn test_local_install_replaces() {
        let tmp = TempDir::new().unwrap();
        let rootfs = tmp.path().join("rootfs");
        fs::create_dir_all(&rootfs).unwrap();

        let db = InstalledDb::open(&rootfs).unwrap();
        let _lock = db.lock().unwrap();

        // Install A which owns bin/sh.
        let a_jpkg = common_tests::build_jpkg_with_replaces(tmp.path(), "shpkgA", "1.0.0", vec![]);
        let a_arc = JpkgArchive::open(&a_jpkg).unwrap();
        extract_and_register(&a_arc, &rootfs, &db).unwrap();

        let a_before = db.get("shpkgA").unwrap().unwrap();
        assert!(
            a_before.files.iter().any(|e| e.path == "bin/sh"),
            "A should own bin/sh"
        );

        // Install B via local_install path with replaces = [shpkgA].
        let b_jpkg = common_tests::build_jpkg_with_replaces(
            tmp.path(),
            "shpkgB",
            "1.0.0",
            vec!["shpkgA".to_string()],
        );
        let b_path = b_jpkg.to_str().unwrap();
        let b_arc = load_archive(b_path).unwrap();
        extract_and_register(&b_arc, &rootfs, &db).unwrap();

        // A should no longer own bin/sh.
        let a_after = db.get("shpkgA").unwrap().unwrap();
        assert!(
            !a_after.files.iter().any(|e| e.path == "bin/sh"),
            "A should not own bin/sh after B's local install replaces it"
        );
    }

    // ── 2.2.14: packages from URLs must be signed ───────────────────────────

    use crate::sign::{keygen, write_public_key};

    /// Serve `body` to every GET on a loopback port, `hits` times at most.
    fn serve(body: Vec<u8>, hits: usize) -> String {
        use std::io::{Read as _, Write as _};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        std::thread::spawn(move || {
            for s in l.incoming().take(hits) {
                let Ok(mut s) = s else { continue };
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf);
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = s.write_all(&body);
            }
        });
        format!("http://{addr}")
    }

    fn signed_copy(tmp: &std::path::Path, src: &std::path::Path, sk: &ed25519_dalek::SigningKey) -> std::path::PathBuf {
        let out = tmp.join("signed.jpkg");
        fs::copy(src, &out).unwrap();
        crate::cmd::sign::sign_jpkg_in_place(&out, sk, "jonerix").unwrap();
        out
    }

    #[test]
    fn downloaded_package_signature_rules() {
        let tmp = TempDir::new().unwrap();
        let unsigned = JpkgArchive::open(&common_tests::build_test_jpkg(tmp.path(), "urlpkg", "1.0")).unwrap();
        let sk = keygen();
        let keys_dir = tmp.path().join("keys");
        fs::create_dir_all(&keys_dir).unwrap();
        write_public_key(&keys_dir.join("jonerix.pub"), &sk.verifying_key()).unwrap();
        let keys = PublicKeySet::load_dir(&keys_dir).unwrap();
        let signed = JpkgArchive::open(&signed_copy(
            tmp.path(),
            &common_tests::build_test_jpkg(tmp.path(), "urlpkg2", "1.0"),
            &sk,
        ))
        .unwrap();
        let stranger = JpkgArchive::open(&signed_copy(
            &{
                let d = tmp.path().join("s");
                fs::create_dir_all(&d).unwrap();
                d
            },
            &common_tests::build_test_jpkg(tmp.path(), "urlpkg3", "1.0"),
            &keygen(),
        ))
        .unwrap();

        assert!(check_downloaded_signature(&signed, &keys, SignaturePolicy::Require).is_ok());
        let e = check_downloaded_signature(&unsigned, &keys, SignaturePolicy::Require).unwrap_err();
        assert!(e.contains("not signed"), "{e}");
        assert!(check_downloaded_signature(&unsigned, &keys, SignaturePolicy::Warn).is_ok());
        assert!(check_downloaded_signature(&unsigned, &keys, SignaturePolicy::Ignore).is_ok());
        for p in [SignaturePolicy::Require, SignaturePolicy::Warn, SignaturePolicy::Ignore] {
            assert!(check_downloaded_signature(&stranger, &keys, p).is_err(), "{p:?}");
        }
        let empty = PublicKeySet::load_dir(&tmp.path().join("none")).unwrap();
        let e = check_downloaded_signature(&signed, &empty, SignaturePolicy::Require).unwrap_err();
        assert!(e.contains("holds no usable public key"), "{e}");
    }

    #[test]
    fn install_from_url_needs_a_signature_or_allow_unsigned() {
        let _env = crate::test_env_lock();
        let tmp = TempDir::new().unwrap();
        let rootfs = tmp.path().join("rootfs");
        fs::create_dir_all(&rootfs).unwrap();
        let root = rootfs.to_string_lossy().into_owned();
        let bytes = fs::read(common_tests::build_test_jpkg(tmp.path(), "urlpkg", "1.0")).unwrap();

        // Unsigned, no keyring, default policy: refused, nothing installed.
        let url = format!("{}/urlpkg-1.0-x86_64.jpkg", serve(bytes.clone(), 1));
        assert_eq!(run(&[url, "--root".into(), root.clone()]), 1);
        assert!(!rootfs.join("bin/foo").exists());
        assert!(!rootfs.join("var/db/jpkg/installed/urlpkg").exists());

        // The same with --allow-unsigned: installed.
        let url = format!("{}/urlpkg-1.0-x86_64.jpkg", serve(bytes, 1));
        assert_eq!(run(&[url, "--root".into(), root.clone(), "--allow-unsigned".into()]), 0);
        assert!(rootfs.join("bin/foo").exists());

        // Signed by a key in the root's keyring: installed without the flag.
        let sk = keygen();
        fs::create_dir_all(rootfs.join("etc/jpkg/keys")).unwrap();
        write_public_key(&rootfs.join("etc/jpkg/keys/jonerix.pub"), &sk.verifying_key()).unwrap();
        let signed = signed_copy(tmp.path(), &common_tests::build_test_jpkg(tmp.path(), "urlsigned", "1.0"), &sk);
        let url = format!("{}/urlsigned-1.0-x86_64.jpkg", serve(fs::read(signed).unwrap(), 1));
        assert_eq!(run(&[url, "--root".into(), root.clone()]), 0);
        assert!(rootfs.join("var/db/jpkg/installed/urlsigned").exists());
    }

    /// The bytes of `path` with the payload replaced by `payload`, header
    /// (and signature) unchanged.
    fn with_payload(path: &std::path::Path, payload: &[u8]) -> Vec<u8> {
        let a = JpkgArchive::open(path).unwrap();
        let meta = a.metadata_str().unwrap();
        let mut out = crate::JPKG_MAGIC.to_vec();
        out.extend_from_slice(&(meta.len() as u32).to_le_bytes());
        out.extend_from_slice(meta.as_bytes());
        out.extend_from_slice(payload);
        out
    }

    /// A payload that differs from the one in `path` (one byte appended).
    fn other_payload(path: &std::path::Path) -> Vec<u8> {
        let mut p = JpkgArchive::open(path).unwrap().payload().to_vec();
        p.push(0);
        p
    }

    #[test]
    fn file_signature_check_agrees_with_the_in_memory_check() {
        let tmp = TempDir::new().unwrap();
        let sk = keygen();
        let keys_dir = tmp.path().join("keys");
        fs::create_dir_all(&keys_dir).unwrap();
        write_public_key(&keys_dir.join("jonerix.pub"), &sk.verifying_key()).unwrap();
        let keys = PublicKeySet::load_dir(&keys_dir).unwrap();
        let signed = signed_copy(tmp.path(), &common_tests::build_test_jpkg(tmp.path(), "fpkg", "1.0"), &sk);
        let unsigned = common_tests::build_test_jpkg(tmp.path(), "fpkg2", "1.0");
        let swapped = tmp.path().join("swapped.jpkg");
        fs::write(&swapped, with_payload(&signed, &other_payload(&signed))).unwrap();

        for (path, ok) in [(&signed, true), (&unsigned, false), (&swapped, false)] {
            let in_memory = check_downloaded_signature(&JpkgArchive::open(path).unwrap(), &keys, SignaturePolicy::Require);
            let from_file = check_downloaded_file_signature(path, &keys, SignaturePolicy::Require);
            assert_eq!(in_memory.is_ok(), ok, "{}: {in_memory:?}", path.display());
            assert_eq!(from_file.is_ok(), ok, "{}: {from_file:?}", path.display());
        }
        let (_, h) = JpkgArchive::read_metadata_and_payload_sha256(&signed, MAX_METADATA_BYTES).unwrap();
        assert_eq!(h, crate::canon::compute_payload_sha256(JpkgArchive::open(&signed).unwrap().payload()));

        // A header announcing more metadata than the limit is refused from
        // the first 12 bytes, whatever follows.
        let huge = tmp.path().join("huge.jpkg");
        let mut b = crate::JPKG_MAGIC.to_vec();
        b.extend_from_slice(&(MAX_METADATA_BYTES + 1).to_le_bytes());
        b.extend_from_slice(b"x");
        fs::write(&huge, b).unwrap();
        assert!(matches!(
            JpkgArchive::read_metadata_and_payload_sha256(&huge, MAX_METADATA_BYTES),
            Err(crate::archive::ArchiveError::BadHeaderLen(_))
        ));
    }

    #[test]
    fn a_url_package_is_checked_on_disk_before_it_is_loaded() {
        // Review finding: a URL install used to read the whole response into
        // memory (up to 4 GiB) before the signature check.  Now the body goes
        // to a private directory and a refused package never gets loaded;
        // the directory is removed with it.
        let tmp = TempDir::new().unwrap();
        let sk = keygen();
        let keys_dir = tmp.path().join("keys");
        fs::create_dir_all(&keys_dir).unwrap();
        write_public_key(&keys_dir.join("jonerix.pub"), &sk.verifying_key()).unwrap();
        let check = (PublicKeySet::load_dir(&keys_dir).unwrap(), SignaturePolicy::Require);
        let stage_parent = tmp.path().join("stage");
        fs::create_dir_all(&stage_parent).unwrap();
        let signed = signed_copy(tmp.path(), &common_tests::build_test_jpkg(tmp.path(), "upkg", "1.0"), &sk);
        let swapped = with_payload(&signed, &other_payload(&signed));

        let url = format!("{}/upkg.jpkg", serve(swapped, 1));
        let dir = TempDir::new_in(&stage_parent).unwrap();
        match fetch_url_into(&url, dir, Some(&check)) {
            Err(UrlLoadError::Signature(e)) => assert!(e.contains("invalid signature"), "{e}"),
            Err(UrlLoadError::Other(e)) => panic!("expected a signature refusal, got {e}"),
            Ok(_) => panic!("a swapped payload must be refused"),
        }
        assert_eq!(fs::read_dir(&stage_parent).unwrap().count(), 0, "the download is removed");

        let url = format!("{}/upkg.jpkg", serve(fs::read(&signed).unwrap(), 1));
        let dir = TempDir::new_in(&stage_parent).unwrap();
        let (archive, dir) = fetch_url_into(&url, dir, Some(&check)).ok().expect("signed package loads");
        assert_eq!(archive.payload(), JpkgArchive::open(&signed).unwrap().payload());
        drop(dir);
        assert_eq!(fs::read_dir(&stage_parent).unwrap().count(), 0);
    }

    #[test]
    fn local_file_install_needs_no_signature() {
        let _env = crate::test_env_lock();
        let tmp = TempDir::new().unwrap();
        let rootfs = tmp.path().join("rootfs");
        fs::create_dir_all(&rootfs).unwrap();
        let path = common_tests::build_test_jpkg(tmp.path(), "filepkg", "1.0");
        let rc = run(&[path.to_string_lossy().into_owned(), "--root".into(), rootfs.to_string_lossy().into_owned()]);
        assert_eq!(rc, 0);
        assert!(rootfs.join("var/db/jpkg/installed/filepkg").exists());
    }

    #[test]
    fn invalid_package_name_is_refused_before_any_hook() {
        let _env = crate::test_env_lock();
        let tmp = TempDir::new().unwrap();
        let rootfs = tmp.path().join("rootfs");
        fs::create_dir_all(&rootfs).unwrap();
        let marker = tmp.path().join("hook-ran");
        let hook = format!("touch '{}'", marker.display());
        let path = common_tests::build_test_jpkg_with_hook(tmp.path(), "okname", "1.0", &hook);
        // Rewrite the name in the header to one that climbs out of the database.
        let a = JpkgArchive::open(&path).unwrap();
        let meta = a
            .metadata_str()
            .unwrap()
            .replace("name = \"okname\"", "name = \"../../escape\"")
            .replace("post_install", "pre_install");
        assert!(meta.contains("pre_install") && meta.contains("../../escape"), "{meta}");
        let mut out = crate::JPKG_MAGIC.to_vec();
        out.extend_from_slice(&(meta.len() as u32).to_le_bytes());
        out.extend_from_slice(meta.as_bytes());
        out.extend_from_slice(a.payload());
        let bad = tmp.path().join("bad.jpkg");
        fs::write(&bad, out).unwrap();
        // Hooks for this unprivileged --root run only run on the host with
        // JPKG_HOST_HOOKS=1: set it, so a hook would leave the marker.
        std::env::set_var("JPKG_HOST_HOOKS", "1");
        let rc = run(&[bad.to_string_lossy().into_owned(), "--root".into(), rootfs.to_string_lossy().into_owned()]);
        std::env::remove_var("JPKG_HOST_HOOKS");
        assert_eq!(rc, 1);
        assert!(!marker.exists());
        assert!(!tmp.path().join("escape").exists());
    }
}
