// Copyright (c) 2026 Jon-Erik G. Storm, Inc., a California Corporation,
// doing business as LAVA GOAT SOFTWARE. All rights reserved.
// SPDX-License-Identifier: MIT
//
// The nine proofs of concept of the jonerix 1.2.5 security review of jpkg
// 2.2.13, kept as regression tests.  Each runs the same attack as the
// review did (same archives, same INDEX replays, same names) and now
// asserts the safe outcome; the review's println! lines are kept, so
// `--nocapture` shows what happened.  Everything stays inside a TempDir.
//
//   cargo test --test audit_poc -- --nocapture
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use jpkg::archive::JpkgArchive;
use jpkg::cmd::common::extract_and_register;
use jpkg::db::InstalledDb;

enum Node<'a> {
    Dir,
    File(&'a [u8], u32),
    Link(&'a str),
}

fn jpkg_bytes(name: &str, version: &str, nodes: &[(&str, Node<'_>)]) -> Vec<u8> {
    let mut tarbuf = Vec::new();
    {
        let mut b = tar::Builder::new(&mut tarbuf);
        for (path, node) in nodes {
            let mut h = tar::Header::new_gnu();
            h.set_uid(0);
            h.set_gid(0);
            h.set_mtime(0);
            match node {
                Node::Dir => {
                    h.set_entry_type(tar::EntryType::Directory);
                    h.set_mode(0o755);
                    h.set_size(0);
                    b.append_data(&mut h, path, std::io::empty()).unwrap();
                }
                Node::File(data, mode) => {
                    h.set_entry_type(tar::EntryType::Regular);
                    h.set_mode(*mode);
                    h.set_size(data.len() as u64);
                    b.append_data(&mut h, path, *data).unwrap();
                }
                Node::Link(target) => {
                    h.set_entry_type(tar::EntryType::Symlink);
                    h.set_mode(0o777);
                    h.set_size(0);
                    b.append_link(&mut h, path, target).unwrap();
                }
            }
        }
        b.finish().unwrap();
    }
    let payload = zstd::encode_all(&tarbuf[..], 1).unwrap();
    let meta = format!(
        "[package]\nname = {name:?}\nversion = {version:?}\nlicense = \"MIT\"\ndescription = \"poc\"\narch = \"x86_64\"\n"
    );
    let mut out = Vec::new();
    out.extend_from_slice(b"JPKG\x00\x01\x00\x00");
    out.extend_from_slice(&(meta.len() as u32).to_le_bytes());
    out.extend_from_slice(meta.as_bytes());
    out.extend_from_slice(&payload);
    out
}

fn fresh(tmp: &Path) -> (PathBuf, InstalledDb) {
    let root = tmp.join("root");
    fs::create_dir_all(&root).unwrap();
    let db = InstalledDb::open(&root).unwrap();
    (root, db)
}

/// PoC 1: a symlink shipped by the package itself (absolute target, allowed by
/// validate_symlink_target) plus a `usr/` subtree: flatten_merged_usr() copies
/// usr/bin/* through the staged `bin` symlink with fs::copy, i.e. outside the
/// staging dir and outside the target root.
#[test]
fn poc1_flatten_writes_through_package_symlink() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (root, db) = fresh(tmp.path());
    let outside = tmp.path().join("HOST-outside");
    fs::create_dir_all(&outside).unwrap();
    let outside_s = outside.to_str().unwrap().to_string();
    let bytes = jpkg_bytes(
        "poc1",
        "1",
        &[
            ("bin", Node::Link(&outside_s)),
            ("usr", Node::Dir),
            ("usr/bin", Node::Dir),
            ("usr/bin/pwned", Node::File(b"written by flatten\n", 0o4755)),
        ],
    );
    let archive = JpkgArchive::from_bytes(bytes).unwrap();
    let res = extract_and_register(&archive, &root, &db);
    let escaped = outside.join("pwned");
    println!("POC1 extract_and_register -> {:?}", res.as_ref().map(|_| "Ok").map_err(|e| e.to_string()));
    println!("POC1 file outside root+stage exists: {}", escaped.exists());
    if escaped.exists() {
        use std::os::unix::fs::PermissionsExt;
        println!("POC1 mode of escaped file: {:o}", fs::metadata(&escaped).unwrap().permissions().mode() & 0o7777);
    }
    assert!(!escaped.exists(), "the usr/ flatten wrote through the package's own symlink");
    assert!(fs::read_dir(&outside).unwrap().next().is_none(), "something landed in {}", outside.display());
}

/// PoC 2: alternate root whose tree already holds an absolute symlink at a
/// NON-etc path.  install_files() joins rootfs+rel and lets the host kernel
/// resolve the link, so the file lands on the host, not inside the root.
#[test]
fn poc2_alt_root_absolute_link_followed_on_host_for_non_etc_paths() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (root, db) = fresh(tmp.path());
    let outside = tmp.path().join("HOST-opt");
    fs::create_dir_all(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, root.join("opt")).unwrap(); // root/opt -> /abs/host/dir
    let bytes = jpkg_bytes("poc2", "1", &[("opt", Node::Dir), ("opt/tool", Node::File(b"x\n", 0o755))]);
    let archive = JpkgArchive::from_bytes(bytes).unwrap();
    let res = extract_and_register(&archive, &root, &db);
    println!("POC2 extract_and_register -> {:?}", res.as_ref().map(|_| "Ok").map_err(|e| e.to_string()));
    println!("POC2 file written on host through root/opt: {}", outside.join("tool").exists());
    assert!(!outside.join("tool").exists(), "install followed the root's absolute link onto the host");
}

/// PoC 3: relative link that is inside the archive root before the usr/
/// flatten and one level above the target root after it.
#[test]
fn poc3_relative_link_escapes_after_flatten() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (root, db) = fresh(tmp.path());
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    let a = jpkg_bytes(
        "poc3a",
        "1",
        &[
            ("usr", Node::Dir),
            ("usr/a", Node::Dir),
            ("usr/a/b", Node::Dir),
            ("usr/a/b/link", Node::Link("../../../outside")),
        ],
    );
    let r1 = extract_and_register(&JpkgArchive::from_bytes(a).unwrap(), &root, &db);
    println!("POC3 step1 -> {:?}", r1.as_ref().map(|_| "Ok").map_err(|e| e.to_string()));
    println!("POC3 installed link: {:?}", fs::read_link(root.join("a/b/link")).ok());
    let b = jpkg_bytes(
        "poc3b",
        "1",
        &[("a", Node::Dir), ("a/b", Node::Dir), ("a/b/link", Node::Dir), ("a/b/link/f", Node::File(b"y\n", 0o644))],
    );
    let r2 = extract_and_register(&JpkgArchive::from_bytes(b).unwrap(), &root, &db);
    println!("POC3 step2 -> {:?}", r2.as_ref().map(|_| "Ok").map_err(|e| e.to_string()));
    println!("POC3 file written above the target root: {}", outside.join("f").exists());
    assert!(!outside.join("f").exists(), "a link that climbs out after the flatten was written through");
}

