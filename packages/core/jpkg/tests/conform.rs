// Copyright (c) 2026 Jon-Erik G. Storm, Inc., a California Corporation,
// doing business as LAVA GOAT SOFTWARE. All rights reserved.
// SPDX-License-Identifier: MIT

//! bin/jpkg-conform: the release version is checked, anchored at both ends,
//! and the jpkg it drives must honour JPKG_MIRROR, before the script
//! touches anything.  The rest of the script acts on the
//! live host and is exercised in a throwaway root, not here.

use std::path::{Path, PathBuf};
use std::process::Command;

fn script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("bin/jpkg-conform")
}

/// mksh where it exists (jonerix), else the system sh.
fn shell() -> &'static str {
    if Path::new("/bin/mksh").exists() {
        "/bin/mksh"
    } else {
        "/bin/sh"
    }
}

/// `version_ok` as the script defines it, run on `v`.
fn version_ok(v: &str) -> bool {
    let text = std::fs::read_to_string(script()).unwrap();
    let start = text.find("version_ok() {").expect("version_ok in the script");
    let end = start + text[start..].find("\n}\n").expect("end of version_ok") + 3;
    let func = &text[start..end];
    Command::new(shell())
        .arg("-c")
        .arg(format!("{func}\nversion_ok \"$1\""))
        .arg("conform-test")
        .arg(v)
        .status()
        .unwrap()
        .success()
}

#[test]
fn version_check_is_anchored() {
    for good in ["1.2.5", "1.1.6", "1.2.4e", "10.20.30", "0.0.1"] {
        assert!(version_ok(good), "{good} must pass");
    }
    for bad in [
        "", "1.2", "1.2.3.4", "1.2.4ee", "1.2.4E", "a.b.c", ".1.2.3", "1.2.3.", "1..2.3", "1.2.3-r1",
        "1.2.3/../../x", "../1.2.3", "1.2.3;id", "1.2.3 x", "1.2.3\nx", "1.2.3x.4",
    ] {
        assert!(!version_ok(bad), "{bad:?} must be refused");
    }
}

#[test]
fn bad_version_exits_2_before_doing_anything() {
    for bad in ["1.2", "1.2.3/../x", "v1.2.3;id", "1.2.3.4"] {
        let out = Command::new(shell()).arg(script()).arg(bad).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{bad}: {out:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("version must be x.y.z"), "{bad}: {err}");
    }
}

#[test]
fn script_no_longer_edits_the_mirror_config() {
    let text = std::fs::read_to_string(script()).unwrap();
    let code: String = text.lines().filter(|l| !l.trim_start().starts_with('#')).collect::<Vec<_>>().join("\n");
    assert!(!code.contains("repos.conf"), "conform must not write repos.conf");
    assert!(code.contains("export JPKG_MIRROR"));
    assert!(code.contains("regen.sh"));
}

/// `jpkg_honours_mirror` as the script defines it, with `jpkg --version`
/// printing `reported`.
fn honours_mirror(reported: &str) -> bool {
    let text = std::fs::read_to_string(script()).unwrap();
    let start = text.find("jpkg_honours_mirror() {").expect("jpkg_honours_mirror in the script");
    let end = start + text[start..].find("\n}\n").expect("end of jpkg_honours_mirror") + 3;
    let func = &text[start..end];
    Command::new(shell())
        .arg("-c")
        .arg(format!("R=$1\njpkg() {{ printf '%s\\n' \"$R\"; }}\n{func}\njpkg_honours_mirror"))
        .arg("conform-test")
        .arg(reported)
        .status()
        .unwrap()
        .success()
}

#[test]
fn only_a_jpkg_that_honours_jpkg_mirror_is_driven() {
    for ok in ["jpkg 2.2.14", "jpkg 2.2.15", "jpkg 2.3.0", "jpkg 3.0.0", "jpkg 2.10.1"] {
        assert!(honours_mirror(ok), "{ok} must be accepted");
    }
    for old in ["jpkg 2.2.13", "jpkg 2.1.99", "jpkg 1.9.20", "", "jpkg", "jpkg 2.2", "jpkg-local 2.2.14"] {
        assert!(!honours_mirror(old), "{old:?} must be refused");
    }
}

#[test]
fn an_older_jpkg_on_path_stops_conform_before_any_update() {
    let tmp = tempfile::TempDir::new().unwrap();
    let log = tmp.path().join("calls");
    let fake = tmp.path().join("jpkg");
    std::fs::write(
        &fake,
        format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\n[ \"$1\" = --version ] && echo 'jpkg 2.2.13'\nexit 0\n",
            log.display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:/usr/bin:/bin", tmp.path().display());
    let out = Command::new(shell()).arg(script()).arg("1.2.5").env("PATH", path).output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("needs jpkg 2.2.14 or later") && err.contains("jpkg 2.2.13"), "{err}");
    let calls = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(calls.lines().all(|l| l == "--version"), "only --version may run: {calls:?}");
}

/// Exercise the real selection loop with fake metadata and a logging jpkg.
/// No host paths or actual package manager are used.
fn run_selection(refuse: bool) -> String {
    let script = std::fs::read_to_string(script()).unwrap();
    let start = script.find("pinned_list=").unwrap();
    let end = script.find("# ---------------- step 5:").unwrap();
    let tmp = tempfile::TempDir::new().unwrap();
    let fixture = r#"
set -eu
TMPDIR=$PWD
ARCH=aarch64
TAG=v1.2.5
db_installed=$PWD/installed
index_file=$PWD/INDEX
for pkg in libressl toybox nginx jpkg libressl-libs; do
    mkdir -p "$db_installed/$pkg"
    echo 'version = "1"' > "$db_installed/$pkg/metadata.toml"
done
for pkg in libressl jpkg nginx toybox libressl-libs; do
    echo "[$pkg-aarch64]"
    echo 'version = "2"'
    echo "[$pkg-x86_64]"
    echo 'version = "3"'
done > "$index_file"
jpkg() {
    echo "$*" >> calls
    if [ "$2" = libressl ] && [ "$REFUSE" = yes ]; then return 1; fi
    if [ "$2" = nginx ]; then return 0; fi
    if [ "$1" = install ]; then shift; fi
    echo 'version = "2"' > "$db_installed/$2/metadata.toml"
}
"#;
    let out = Command::new(shell())
        .current_dir(tmp.path())
        .env("REFUSE", if refuse { "yes" } else { "no" })
        .arg("-c")
        .arg(format!("{fixture}\n{}\necho \"$failed $fixed $drift\" >> calls", &script[start..end]))
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    std::fs::read_to_string(tmp.path().join("calls")).unwrap()
}

#[test]
fn conform_defers_libressl_but_keeps_jpkg_first_and_supports_older_pins() {
    assert_eq!(run_selection(false),
        "upgrade jpkg\nupgrade nginx\ninstall --force nginx\nupgrade toybox\nupgrade libressl-libs\nupgrade libressl\n0 5 5\n");
}

#[test]
fn refused_retirement_is_a_failure_and_is_never_forced() {
    assert_eq!(run_selection(true),
        "upgrade jpkg\nupgrade nginx\ninstall --force nginx\nupgrade toybox\nupgrade libressl-libs\nupgrade libressl\n1 4 5\n");
}
