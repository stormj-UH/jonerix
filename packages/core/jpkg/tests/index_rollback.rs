// Copyright (c) 2026 Jon-Erik G. Storm, Inc., a California Corporation,
// doing business as LAVA GOAT SOFTWARE. All rights reserved.
// SPDX-License-Identifier: MIT

//! `jpkg update` against two loopback mirrors listed in mirrors.conf: an
//! INDEX older than one already accepted from either mirror is refused, from
//! whichever mirror it comes, and the output names the mirror that supplied
//! the INDEX.  Drives the built binary; everything stays in a TempDir.

use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

type Files = Arc<Mutex<HashMap<String, Vec<u8>>>>;

const NEW: &str = "2026-12-01T00:00:00Z";
const OLD: &str = "2026-01-01T00:00:00Z";

/// Loopback HTTP server: GET /<name> answers files[name] or 404.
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

fn index_zst(ts: &str, ver: &str) -> Vec<u8> {
    let t = format!(
        "[foo-x86_64]\nversion = \"{ver}\"\nlicense = \"MIT\"\ndescription = \"d\"\narch = \"x86_64\"\nsha256 = \"{}\"\nsize = 1\n\n[meta]\ntimestamp = \"{ts}\"\n",
        "0".repeat(64)
    );
    zstd::encode_all(t.as_bytes(), 3).unwrap()
}

fn publish(files: &Files, sk: &ed25519_dalek::SigningKey, ts: &str, ver: &str) {
    let idx = index_zst(ts, ver);
    let mut f = files.lock().unwrap();
    f.insert("INDEX.zst".into(), idx.clone());
    f.insert("INDEX.zst.sig".into(), jpkg::sign::sign_detached(sk, &idx).to_vec());
}

fn take_down(files: &Files) {
    files.lock().unwrap().clear();
}

/// A root that trusts `sk` and lists the two mirrors, A first.
fn root_with_two_mirrors(tmp: &Path, sk: &ed25519_dalek::SigningKey, a: &str, b: &str) -> PathBuf {
    let root = tmp.join("root");
    fs::create_dir_all(root.join("etc/jpkg/keys")).unwrap();
    jpkg::sign::write_public_key(&root.join("etc/jpkg/keys/test.pub"), &sk.verifying_key()).unwrap();
    fs::write(root.join("etc/jpkg/mirrors.conf"), format!("{a}\n{b}\n")).unwrap();
    root
}

fn update(root: &Path, env: &[(&str, &str)]) -> (i32, String) {
    let mut c = Command::new(env!("CARGO_BIN_EXE_jpkg"));
    c.arg("update")
        .env("JPKG_ROOT", root)
        .env("JPKG_ARCH", "x86_64")
        .env_remove("JPKG_MIRROR")
        .env_remove("JPKG_ALLOW_INDEX_ROLLBACK")
        .env_remove("JPKG_ALLOW_HTTP");
    for (k, v) in env {
        c.env(k, v);
    }
    let o = c.output().unwrap();
    let mut s = String::from_utf8_lossy(&o.stdout).to_string();
    s.push_str(&String::from_utf8_lossy(&o.stderr));
    (o.status.code().unwrap_or(-1), s)
}

fn cached_version(root: &Path) -> String {
    let t = fs::read_to_string(root.join("var/cache/jpkg/INDEX")).unwrap_or_default();
    t.lines().find(|l| l.starts_with("version")).unwrap_or("").to_string()
}