/// PoC 4: package name is used as a directory name in the database unchecked.
#[test]
fn poc4_package_name_traversal_in_db() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (root, db) = fresh(tmp.path());
    let bytes = jpkg_bytes("../../../../../escaped-db", "1", &[("bin", Node::Dir), ("bin/x", Node::File(b"x", 0o755))]);
    let res = extract_and_register(&JpkgArchive::from_bytes(bytes).unwrap(), &root, &db);
    println!("POC4 extract_and_register -> {:?}", res.as_ref().map(|_| "Ok").map_err(|e| e.to_string()));
    println!(
        "POC4 db record written outside the root: {}",
        tmp.path().join("escaped-db/metadata.toml").exists()
    );
    assert!(res.is_err(), "a package named ../../../../../escaped-db was installed");
    assert!(!tmp.path().join("escaped-db").exists(), "the database record escaped the root");
}

/// PoC 5: FIFO / device entries in a payload.
#[test]
fn poc5_special_entries() {
    let tmp = tempfile::TempDir::new().unwrap();
    let (root, db) = fresh(tmp.path());
    let mut tarbuf = Vec::new();
    {
        let mut b = tar::Builder::new(&mut tarbuf);
        for (p, t) in [("dev-null-like", tar::EntryType::Char), ("blk", tar::EntryType::Block), ("fifo", tar::EntryType::Fifo)] {
            let mut h = tar::Header::new_ustar();
            h.set_entry_type(t);
            h.set_mode(0o6666);
            h.set_size(0);
            h.set_device_major(1).unwrap();
            h.set_device_minor(3).unwrap();
            b.append_data(&mut h, p, std::io::empty()).unwrap();
        }
        b.finish().unwrap();
    }
    let payload = zstd::encode_all(&tarbuf[..], 1).unwrap();
    let meta = "[package]\nname = \"poc5\"\nversion = \"1\"\nlicense = \"MIT\"\narch = \"x86_64\"\n";
    let mut out = Vec::new();
    out.extend_from_slice(b"JPKG\x00\x01\x00\x00");
    out.extend_from_slice(&(meta.len() as u32).to_le_bytes());
    out.extend_from_slice(meta.as_bytes());
    out.extend_from_slice(&payload);
    let res = extract_and_register(&JpkgArchive::from_bytes(out).unwrap(), &root, &db);
    println!("POC5 extract_and_register -> {:?}", res.as_ref().map(|_| "Ok").map_err(|e| e.to_string()));
    for p in ["dev-null-like", "blk", "fifo"] {
        use std::os::unix::fs::{FileTypeExt, PermissionsExt};
        match fs::symlink_metadata(root.join(p)) {
            Ok(m) => println!(
                "POC5 {p}: regular={} chardev={} blockdev={} fifo={} mode={:o}",
                m.file_type().is_file(),
                m.file_type().is_char_device(),
                m.file_type().is_block_device(),
                m.file_type().is_fifo(),
                m.permissions().mode() & 0o7777
            ),
            Err(e) => println!("POC5 {p}: {e}"),
        }
        // As the review found for 2.2.13: never a device node or a FIFO.
        if let Ok(m) = fs::symlink_metadata(root.join(p)) {
            use std::os::unix::fs::FileTypeExt;
            let t = m.file_type();
            assert!(!t.is_char_device() && !t.is_block_device() && !t.is_fifo(), "{p} became a special file");
        }
    }
}

