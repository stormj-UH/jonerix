//! Checks on the source tree itself: the statements the README makes
//! about the code are tested here, so they cannot go stale unnoticed.

use std::fs;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            rust_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// The code part of a line: what precedes a `//` comment.
fn code(line: &str) -> &str {
    line.split("//").next().unwrap_or("")
}

#[test]
fn every_unsafe_block_has_a_safety_comment() {
    let mut files = Vec::new();
    rust_files(&root().join("src"), &mut files);
    assert!(files.len() >= 10, "source files not found: {:?}", files);
    let mut blocks = 0;
    let mut missing = Vec::new();
    for file in &files {
        let text = fs::read_to_string(file).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        for (i, line) in lines.iter().enumerate() {
            if !code(line).contains("unsafe {") {
                continue;
            }
            blocks += 1;
            // The comment sits directly above the block, or above the
            // statement the block is part of.
            let from = i.saturating_sub(12);
            if !lines[from..=i].iter().any(|l| l.contains("SAFETY")) {
                missing.push(format!("{}:{}", file.strip_prefix(root()).unwrap().display(), i + 1));
            }
        }
    }
    assert!(blocks >= 20, "only {} unsafe blocks found; is the scan broken?", blocks);
    assert!(missing.is_empty(), "unsafe blocks without a SAFETY comment: {:?}", missing);
}

/// The C library declares open() and ioctl() with variable argument
/// lists. Rust 1.100 rejects a declaration of a symbol the standard
/// library uses when its shape differs from the C one, so 0.1.1 (which
/// declared a fixed third argument for open) no longer compiled there.
#[test]
fn c_variadic_functions_are_declared_variadic() {
    let text = fs::read_to_string(root().join("src/syscall.rs")).unwrap();
    for name in ["open", "ioctl", "syscall", "fcntl"] {
        let decl = text
            .lines()
            .find(|l| code(l).trim_start().starts_with(&format!("pub fn {}(", name)))
            .unwrap_or_else(|| panic!("no declaration of {}", name));
        assert!(decl.contains(", ...)"), "{} is not declared variadic: {}", name, decl.trim());
    }
}

#[test]
fn no_external_crates() {
    let lock = fs::read_to_string(root().join("Cargo.lock")).unwrap();
    assert_eq!(lock.matches("[[package]]").count(), 1, "Cargo.lock lists more than this crate:\n{}", lock);
    let manifest = fs::read_to_string(root().join("Cargo.toml")).unwrap();
    assert!(!manifest.contains("dependencies]"), "Cargo.toml declares dependencies");
}

#[test]
fn version_and_licence_agree_everywhere() {
    let version = env!("CARGO_PKG_VERSION");
    let lock = fs::read_to_string(root().join("Cargo.lock")).unwrap();
    assert!(lock.contains(&format!("name = \"jonerix-util\"\nversion = \"{}\"", version)), "Cargo.lock is not at {}", version);
    let readme = fs::read_to_string(root().join("README.md")).unwrap();
    assert!(readme.contains(&format!("## Changes in {}", version)), "README has no section for {}", version);
    // One licence: the LICENSE file's.
    let licence = fs::read_to_string(root().join("LICENSE")).unwrap();
    assert!(licence.starts_with("MIT License"), "LICENSE is not the MIT licence");
    assert_eq!(env!("CARGO_PKG_LICENSE"), "MIT");
    assert!(readme.contains("\n## License\n\nMIT."), "README states another licence");
    for other in ["0BSD", "BSD-2", "BSD-3", "Apache", "ISC"] {
        assert!(!readme.contains(other), "README mentions {}", other);
    }
}

#[test]
fn every_binary_the_readme_lists_is_built() {
    let readme = fs::read_to_string(root().join("README.md")).unwrap();
    let manifest = fs::read_to_string(root().join("Cargo.toml")).unwrap();
    for (name, exe) in [
        ("lscpu", env!("CARGO_BIN_EXE_lscpu")),
        ("hwclock", env!("CARGO_BIN_EXE_hwclock")),
        ("ionice", env!("CARGO_BIN_EXE_ionice")),
        ("nsenter", env!("CARGO_BIN_EXE_nsenter")),
        ("chsh", env!("CARGO_BIN_EXE_chsh")),
    ] {
        assert!(readme.contains(&format!("| `{}`", name)), "README does not list {}", name);
        assert!(manifest.contains(&format!("name = \"{}\"", name)), "Cargo.toml does not list {}", name);
        assert!(Path::new(exe).is_file(), "{} was not built", exe);
    }
    assert_eq!(manifest.matches("[[bin]]").count(), 5);
}
