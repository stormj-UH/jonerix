// Copyright (c) 2026 Jon-Erik G. Storm, Inc., a California Corporation,
// doing business as LAVA GOAT SOFTWARE. All rights reserved.
// SPDX-License-Identifier: MIT

//! The one validator for package names, versions and architecture strings.
//!
//! All three end up as path components: `var/db/jpkg/installed/<name>/`,
//! `var/cache/jpkg/<name>-<version>-<arch>.jpkg`, the URL of a package on a
//! mirror and the output file of `jpkg build`.  They arrive from places
//! jpkg does not control: the INDEX, the header of a `.jpkg`, a recipe and
//! the command line.  Every such string passes through this module before
//! it is joined to a path.
//!
//! # Rules
//!
//! * name: 1 to 128 bytes, first byte an ASCII letter or digit, the rest
//!   letters, digits, `_`, `+`, `.` or `-`.
//! * version: 1 to 128 bytes, first byte an ASCII letter or digit, the rest
//!   letters, digits, `.`, `_`, `+`, `~` or `-`.
//! * architecture: 1 to 32 bytes of lower-case letters, digits or `_`.
//! * no `..` anywhere in a name or version.
//!
//! So none of them can hold `/`, a NUL, white space, a quote or a shell
//! metacharacter, be `.` or `..`, or start with `-` or `.`.

use std::fmt;

/// Longest accepted name or version, in bytes.
pub const MAX_LEN: usize = 128;
/// Longest accepted architecture string, in bytes.
pub const MAX_ARCH_LEN: usize = 32;

/// A string that failed validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invalid {
    /// What the string was meant to be: "package name", "version", ...
    pub kind: &'static str,
    /// The offending string, shortened for display.
    pub value: String,
    /// Why it was refused.
    pub reason: &'static str,
}

impl fmt::Display for Invalid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid {} {:?}: {}", self.kind, self.value, self.reason)
    }
}

impl std::error::Error for Invalid {}

fn invalid(kind: &'static str, value: &str, reason: &'static str) -> Invalid {
    // Keep a hostile string from flooding the terminal.
    let mut shown: String = value.chars().take(64).collect();
    if shown.len() < value.len() {
        shown.push_str("...");
    }
    Invalid { kind, value: shown, reason }
}

fn check(kind: &'static str, s: &str, max: usize, extra: &[u8]) -> Result<(), Invalid> {
    let b = s.as_bytes();
    if b.is_empty() {
        return Err(invalid(kind, s, "empty"));
    }
    if b.len() > max {
        return Err(invalid(kind, s, "too long"));
    }
    if !b[0].is_ascii_alphanumeric() {
        return Err(invalid(kind, s, "must start with a letter or digit"));
    }
    if !b.iter().all(|c| c.is_ascii_alphanumeric() || extra.contains(c)) {
        return Err(invalid(kind, s, "holds a character that is not allowed"));
    }
    if s.contains("..") {
        return Err(invalid(kind, s, "holds '..'"));
    }
    Ok(())
}

/// Validate a package name.
pub fn package_name(s: &str) -> Result<(), Invalid> {
    check("package name", s, MAX_LEN, b"_+.-")
}

/// Validate a package version.
pub fn version(s: &str) -> Result<(), Invalid> {
    check("package version", s, MAX_LEN, b"._+~-")
}

/// Validate an architecture string.
pub fn arch(s: &str) -> Result<(), Invalid> {
    let kind = "architecture";
    let b = s.as_bytes();
    if b.is_empty() {
        return Err(invalid(kind, s, "empty"));
    }
    if b.len() > MAX_ARCH_LEN {
        return Err(invalid(kind, s, "too long"));
    }
    if !b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_') {
        return Err(invalid(kind, s, "holds a character that is not allowed"));
    }
    Ok(())
}

/// Validate every name in `names` (dependency, `replaces` and `conflicts`
/// lists).
pub fn package_names<'a>(names: impl IntoIterator<Item = &'a String>) -> Result<(), Invalid> {
    for n in names {
        package_name(n)?;
    }
    Ok(())
}