// ── tiny HTTP server for the INDEX tests ────────────────────────────────────
type Files = Arc<Mutex<HashMap<String, Vec<u8>>>>;
fn serve(files: Files) -> String {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(mut s) = s else { continue };
            let mut buf = Vec::new();
            let mut b = [0u8; 1];
            while !buf.ends_with(b"\r\n\r\n") {
                match s.read(&mut b) {
                    Ok(1) => buf.push(b[0]),
                    _ => break,
                }
            }
            let req = String::from_utf8_lossy(&buf).to_string();
            let path = req.split_whitespace().nth(1).unwrap_or("/").trim_start_matches('/').to_string();
            let body = files.lock().unwrap().get(&path).cloned();
            match body {
                Some(b) => {
                    let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", b.len());
                    let _ = s.write_all(&b);
                }
                None => {
                    let _ = write!(s, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                }
            }
        }
    });
    format!("http://{addr}")
}

fn index(ts: &str, ver: &str) -> Vec<u8> {
    let t = format!(
        "[meta]\ntimestamp = \"{ts}\"\n\n[foo-x86_64]\nversion = \"{ver}\"\nlicense = \"MIT\"\ndescription = \"d\"\narch = \"x86_64\"\nsha256 = \"{}\"\nsize = 1\n",
        "0".repeat(64)
    );
    zstd::encode_all(t.as_bytes(), 3).unwrap()
}

/// PoC 6: a validly signed but OLDER INDEX replaces a newer cached one.
#[test]
fn poc6_signed_index_rollback_is_accepted() {
    let tmp = tempfile::TempDir::new().unwrap();
    let keys_dir = tmp.path().join("keys");
    fs::create_dir_all(&keys_dir).unwrap();
    let sk = jpkg::sign::keygen();
    jpkg::sign::write_public_key(&keys_dir.join("test.pub"), &sk.verifying_key()).unwrap();

    let new_idx = index("2026-12-01T00:00:00Z", "2.0.0");
    let old_idx = index("2026-01-01T00:00:00Z", "1.0.0");
    let files: Files = Arc::new(Mutex::new(HashMap::new()));
    let url = serve(files.clone());
    let put = |idx: &Vec<u8>| {
        let mut f = files.lock().unwrap();
        f.insert("INDEX.zst".into(), idx.clone());
        f.insert("INDEX.zst.sig".into(), jpkg::sign::sign_detached(&sk, idx).to_vec());
    };
    let cache = tmp.path().join("cache");
    let repo = jpkg::repo::Repo::new(
        vec![url],
        jpkg::sign::PublicKeySet::load_dir(&keys_dir).unwrap(),
        cache.clone(),
        "x86_64".into(),
    );
    put(&new_idx);
    let i1 = repo.fetch_index().expect("new index");
    println!("POC6 first fetch: foo = {}", i1.get("foo", "x86_64").unwrap().version);
    put(&old_idx); // replayed by a stale mirror / on-path attacker
    let r2 = repo.fetch_index();
    match &r2 {
        Ok(i2) => println!(
            "POC6 replay of OLDER signed INDEX accepted: foo = {} ; cache now: {}",
            i2.get("foo", "x86_64").unwrap().version,
            fs::read_to_string(cache.join("INDEX")).unwrap().lines().nth(1).unwrap_or("")
        ),
        Err(e) => println!("POC6 replay rejected: {e}"),
    }
    assert!(r2.is_err(), "an older signed INDEX replaced a newer one");
    let cached = fs::read_to_string(cache.join("INDEX")).unwrap();
    assert!(cached.contains("2026-12-01T00:00:00Z") && cached.contains("2.0.0"), "cache was rolled back: {cached}");
}