#[test]
fn a_failed_primary_does_not_let_a_secondary_roll_the_host_back() {
    let tmp = tempfile::TempDir::new().unwrap();
    let sk = jpkg::sign::keygen();
    let a: Files = Arc::new(Mutex::new(HashMap::new()));
    let b: Files = Arc::new(Mutex::new(HashMap::new()));
    let (ua, ub) = (serve(a.clone()), serve(b.clone()));
    let root = root_with_two_mirrors(tmp.path(), &sk, &ua, &ub);

    publish(&a, &sk, NEW, "2.0.0");
    publish(&b, &sk, OLD, "1.0.0");
    let (rc, out) = update(&root, &[]);
    assert_eq!(rc, 0, "{out}");
    assert!(out.contains(&format!("Updated package index from {ua}")), "{out}");

    // A replays the old INDEX while B is down: refused.
    publish(&a, &sk, OLD, "1.0.0");
    take_down(&b);
    let (rc, out) = update(&root, &[]);
    assert_eq!(rc, 1, "{out}");
    assert_eq!(cached_version(&root), "version = \"2.0.0\"");

    // A is down and B, never used, serves the old INDEX: refused as well.
    take_down(&a);
    publish(&b, &sk, OLD, "1.0.0");
    let (rc, out) = update(&root, &[]);
    assert_eq!(rc, 1, "{out}");
    assert!(out.contains(&format!("refusing the INDEX from {ub}")), "{out}");
    assert!(out.contains(&format!("already accepted from {ua}, another mirror of the same list")), "{out}");
    assert_eq!(cached_version(&root), "version = \"2.0.0\"");

    // B catches up: accepted, and the output names B, not A.
    publish(&b, &sk, NEW, "2.0.0");
    let (rc, out) = update(&root, &[]);
    assert_eq!(rc, 0, "{out}");
    assert!(out.contains(&format!("Updated package index from {ub}")), "{out}");
    assert!(!out.contains("check the mirror order"), "{out}");
}

#[test]
fn a_refusal_on_one_mirror_is_not_undone_by_the_next() {
    let tmp = tempfile::TempDir::new().unwrap();
    let sk = jpkg::sign::keygen();
    let a: Files = Arc::new(Mutex::new(HashMap::new()));
    let b: Files = Arc::new(Mutex::new(HashMap::new()));
    let (ua, ub) = (serve(a.clone()), serve(b.clone()));
    let root = root_with_two_mirrors(tmp.path(), &sk, &ua, &ub);
    publish(&a, &sk, NEW, "2.0.0");
    let (rc, out) = update(&root, &[]);
    assert_eq!(rc, 0, "{out}");

    publish(&a, &sk, OLD, "1.0.0");
    publish(&b, &sk, OLD, "1.0.0");
    let (rc, out) = update(&root, &[]);
    assert_eq!(rc, 1, "{out}");
    assert_eq!(cached_version(&root), "version = \"2.0.0\"");

    // The documented override accepts it on purpose, and lowers the record
    // of both mirrors, so the next run needs no override.
    let (rc, out) = update(&root, &[("JPKG_ALLOW_INDEX_ROLLBACK", "1")]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(cached_version(&root), "version = \"1.0.0\"");
    take_down(&a);
    let (rc, out) = update(&root, &[]);
    assert_eq!(rc, 0, "{out}");
    assert!(out.contains(&format!("Updated package index from {ub}")), "{out}");
}

#[test]
fn a_pinned_release_tag_is_judged_on_its_own_and_raises_no_warning_later() {
    // jpkg conform sets JPKG_MIRROR to a release tag whose INDEX is newer
    // than the rolling one; the configured list ignores the tag's mark.
    let tmp = tempfile::TempDir::new().unwrap();
    let sk = jpkg::sign::keygen();
    let rolling: Files = Arc::new(Mutex::new(HashMap::new()));
    let tag: Files = Arc::new(Mutex::new(HashMap::new()));
    let (ur, ut) = (serve(rolling.clone()), serve(tag.clone()));
    let root = tmp.path().join("root");
    fs::create_dir_all(root.join("etc/jpkg/keys")).unwrap();
    jpkg::sign::write_public_key(&root.join("etc/jpkg/keys/test.pub"), &sk.verifying_key()).unwrap();
    fs::write(root.join("etc/jpkg/mirrors.conf"), format!("{ur}\n")).unwrap();

    publish(&rolling, &sk, OLD, "1.0.0");
    publish(&tag, &sk, NEW, "2.0.0");
    let (rc, out) = update(&root, &[("JPKG_MIRROR", &ut)]);
    assert_eq!(rc, 0, "{out}");
    let (rc, out) = update(&root, &[]);
    assert_eq!(rc, 0, "{out}");
    assert!(out.contains(&format!("Updated package index from {ur}")), "{out}");
    assert!(!out.contains("older than"), "no warning about the tag: {out}");
    // And the tag, pinned again, is not held back by the rolling list.
    let (rc, out) = update(&root, &[("JPKG_MIRROR", &ut)]);
    assert_eq!(rc, 0, "{out}");
}