/// Validate the three parts of a package file name
/// (`<name>-<version>-<arch>.jpkg`) at once.
pub fn package_file_parts(name: &str, ver: &str, architecture: &str) -> Result<(), Invalid> {
    package_name(name)?;
    version(ver)?;
    arch(architecture)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    #[test]
    fn accepts_the_names_jonerix_uses() {
        for n in ["jpkg", "llvm-extra", "python3", "jonerix-ntp-http-bootstrap", "libstdc++", "foo_bar", "gtk+3.0", "7zip", "Xorg"] {
            assert!(package_name(n).is_ok(), "{n}");
        }
        for v in ["2.2.14", "0.5.0-git20250127", "1.0.8-r3", "2026f", "6.6-20261212", "R16B03", "1.2~rc1", "1.0+b2"] {
            assert!(version(v).is_ok(), "{v}");
        }
        for a in ["x86_64", "aarch64", "riscv64", "armv7l"] {
            assert!(arch(a).is_ok(), "{a}");
        }
    }

    #[test]
    fn refuses_anything_that_changes_a_path() {
        let bad_names = [
            "", ".", "..", "../x", "a/b", "/abs", "a/../b", "-rf", ".hidden", "a..b", "a b", "a\tb", "a\nb", "a\0b",
            "a'b", "a\"b", "a$b", "a;b", "a*b", "a\\b", "a:b", "\u{e9}t\u{e9}", "../../../../../escaped-db",
        ];
        for n in bad_names {
            assert!(package_name(n).is_err(), "name {n:?} must be refused");
            assert!(version(n).is_err(), "version {n:?} must be refused");
            assert!(arch(n).is_err(), "arch {n:?} must be refused");
        }
        assert!(version("x/../../../ESCAPED/evil").is_err());
        assert!(package_name(&"a".repeat(MAX_LEN)).is_ok());
        assert!(package_name(&"a".repeat(MAX_LEN + 1)).is_err());
        assert!(version(&"1".repeat(MAX_LEN + 1)).is_err());
        assert!(arch(&"a".repeat(MAX_ARCH_LEN + 1)).is_err());
        assert!(arch("x86-64").is_err());
        assert!(arch("X86_64").is_err());
        assert!(package_name("a~b").is_err(), "'~' is a version character only");
    }

    #[test]
    fn error_names_the_field_and_shortens_the_value() {
        let e = package_name(&"/".repeat(500)).unwrap_err();
        assert_eq!(e.kind, "package name");
        assert!(e.value.len() < 80);
        assert!(e.to_string().starts_with("invalid package name"));
    }

    /// Recipes of the jonerix tree this crate sits in (absent when the crate
    /// is built from a copy of its own directory only).
    pub(crate) fn tree_recipes() -> Vec<PathBuf> {
        let packages = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut out = Vec::new();
        for tier in ["core", "develop", "extra"] {
            let Ok(rd) = std::fs::read_dir(packages.join(tier)) else { continue };
            for e in rd.flatten() {
                let r = e.path().join("recipe.toml");
                if r.is_file() {
                    out.push(r);
                }
            }
        }
        out.sort();
        out
    }

    #[test]
    fn every_recipe_in_the_tree_passes() {
        let recipes = tree_recipes();
        if recipes.is_empty() {
            eprintln!("skipped: no jonerix tree around this crate");
            return;
        }
        let mut checked = 0;
        for path in &recipes {
            let r = crate::recipe::Recipe::from_file(path)
                .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            let name = r.package.name.as_deref().unwrap_or("");
            let ver = r.package.version.as_deref().unwrap_or("");
            package_name(name).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            version(ver).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            if let Some(a) = r.package.arch.as_deref() {
                arch(a).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            }
            let lists = [&r.package.replaces, &r.package.conflicts, &r.depends.runtime, &r.depends.build];
            for l in lists {
                package_names(l.iter()).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            }
            // The licence gate is not what is tested here (the tree holds
            // one recipe jpkg refuses to build for its licence).
            match r.validate() {
                Ok(()) | Err(crate::recipe::RecipeError::BadLicense(_)) => {}
                Err(e) => panic!("{}: {e}", path.display()),
            }
            checked += 1;
        }
        eprintln!("validated {checked} recipes");
        assert!(checked >= 100, "expected the whole tree, found {checked} recipes");
    }

    /// With JPKG_TEST_INDEX_DIR set to a directory of decompressed INDEX
    /// files (any depth), every section of every file must pass and none
    /// may be dropped by the parser.
    #[test]
    fn every_entry_of_the_published_indexes_passes() {
        let Ok(dir) = std::env::var("JPKG_TEST_INDEX_DIR") else {
            eprintln!("skipped (set JPKG_TEST_INDEX_DIR to a directory of INDEX files)");
            return;
        };
        let mut files = 0;
        let mut entries = 0;
        for e in walkdir::WalkDir::new(&dir).into_iter().flatten() {
            if e.file_name() != "INDEX" || !e.file_type().is_file() {
                continue;
            }
            let text = std::fs::read_to_string(e.path()).unwrap();
            let raw: std::collections::BTreeMap<String, toml::Value> = toml::from_str(&text).unwrap();
            let sections = raw.keys().filter(|k| k.as_str() != "meta").count();
            let idx = crate::recipe::Index::parse(&text).unwrap();
            assert_eq!(idx.entries.len(), sections, "{}: the parser dropped entries", e.path().display());
            assert!(idx.timestamp.is_some(), "{}: no [meta] timestamp", e.path().display());
            for (key, ent) in &idx.entries {
                let name = key.strip_suffix(&format!("-{}", ent.arch)).expect("key is name-arch");
                package_file_parts(name, &ent.version, &ent.arch)
                    .unwrap_or_else(|err| panic!("{} [{key}]: {err}", e.path().display()));
                package_names(ent.depends.iter()).unwrap_or_else(|err| panic!("{} [{key}]: {err}", e.path().display()));
            }
            files += 1;
            entries += idx.entries.len();
        }
        eprintln!("validated {entries} entries in {files} INDEX files");
        assert!(files > 0, "no INDEX file below {dir}");
    }
}