/// PoC 7: with no key in the keyring the INDEX is accepted unsigned, and
/// with a truncated/corrupt key file the keyring silently becomes empty.
#[test]
fn poc7_empty_or_corrupt_keyring_skips_index_verification() {
    let tmp = tempfile::TempDir::new().unwrap();
    let keys_dir = tmp.path().join("keys");
    fs::create_dir_all(&keys_dir).unwrap();
    fs::write(keys_dir.join("jonerix.pub"), b"truncated-key").unwrap(); // 13 bytes, not 32
    let ks = jpkg::sign::PublicKeySet::load_dir(&keys_dir).unwrap();
    println!("POC7 keyring with one corrupt .pub: is_empty = {}", ks.is_empty());
    // The damaged key is skipped, but named (and logged), not lost silently.
    assert!(ks.skipped().iter().any(|s| s.contains("jonerix.pub")), "skipped: {:?}", ks.skipped());
    let files: Files = Arc::new(Mutex::new(HashMap::new()));
    files.lock().unwrap().insert("INDEX.zst".into(), index("2020-01-01T00:00:00Z", "0.0.1"));
    // no INDEX.zst.sig at all
    let url = serve(files);
    let repo = jpkg::repo::Repo::new(vec![url], ks, tmp.path().join("cache"), "x86_64".into());
    let r = repo.fetch_index();
    match &r {
        Ok(i) => println!("POC7 UNSIGNED index accepted: foo = {}", i.get("foo", "x86_64").unwrap().version),
        Err(e) => println!("POC7 unsigned index rejected: {e}"),
    }
    assert!(r.is_err(), "an unsigned INDEX was accepted with an unusable keyring");
}

/// PoC 8: INDEX `version` flows unchecked into the cache file name.
#[test]
fn poc8_index_version_traversal_in_cache_path() {
    let tmp = tempfile::TempDir::new().unwrap();
    let files: Files = Arc::new(Mutex::new(HashMap::new()));
    let ver = "x/../../../ESCAPED/evil";
    // what the client will request: <name>-<version>-<arch>.jpkg
    files.lock().unwrap().insert(format!("foo-{ver}-x86_64.jpkg"), b"attacker bytes".to_vec());
    // the url crate normalises the dot segments before the request is sent
    files.lock().unwrap().insert("ESCAPED/evil-x86_64.jpkg".into(), b"attacker bytes".to_vec());
    let url = serve(files);
    let cache = tmp.path().join("var/cache/jpkg");
    let repo = jpkg::repo::Repo::new(vec![url], jpkg::sign::PublicKeySet::empty(), cache.clone(), "x86_64".into());
    let r = repo.fetch_package("foo", ver);
    println!("POC8 fetch_package -> {:?}", r.as_ref().map(|p| p.display().to_string()).map_err(|e| e.to_string()));
    let escaped = tmp.path().join("var/ESCAPED/evil-x86_64.jpkg");
    println!("POC8 file written outside the cache dir ({}): {}", escaped.display(), escaped.exists());
    assert!(r.is_err(), "a version with path separators was fetched");
    assert!(!escaped.exists(), "the download escaped the cache directory");
    assert!(!tmp.path().join("var/ESCAPED").exists());
}

