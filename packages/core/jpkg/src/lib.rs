// Copyright (c) 2026 Jon-Erik G. Storm, Inc., a California Corporation,
// doing business as LAVA GOAT SOFTWARE. All rights reserved.
// SPDX-License-Identifier: MIT

//! jpkg — jonerix package manager (Rust port of jpkg 1.1.5).
//!
//! Goal: byte-equivalent CLI behaviour at every CI call site
//! (`scripts/ci-full-bootstrap.sh`, `scripts/build-all.sh`,
//! `.github/workflows/{full-bootstrap,publish-packages}.yml`).
//!
//! Module map (Rust ↔ C, both relative to `packages/`):
//!
//! - `util`    ↔ jpkg/src/util.c   (logging, sha256, paths, version cmp, license gate, layout audit)
//! - `recipe`  ↔ jpkg/src/toml.c   (recipe.toml + .jpkg metadata + INDEX TOML — uses `toml` crate)
//! - `archive` ↔ jpkg/src/pkg.c    (.jpkg format: magic + LE32 hdr_len + TOML + zstd(tar))
//! - `sign`    ↔ jpkg/src/sign.c   (Ed25519 sign / verify / detached-sig / keygen)
//! - `db`      ↔ jpkg/src/db.c     (installed-pkg state at /var/db/jpkg/installed)
//! - `fetch`   ↔ jpkg/src/fetch.c  (HTTPS via ureq+rustls)
//! - `repo`    ↔ jpkg/src/repo.c   (INDEX TOML, mirror config, sig-verified INDEX.zst)
//! - `deps`    ↔ jpkg/src/deps.c   (topological sort, cycle detection, removal-order)
//! - `cmd`     ↔ jpkg/src/cmd_*.c  (one sub-module per subcommand)
//!
//! .jpkg archive layout (preserved from C jpkg, see audit § 2):
//! ```text
//! [MAGIC: 8 bytes] "JPKG\x00\x01\x00\x00"
//! [HEADER_LEN: 4 bytes LE32]
//! [METADATA: header_len bytes of TOML, UTF-8, not NUL-terminated]
//! [PAYLOAD: zstd-compressed tar archive — to end of file]
//! ```

// Fail the build on any compiler warning — zero-warning policy.
#![deny(warnings)]
#![allow(dead_code)]
// jpkg is your own MIT-licensed source — the Rust port is a translation
// rather than a clean-room rewrite — but we still want the safety budget
// at zero.  `forbid(unsafe_code)` makes any future regression a compile
// error, not a code-review escape.
#![forbid(unsafe_code)]

pub mod archive;
pub mod canon;
pub mod config;
pub mod recipe;
pub mod sign;
pub mod types;
pub mod util;
pub mod validate;

pub mod db;
pub mod deps;
pub mod fetch;
pub mod index_state;
pub mod repo;

pub mod cmd;

/// `JPKG\x00\x01\x00\x00` — see jpkg/src/pkg.h:17-20.  First 4 bytes are the
/// ASCII tag; next 4 are version major/minor in two LE16s (currently 1, 0).
pub const JPKG_MAGIC: [u8; 8] = *b"JPKG\x00\x01\x00\x00";

/// Serialises the unit tests that set process-wide environment variables
/// (`JPKG_ROOT`, `JPKG_ARCH`, `JPKG_MIRROR`, `JPKG_HOST_HOOKS`,
/// `JPKG_SOURCE_CACHE`) or run code that reads them.  The environment is
/// shared by every test thread, so without it `cargo test` with more than
/// one thread (`.cargo/config.toml` asks for one, but a run from another
/// directory or with `--test-threads` does not see that) lets one test
/// change `JPKG_ROOT` under another.  Take it first thing in such a test:
/// `let _env = crate::test_env_lock();`.
#[cfg(test)]
pub(crate) fn test_env_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    // A test that panicked while holding it leaves nothing to repair.
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}