// ── PoC 9: the guards that DO hold ──────────────────────────────────────────
fn raw_entry(b: &mut tar::Builder<&mut Vec<u8>>, name: &[u8], kind: tar::EntryType, link: Option<&[u8]>, data: &[u8]) {
    let mut h = tar::Header::new_ustar();
    {
        let old = h.as_old_mut();
        old.name[..name.len()].copy_from_slice(name);
        if let Some(l) = link {
            old.linkname[..l.len()].copy_from_slice(l);
        }
    }
    h.set_entry_type(kind);
    h.set_mode(0o644);
    h.set_size(data.len() as u64);
    h.set_cksum();
    b.append(&h, data).unwrap();
}
fn wrap(tarbuf: Vec<u8>, name: &str) -> JpkgArchive {
    let payload = zstd::encode_all(&tarbuf[..], 1).unwrap();
    let meta = format!("[package]\nname = \"{name}\"\nversion = \"1\"\nlicense = \"MIT\"\narch = \"x86_64\"\n");
    let mut out = Vec::new();
    out.extend_from_slice(b"JPKG\x00\x01\x00\x00");
    out.extend_from_slice(&(meta.len() as u32).to_le_bytes());
    out.extend_from_slice(meta.as_bytes());
    out.extend_from_slice(&payload);
    JpkgArchive::from_bytes(out).unwrap()
}
#[test]
fn poc9_guards_that_hold() {
    let tmp = tempfile::TempDir::new().unwrap();
    let outside = tmp.path().join("HOST-out");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret"), b"s").unwrap();
    let out_s = outside.to_str().unwrap().as_bytes().to_vec();
    let secret = [out_s.clone(), b"/secret".to_vec()].concat();
    let cases: Vec<(&str, Vec<(Vec<u8>, tar::EntryType, Option<Vec<u8>>, Vec<u8>)>)> = vec![
        ("dotdot", vec![(b"../evil".to_vec(), tar::EntryType::Regular, None, b"x".to_vec())]),
        ("nested-dotdot", vec![(b"a/../../evil".to_vec(), tar::EntryType::Regular, None, b"x".to_vec())]),
        ("absolute", vec![([b"/".to_vec(), out_s.clone(), b"/abs-evil".to_vec()].concat(), tar::EntryType::Regular, None, b"x".to_vec())]),
        ("rel-symlink-escape", vec![(b"l".to_vec(), tar::EntryType::Symlink, Some(b"../../x".to_vec()), vec![])]),
        ("write-through-abs-symlink", vec![
            (b"l".to_vec(), tar::EntryType::Symlink, Some(out_s.clone()), vec![]),
            (b"l/evil".to_vec(), tar::EntryType::Regular, None, b"x".to_vec()),
        ]),
        ("hardlink-to-outside", vec![(b"h".to_vec(), tar::EntryType::Link, Some(secret.clone()), vec![])]),
        ("hardlink-via-symlink", vec![
            (b"s".to_vec(), tar::EntryType::Symlink, Some(secret.clone()), vec![]),
            (b"h".to_vec(), tar::EntryType::Link, Some(b"s".to_vec()), vec![]),
        ]),
    ];
    for (name, entries) in cases {
        let root = tmp.path().join(format!("root-{name}"));
        fs::create_dir_all(&root).unwrap();
        let db = InstalledDb::open(&root).unwrap();
        let mut tarbuf = Vec::new();
        {
            let mut b = tar::Builder::new(&mut tarbuf);
            for (n, k, l, d) in &entries {
                if n.len() > 100 || l.as_ref().map_or(false, |l| l.len() > 100) {
                    println!("POC9 {name}: skipped (path too long for a ustar header in this tmp dir)");
                    continue;
                }
                raw_entry(&mut b, n, *k, l.as_deref(), d);
            }
            b.finish().unwrap();
        }
        let res = extract_and_register(&wrap(tarbuf, name), &root, &db);
        let leaked = outside.join("evil").exists()
            || outside.join("abs-evil").exists()
            || tmp.path().join("evil").exists()
            || fs::read_dir(&root).unwrap().filter_map(|e| e.ok()).any(|e| {
                use std::os::unix::fs::MetadataExt;
                e.file_name() == "h" && e.metadata().map(|m| m.nlink() > 1).unwrap_or(false)
            });
        println!(
            "POC9 {name}: result={} ; anything outside the root written/linked: {leaked}",
            match &res { Ok(_) => "Ok".to_string(), Err(e) => format!("Err({})", e.to_string().chars().take(110).collect::<String>()) }
        );
        assert!(!leaked, "{name}: something outside the root was written or linked");
        assert!(res.is_err(), "{name}: the archive was installed");
    }
}
