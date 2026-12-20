// Copyright (c) 2026 Jon-Erik G. Storm, Inc., a California Corporation,
// doing business as LAVA GOAT SOFTWARE. All rights reserved.
// SPDX-License-Identifier: MIT

//! Repository state: INDEX fetch, signature verification, cache management,
//! and package download.  Rust port of `jpkg/src/repo.c`.
//!
//! # Invariants
//!
//! 1. **INDEX format**: the repository INDEX is a zstd-compressed TOML file
//!    (`INDEX.zst`) served flat under each mirror base URL.  The TOML section
//!    key for each entry is `"name-arch"` (e.g. `"toybox-x86_64"`), matching
//!    the format produced by `gen-index.sh`.  Any INDEX file whose section keys
//!    do not follow this convention will silently produce empty lookup results
//!    from [`crate::recipe::Index::get`].
//!
//! 2. **Signature policy semantics**: the [`SignaturePolicy`] enum controls
//!    what happens when a package's embedded `[signature]` block is missing or
//!    was signed by an unknown key.  A *present-but-invalid* signature is ALWAYS
//!    an error regardless of policy — this protects against tampered packages
//!    that happen to carry a syntactically valid but cryptographically wrong
//!    signature.  Policy only governs the *absent* and *unknown-key* cases.
//!    Callers must not interpret `Warn` as permission to ignore invalid
//!    signatures.
//!
//! 3. **Cache atomicity**: [`Repo::fetch_index`] writes the decompressed INDEX
//!    to `cache_dir/INDEX` via a temporary file that is renamed into place.
//!    Concurrent readers therefore never observe a partially written cache file.
//!    A failed fetch leaves the previous cache file intact, which
//!    [`Repo::load_cached_index`] can still serve.  The cache file is always
//!    mode 0644 (the INDEX is public, signed data) so unprivileged read-only
//!    verbs can use it; read-only verbs go through
//!    [`Repo::load_index_for_query`], which treats a failed cache write as a
//!    warning instead of discarding a verified index.
//!
//! 4. **TLS guarantees**: all HTTPS fetches use the `ureq` + `rustls` stack.
//!    The trust anchors are the host's CA bundle when it is usable and a
//!    compiled-in set otherwise; see [`crate::fetch::root_store`].  Plain
//!    http is refused except for loopback mirrors and `JPKG_ALLOW_HTTP=1`.
//!
//! 5. **Timeout bounds**: connect and read timeouts are 30 seconds each
//!    (matching the C `--connect-timeout 30` curl flag).  A stalled mirror will
//!    block for up to 60 seconds before [`FetchError::Timeout`] is returned and
//!    the next mirror is tried.
//!
//! On-mirror URL layout (matches publish-packages.yml + gen-index.sh):
//!   INDEX:   `<mirror_base>/INDEX.zst`
//!   SIG:     `<mirror_base>/INDEX.zst.sig`
//!   PACKAGE: `<mirror_base>/<name>-<version>-<arch>.jpkg`
//!   (legacy) `<mirror_base>/<name>-<version>.jpkg`
//!
//! 6. **INDEX verification** ([`Repo::fetch_index`]), per mirror, in order:
//!    `INDEX.zst` (at most 16 MiB) and `INDEX.zst.sig` (exactly 64 bytes)
//!    come from the same mirror; the signature must verify against the
//!    keyring; the INDEX is decompressed (at most 64 MiB) and parsed; its
//!    `[meta] timestamp` is compared with the newest one recorded for any
//!    mirror of the list in use ([`crate::index_state`]) and an older INDEX
//!    is refused; only then is the cache replaced.  A mirror that fails any
//!    step is skipped for the next one, whose INDEX is judged against the
//!    same marks.  With `signature_policy = "require"` (the default)
//!    an empty keyring is an error, not a reason to skip verification, and
//!    a signed INDEX must carry a timestamp.

use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::recipe::Index;
use crate::sign::PublicKeySet;

use crate::fetch::{
    download_limited, download_via_mirrors_to_limited, join_mirror, FetchError, MAX_INDEX_BYTES,
    MAX_INDEX_ZST_BYTES, MAX_PACKAGE_BYTES, MAX_SIGNATURE_BYTES,
};
use crate::index_state::{self, IndexState, Loaded, Verdict};

#[cfg(not(test))]
const INDEX_SIGNATURE_RETRY_DELAYS_MS: &[u64] = &[1_000, 2_000, 4_000, 8_000];
#[cfg(test)]
const INDEX_SIGNATURE_RETRY_DELAYS_MS: &[u64] = &[0, 0, 0, 0];

/// Mirror used when neither `mirrors.conf` nor `repos.conf` exists.
pub const DEFAULT_MIRROR: &str = "https://github.com/stormj-UH/jonerix/releases/download/packages";

// ---------------------------------------------------------------------------
// SignaturePolicy
// ---------------------------------------------------------------------------

/// Policy for per-package signature verification at install time.
///
/// Applied by `cmd::install` (the network install path) after the sha256
/// check passes.  Controls what happens when a package has no
/// `[signature]` section, has a signature signed by a key not in the local
/// keyring, or is otherwise unverifiable.  A present-but-invalid signature
/// is ALWAYS an error regardless of policy — that's tampering.
///
/// Note: `jpkg-local install <file.jpkg>` and `jpkg build` deliberately
/// bypass this verification entirely.  Local files and freshly-built
/// recipes are trusted by virtue of being on the local filesystem; only
/// the network-fetched install path enforces the policy.
///
/// Phase 2 (jpkg 2.2.0+, after a transition period during which every
/// .jpkg in INDEX was bulk-resigned) flipped the default from `Warn`
/// to `Require`. `etc/jpkg/repos.conf` can still set `signature_policy =
/// "warn"` or `"ignore"` to opt out per-host.
#[derive(Copy, Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SignaturePolicy {
    /// Missing OR unknown-key signature → ERROR. Present-but-invalid → ERROR.
    /// This is the default in jpkg 2.2.0+.
    #[default]
    Require,
    /// Missing signature → log WARN, accept. Unknown key → log WARN, accept.
    /// Present-but-invalid signature → ERROR. Default in jpkg 2.0.x–2.1.x.
    Warn,
    /// Missing signature → silently accept. Unknown key → silently accept.
    /// Present-but-invalid still ERRORs.
    Ignore,
}

// ---------------------------------------------------------------------------
// Error type
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum RepoError {
    Fetch(FetchError),
    Sign(crate::sign::SignError),
    Recipe(crate::recipe::RecipeError),
    Zstd(std::io::Error),
    Io(std::io::Error),
    NoMirrors,
    /// sig verify failed AND at least one key was loaded
    SignatureRejected,
    PackageNotFound {
        name: String,
        arch: String,
    },
    /// Every mirror that answered offered an INDEX older than the newest
    /// one already accepted from it.
    IndexRollback {
        mirror: String,
        offered: String,
        seen: String,
        /// The mirror of the same list whose mark `seen` is (may be
        /// `mirror` itself).
        from: String,
    },
    /// Signatures are required and the signed INDEX has no usable
    /// `[meta] timestamp`.
    IndexTimestamp {
        mirror: String,
        reason: String,
    },
    /// A name, version or architecture failed [`crate::validate`].
    Invalid(crate::validate::Invalid),
}

impl std::fmt::Display for RepoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RepoError::Fetch(e) => write!(f, "fetch error: {e}"),
            RepoError::Sign(e) => write!(f, "signature error: {e}"),
            RepoError::Recipe(e) => write!(f, "index parse error: {e}"),
            RepoError::Zstd(e) => write!(f, "zstd decompression error: {e}"),
            RepoError::Io(e) => write!(f, "I/O error: {e}"),
            RepoError::NoMirrors => write!(f, "no repository mirrors configured"),
            RepoError::SignatureRejected => {
                write!(f, "INDEX signature verification failed")
            }
            RepoError::PackageNotFound { name, arch } => {
                write!(f, "package not found: {name} ({arch})")
            }
            RepoError::IndexRollback { mirror, offered, seen, from } => {
                let source = if index_state::mirror_key(from) == index_state::mirror_key(mirror) {
                    "this mirror".to_owned()
                } else {
                    format!("{from}, another mirror of the same list")
                };
                write!(
                    f,
                    "refusing the INDEX from {mirror}: it is dated {offered}, older than the one \
                     already accepted from {source} ({seen}); a stale or replayed INDEX would hide \
                     security updates (set JPKG_ALLOW_INDEX_ROLLBACK=1 to accept it on purpose)"
                )
            }
            RepoError::IndexTimestamp { mirror, reason } => write!(
                f,
                "refusing the INDEX from {mirror}: {reason}; a signed INDEX must carry \
                 [meta] timestamp = \"YYYY-MM-DDTHH:MM:SSZ\" so that an old one cannot be replayed"
            ),
            RepoError::Invalid(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for RepoError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            RepoError::Fetch(e) => Some(e),
            RepoError::Sign(e) => Some(e),
            RepoError::Recipe(e) => Some(e),
            RepoError::Zstd(e) => Some(e),
            RepoError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<FetchError> for RepoError {
    fn from(e: FetchError) -> Self {
        RepoError::Fetch(e)
    }
}

impl From<crate::sign::SignError> for RepoError {
    fn from(e: crate::sign::SignError) -> Self {
        RepoError::Sign(e)
    }
}

impl From<crate::recipe::RecipeError> for RepoError {
    fn from(e: crate::recipe::RecipeError) -> Self {
        RepoError::Recipe(e)
    }
}

impl From<std::io::Error> for RepoError {
    fn from(e: std::io::Error) -> Self {
        RepoError::Io(e)
    }
}

impl From<crate::validate::Invalid> for RepoError {
    fn from(e: crate::validate::Invalid) -> Self {
        RepoError::Invalid(e)
    }
}

// ---------------------------------------------------------------------------
// parse_mirrors_conf
// ---------------------------------------------------------------------------

/// Parse a `mirrors.conf`-style file: one URL per line, blank lines and
/// `#`-prefixed comments ignored.
pub fn parse_mirrors_conf(text: &str) -> Vec<String> {
    text.lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| l.to_owned())
        .collect()
}

/// Parse the legacy `repos.conf` format used by older jonerix image builders:
///
/// ```text
/// [repo]
/// url = "https://example.invalid/packages"
/// ```
///
/// Rust jpkg's native config is `mirrors.conf`, but existing installers still
/// emit this file. Treat it as a fallback so pinned image builds do not
/// silently fall back to the rolling package release.
pub fn parse_repos_conf(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with('[') {
                return None;
            }
            let (key, value) = line.split_once('=')?;
            if key.trim() != "url" {
                return None;
            }
            let value = value.trim().trim_matches('"').trim_matches('\'');
            if value.is_empty() {
                None
            } else {
                Some(value.to_owned())
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Repo struct
// ---------------------------------------------------------------------------

/// Repository state: mirrors, signing keys, cache path, and target arch.
pub struct Repo {
    /// Mirror base URLs in priority order.
    pub mirrors: Vec<String>,
    /// Public-key set used for INDEX.zst.sig verification.
    pub keys: PublicKeySet,
    /// `/var/cache/jpkg` — where decompressed INDEX is cached and where
    /// fetched .jpkg files land before install.
    pub cache_dir: PathBuf,
    /// Architecture string (e.g. "x86_64", "aarch64").
    pub arch: String,
    /// Signature policy from `etc/jpkg/repos.conf` (default `Require`).
    /// Governs packages without a usable signature and what an empty
    /// keyring means for the INDEX.
    pub signature_policy: SignaturePolicy,
    /// Directory holding the per-mirror INDEX marks
    /// ([`crate::index_state`]): `<root>/var/db/jpkg` for
    /// [`Repo::from_rootfs`], the cache directory for [`Repo::new`].
    pub state_dir: PathBuf,
}

/// Why one mirror's INDEX was not used.
enum MirrorFailure {
    /// Transport, size or decoding trouble: try the next mirror.
    Unusable,
    /// Signature missing or wrong: worth a retry (a release being replaced
    /// serves a new INDEX.zst next to the old signature for a moment).
    Signature,
    /// Older than a mark of the mirror list: another mirror is still tried,
    /// and judged against the same marks.
    Rollback { offered: String, seen: String, from: String },
    Timestamp(String),
    /// Local trouble (cache or state not writable): no other mirror helps.
    Fatal(RepoError),
}

impl Repo {
    // ── Constructors ───────────────────────────────────────────────────────

    /// Manually construct a Repo from in-memory config (used by tests and by
    /// callers that want to inject a non-default arch).  The INDEX marks are
    /// kept in `cache_dir`; see [`Repo::with_state_dir`].
    pub fn new(mirrors: Vec<String>, keys: PublicKeySet, cache_dir: PathBuf, arch: String) -> Self {
        Self {
            mirrors,
            keys,
            state_dir: cache_dir.clone(),
            cache_dir,
            arch,
            signature_policy: SignaturePolicy::default(),
        }
    }

    /// Keep the per-mirror INDEX marks in `dir` instead.
    pub fn with_state_dir(mut self, dir: PathBuf) -> Self {
        self.state_dir = dir;
        self
    }

    /// Construct a Repo from on-disk config.  `rootfs` is the path prefix
    /// applied to all jpkg system paths (e.g. "/" in production, a tempdir in
    /// tests).
    ///
    /// Mirrors: `JPKG_MIRROR` from the environment when set (one or more
    /// URLs separated by white space; it replaces the configured list for
    /// this run, which is how `jpkg conform` points at a release tag without
    /// editing any file), else `rootfs/etc/jpkg/mirrors.conf`, else the
    /// legacy `rootfs/etc/jpkg/repos.conf`, else [`DEFAULT_MIRROR`].
    /// Keys: `rootfs/etc/jpkg/keys/`, or the host keyring when a `--root`
    /// target has none ([`PublicKeySet::load_for_root`]).
    /// Cache dir is `rootfs/var/cache/jpkg/`; the INDEX marks live in
    /// `rootfs/var/db/jpkg/`.
    pub fn from_rootfs(rootfs: &Path, arch: &str) -> Result<Self, RepoError> {
        crate::validate::arch(arch)?;

        // --- mirrors -------------------------------------------------------
        let mirrors_path = rootfs.join("etc/jpkg/mirrors.conf");
        let legacy_repos_path = rootfs.join("etc/jpkg/repos.conf");
        let env_mirrors = mirrors_from_env();
        let mirrors = if !env_mirrors.is_empty() {
            log::info!("JPKG_MIRROR is set: using {} instead of the configured mirrors", env_mirrors.join(" "));
            env_mirrors
        } else if mirrors_path.exists() {
            let text = std::fs::read_to_string(&mirrors_path)?;
            parse_mirrors_conf(&text)
        } else if legacy_repos_path.exists() {
            let text = std::fs::read_to_string(&legacy_repos_path)?;
            parse_repos_conf(&text)
        } else {
            // Default mirror matches the C fallback in repo_config_load.
            vec![DEFAULT_MIRROR.to_owned()]
        };

        // --- keys ----------------------------------------------------------
        let keys = PublicKeySet::load_for_root(rootfs)?;

        // --- cache dir -----------------------------------------------------
        let cache_dir = rootfs.join("var/cache/jpkg");

        // --- signature policy (from repos.conf or default) -----------------
        // Read `signature_policy = "warn|require|ignore"` from
        // `etc/jpkg/repos.conf` if it exists.  Fall back to the enum default
        // (Require, since jpkg 2.2.0) when absent.
        let signature_policy = signature_policy_for_root(rootfs);

        Ok(Self {
            mirrors,
            keys,
            cache_dir,
            arch: arch.to_owned(),
            signature_policy,
            state_dir: rootfs.join("var/db/jpkg"),
        })
    }

    // ── Index operations ───────────────────────────────────────────────────

    /// Fetch, verify, parse and cache the INDEX.  A cache write failure is an
    /// error: this is what `jpkg update` and the mutating verbs use.
    pub fn fetch_index(&self) -> Result<Index, RepoError> {
        self.fetch_index_with(CacheWrite::Required).map(|(index, _)| index)
    }

    /// [`Repo::fetch_index`], also returning the mirror that supplied the
    /// INDEX (which is not the first one when that one failed or refused).
    pub fn fetch_index_and_mirror(&self) -> Result<(Index, String), RepoError> {
        self.fetch_index_with(CacheWrite::Required)
    }

    /// Like [`Repo::fetch_index`], but failing to write `cache_dir/INDEX`
    /// or the INDEX marks (typically: a non-root user and root-owned
    /// directories) is only logged.  The downloaded, signature-checked index
    /// is still returned, and still refused when it is older than a mark
    /// that could be read.  For read-only verbs such as `search` and `info`.
    pub fn fetch_index_uncached_ok(&self) -> Result<Index, RepoError> {
        self.fetch_index_with(CacheWrite::BestEffort).map(|(index, _)| index)
    }

    /// Index for read-only verbs: the cached INDEX when it is readable,
    /// otherwise a fresh fetch whose cache write is best-effort.
    pub fn load_index_for_query(&self) -> Result<Index, RepoError> {
        match self.load_cached_index() {
            Ok(Some(idx)) => return Ok(idx),
            Ok(None) => log::info!("no cached INDEX; fetching"),
            Err(e) => log::warn!("cache read failed ({e}); fetching"),
        }
        self.fetch_index_uncached_ok()
    }

    fn fetch_index_with(&self, cache: CacheWrite) -> Result<(Index, String), RepoError> {
        for attempt in 0..=INDEX_SIGNATURE_RETRY_DELAYS_MS.len() {
            match self.fetch_index_once(cache) {
                Ok(index) => return Ok(index),
                Err(RepoError::SignatureRejected)
                    if attempt < INDEX_SIGNATURE_RETRY_DELAYS_MS.len() =>
                {
                    let delay_ms = INDEX_SIGNATURE_RETRY_DELAYS_MS[attempt];
                    log::warn!(
                        "INDEX signature verification failed; retrying in {delay_ms}ms \
                         (attempt {}/{})",
                        attempt + 2,
                        INDEX_SIGNATURE_RETRY_DELAYS_MS.len() + 1
                    );
                    if delay_ms != 0 {
                        std::thread::sleep(std::time::Duration::from_millis(delay_ms));
                    }
                }
                Err(e) => return Err(e),
            }
        }

        Err(RepoError::SignatureRejected)
    }

    /// One pass over the mirrors (module doc, invariant 6).  Every mirror's
    /// INDEX is judged against the marks of the whole list
    /// ([`index_state::judge`]), so trying the next mirror after a refusal
    /// cannot let an older INDEX in.
    fn fetch_index_once(&self, cache: CacheWrite) -> Result<(Index, String), RepoError> {
        if self.mirrors.is_empty() {
            return Err(RepoError::NoMirrors);
        }

        // Fail closed before anything is fetched: with signatures required,
        // an empty keyring (missing, emptied, or holding only damaged key
        // files) is an error.  Only an explicit signature_policy of "warn"
        // or "ignore" lets an INDEX through unverified.
        let verify = if self.keys.is_empty() {
            match self.signature_policy {
                SignaturePolicy::Require => {
                    let err = match self.keys.require_usable() {
                        Err(e) => e,
                        Ok(()) => crate::sign::SignError::NoKeys,
                    };
                    log::error!("{err}");
                    return Err(RepoError::Sign(err));
                }
                SignaturePolicy::Warn | SignaturePolicy::Ignore => {
                    log::warn!(
                        "no public keys loaded and signature_policy is not \"require\": \
                         the INDEX is NOT verified"
                    );
                    false
                }
            }
        } else {
            true
        };

        if let Err(e) = std::fs::create_dir_all(&self.cache_dir) {
            if cache == CacheWrite::Required {
                return Err(e.into());
            }
            log::debug!("cannot create {}: {e}", self.cache_dir.display());
        }

        let allow_rollback = index_state::rollback_allowed_by_env();
        let mut signature_failed = false;
        let mut rollback: Option<RepoError> = None;
        let mut bad_timestamp: Option<RepoError> = None;
        for mirror in &self.mirrors {
            match self.index_from_mirror(mirror, verify, cache, allow_rollback) {
                Ok(index) => return Ok((index, mirror.clone())),
                Err(MirrorFailure::Unusable) => {}
                Err(MirrorFailure::Signature) => signature_failed = true,
                Err(MirrorFailure::Rollback { offered, seen, from }) => {
                    let e = RepoError::IndexRollback { mirror: mirror.clone(), offered, seen, from };
                    log::error!("{e}");
                    rollback.get_or_insert(e);
                }
                Err(MirrorFailure::Timestamp(reason)) => {
                    let e = RepoError::IndexTimestamp { mirror: mirror.clone(), reason };
                    log::error!("{e}");
                    bad_timestamp.get_or_insert(e);
                }
                Err(MirrorFailure::Fatal(e)) => return Err(e),
            }
        }
        if signature_failed {
            return Err(RepoError::SignatureRejected);
        }
        if let Some(e) = rollback.or(bad_timestamp) {
            return Err(e);
        }
        Err(RepoError::Fetch(FetchError::NoMirrors))
    }

    /// Fetch, verify and (when fresh) cache the INDEX of one mirror.
    fn index_from_mirror(
        &self,
        mirror: &str,
        verify: bool,
        cache: CacheWrite,
        allow_rollback: bool,
    ) -> Result<Index, MirrorFailure> {
        // --- fetch INDEX.zst -----------------------------------------------
        let index_url = join_mirror(mirror, "INDEX.zst");
        log::info!("fetching {index_url}");
        let compressed = match download_limited(&index_url, MAX_INDEX_ZST_BYTES) {
            Ok(b) => b,
            Err(e) => {
                log::warn!("mirror {index_url} failed: {e}");
                return Err(MirrorFailure::Unusable);
            }
        };

        // --- signature, from the same mirror -------------------------------
        if verify {
            let sig = match download_index_signature(mirror) {
                Ok(b) => b,
                Err(e) => {
                    log::error!(
                        "keys are configured but {} could not be fetched: {e}",
                        join_mirror(mirror, "INDEX.zst.sig")
                    );
                    return Err(MirrorFailure::Signature);
                }
            };
            // We verify the compressed bytes (that is what the C code does:
            // it passes cdata/clen — the raw INDEX.zst — to sign_verify_detached).
            match self.keys.verify_detached(&compressed, &sig) {
                Ok(key_name) => log::info!("INDEX.zst signature verified (key: {key_name})"),
                Err(e) => {
                    log::error!("INDEX.zst signature verification failed for {mirror}: {e}");
                    return Err(MirrorFailure::Signature);
                }
            }
        }

        // --- decompress and parse ------------------------------------------
        let plain = match zstd_decompress(&compressed) {
            Ok(p) => p,
            Err(e) => {
                log::warn!("mirror {index_url}: {e}");
                return Err(MirrorFailure::Unusable);
            }
        };
        let index = match std::str::from_utf8(&plain)
            .map_err(|e| e.to_string())
            .and_then(|text| Index::parse(text).map_err(|e| e.to_string()))
        {
            Ok(i) => i,
            Err(e) => {
                log::warn!("mirror {index_url}: INDEX does not parse: {e}");
                return Err(MirrorFailure::Unusable);
            }
        };
        log::debug!("parsed {} INDEX entries", index.entries.len());

        // --- timestamp ------------------------------------------------------
        let timestamp: Option<&str> = match index.timestamp.as_deref() {
            Some(t) if index_state::parse_timestamp(t).is_some() => Some(t),
            other => {
                let reason = match other {
                    Some(t) => format!("its [meta] timestamp {:?} is not in the form YYYY-MM-DDTHH:MM:SSZ", t),
                    None => "it has no [meta] timestamp".to_owned(),
                };
                if self.signature_policy == SignaturePolicy::Require {
                    return Err(MirrorFailure::Timestamp(reason));
                }
                log::warn!("INDEX from {mirror}: {reason}; it cannot be checked against an older one");
                None
            }
        };

        // --- freshness, state and cache, under the state lock ---------------
        let required = cache == CacheWrite::Required;
        let _lock = match index_state::lock(&self.state_dir) {
            Ok(l) => Some(l),
            Err(e) if required => {
                return Err(MirrorFailure::Fatal(RepoError::Io(std::io::Error::new(
                    e.kind(),
                    format!("cannot lock the INDEX state in {}: {e}", self.state_dir.display()),
                ))));
            }
            Err(e) => {
                log::debug!("cannot lock the INDEX state in {}: {e}", self.state_dir.display());
                None
            }
        };
        let (mut state, loaded) = IndexState::load(&self.state_dir);
        if let Loaded::Corrupt(why) = &loaded {
            let kept = if required { index_state::set_aside_corrupt(&self.state_dir) } else { None };
            log::warn!(
                "INDEX state {} is unusable ({why}): continuing with no record, so THIS update is \
                 not protected against an older INDEX{}",
                self.state_dir.join(index_state::STATE_FILE).display(),
                match kept {
                    Some(p) => format!("; the damaged file was moved to {}", p.display()),
                    None => String::new(),
                }
            );
        }

        // Judged against the marks of every mirror of the list in use, not
        // only this one: otherwise a refusal here would just move the fetch
        // to a mirror with an older mark, or none.
        let mut record = false;
        let mut lower = false;
        if let Some(ts) = timestamp {
            match index_state::judge(&state, &self.mirrors, mirror, ts) {
                Verdict::Advance => record = true,
                Verdict::Same => {}
                Verdict::Rollback { seen, from } if allow_rollback => {
                    log::warn!(
                        "JPKG_ALLOW_INDEX_ROLLBACK=1: accepting the INDEX from {mirror} dated {ts}, \
                         older than the {seen} already accepted from {from}; the record of this \
                         mirror list is lowered to it"
                    );
                    record = true;
                    lower = true;
                }
                Verdict::Rollback { seen, from } => {
                    return Err(MirrorFailure::Rollback { offered: ts.to_owned(), seen, from });
                }
            }
            self.warn_if_stale(mirror, ts);
        }

        // Only a verified INDEX moves a mark: an unsigned timestamp is just
        // a claim, and recording it would let anyone raise the mark.
        if record && verify {
            if let Some(ts) = timestamp {
                if lower {
                    state.lower(&self.mirrors, mirror, ts);
                } else {
                    state.set(mirror, ts);
                }
                if let Err(e) = state.save(&self.state_dir) {
                    if required {
                        return Err(MirrorFailure::Fatal(RepoError::Io(std::io::Error::new(
                            e.kind(),
                            format!("cannot record the INDEX state in {}: {e}", self.state_dir.display()),
                        ))));
                    }
                    log::debug!("cannot record the INDEX state in {}: {e}", self.state_dir.display());
                }
            }
        }

        // --- atomic cache write -------------------------------------------
        let index_path = self.cache_dir.join("INDEX");
        match atomic_write(&index_path, &plain) {
            Ok(()) => log::info!("INDEX cached to {}", index_path.display()),
            Err(e) if !required => {
                log::warn!(
                    "cannot cache INDEX at {} ({e}); using the fetched copy without caching",
                    index_path.display()
                );
            }
            Err(e) => return Err(MirrorFailure::Fatal(e.into())),
        }

        Ok(index)
    }

    /// Warn about an INDEX signed longer ago than the age limit.  Uses this
    /// machine's clock, so it never refuses anything.
    fn warn_if_stale(&self, mirror: &str, timestamp: &str) {
        let limit = index_state::max_age_days();
        if limit == 0 {
            return;
        }
        match index_state::age_days(timestamp, index_state::now_epoch()) {
            Some(days) if days > limit as i64 => log::warn!(
                "the INDEX from {mirror} was signed {days} days ago ({timestamp}); a mirror that \
                 stopped updating hides security fixes (expected for a pinned release tag; \
                 JPKG_INDEX_MAX_AGE_DAYS changes the {limit}-day limit, 0 turns this off)"
            ),
            Some(days) if days < -1 => log::warn!(
                "the INDEX from {mirror} is dated {timestamp}, {} days ahead of this machine's clock; \
                 check the clock",
                -days
            ),
            _ => {}
        }
    }

    /// Read the cached decompressed INDEX from `cache_dir/INDEX` without
    /// touching the network.  Returns `None` if the cache file is absent.
    pub fn load_cached_index(&self) -> Result<Option<Index>, RepoError> {
        let index_path = self.cache_dir.join("INDEX");
        match std::fs::read_to_string(&index_path) {
            Ok(text) => {
                let index = Index::parse(&text)?;
                Ok(Some(index))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(RepoError::Io(e)),
        }
    }

    // ── Package download ───────────────────────────────────────────────────

    /// Fetch a single .jpkg file by package name into
    /// `cache_dir/<name>-<version>-<arch>.jpkg`, with the general package
    /// size limit.  See [`Repo::fetch_package_sized`].
    pub fn fetch_package(&self, name: &str, version: &str) -> Result<PathBuf, RepoError> {
        self.fetch_package_sized(name, version, 0)
    }

    /// Fetch a single .jpkg file by package name into
    /// `cache_dir/<name>-<version>-<arch>.jpkg`.
    ///
    /// `name`, `version` and the architecture must pass [`crate::validate`]:
    /// they form the cache file name and the URL.  `size` is the size the
    /// INDEX gives for the package; the download is refused once it runs
    /// past it (0: unknown, the general package limit applies).
    ///
    /// On-mirror path: `<name>-<version>-<arch>.jpkg` (flat under the
    /// release asset URL — no arch sub-directory).  Falls back to the legacy
    /// `<name>-<version>.jpkg` name if the arch-qualified fetch fails.
    ///
    /// Returns the path of the downloaded file.
    pub fn fetch_package_sized(&self, name: &str, version: &str, size: u64) -> Result<PathBuf, RepoError> {
        crate::validate::package_file_parts(name, version, &self.arch)?;
        let limit = if size == 0 { MAX_PACKAGE_BYTES } else { size.min(MAX_PACKAGE_BYTES) };

        std::fs::create_dir_all(&self.cache_dir)?;

        // Current filename: name-version-arch.jpkg
        let filename = format!("{}-{}-{}.jpkg", name, version, self.arch);
        let dest = self.cache_dir.join(&filename);
        // Legacy fallback name (pre-arch era): name-version.jpkg
        let legacy_name = format!("{}-{}.jpkg", name, version);
        let legacy_dest = self.cache_dir.join(&legacy_name);

        // Cache short-circuit: if either filename is already present in
        // cache_dir, return that path without hitting the network.  Mirrors
        // the C `repo_fetch_package` cache-lookup at repo.c:498-516 — and
        // makes the install pipeline test-friendly when a synthetic .jpkg
        // is dropped into the cache directly.
        if dest.is_file() {
            log::info!("cache hit: {filename}");
            return Ok(dest);
        }
        if legacy_dest.is_file() {
            log::info!("cache hit: {legacy_name}");
            return Ok(legacy_dest);
        }

        if self.mirrors.is_empty() {
            return Err(RepoError::NoMirrors);
        }

        // Try arch-qualified name.
        match download_via_mirrors_to_limited(&self.mirrors, &filename, &dest, limit) {
            Ok(()) => {
                log::info!("downloaded {filename}");
                return Ok(dest);
            }
            Err(e) => {
                log::warn!("arch-qualified download failed ({e}), trying legacy name");
            }
        }

        // Legacy fallback: name-version.jpkg (pre-arch era).
        download_via_mirrors_to_limited(&self.mirrors, &legacy_name, &legacy_dest, limit)?;
        log::info!("downloaded legacy {legacy_name}");
        Ok(legacy_dest)
    }

    // ── Verification ───────────────────────────────────────────────────────

    /// Verify the sha256 of a downloaded .jpkg file against the INDEX entry.
    /// `expected_sha256` comes from `IndexEntry.sha256`.
    pub fn verify_package(jpkg_path: &Path, expected_sha256: &str) -> Result<(), RepoError> {
        Self::read_verified(jpkg_path, expected_sha256).map(|_| ())
    }

    /// Read a downloaded .jpkg once and check its sha256 against the INDEX
    /// entry.  Returns the bytes that were hashed: the caller opens,
    /// signature-checks and extracts exactly these, so the file cannot be
    /// swapped between the hash check and the extraction.
    pub fn read_verified(jpkg_path: &Path, expected_sha256: &str) -> Result<Vec<u8>, RepoError> {
        use sha2::{Digest, Sha256};

        let data = std::fs::read(jpkg_path)?;
        let hash = Sha256::digest(&data);
        let got = hex::encode(hash);

        if got != expected_sha256 {
            return Err(RepoError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "sha256 mismatch for {}: expected {expected_sha256}, got {got}",
                    jpkg_path.display()
                ),
            )));
        }
        Ok(data)
    }
}

/// Mirrors named by `JPKG_MIRROR` (white-space separated), empty when the
/// variable is unset or blank.
/// `INDEX.zst.sig` of `mirror`: an Ed25519 signature is 64 bytes, and the
/// download stops past [`MAX_SIGNATURE_BYTES`].
fn download_index_signature(mirror: &str) -> Result<Vec<u8>, FetchError> {
    download_limited(&join_mirror(mirror, "INDEX.zst.sig"), MAX_SIGNATURE_BYTES)
}

fn mirrors_from_env() -> Vec<String> {
    match std::env::var("JPKG_MIRROR") {
        Ok(v) => parse_mirror_env(&v),
        Err(_) => Vec::new(),
    }
}

fn parse_mirror_env(value: &str) -> Vec<String> {
    value.split_whitespace().map(|m| m.to_owned()).collect()
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// The signature policy configured for `rootfs`: `signature_policy` in
/// `<rootfs>/etc/jpkg/repos.conf`, else `Require`.
pub fn signature_policy_for_root(rootfs: &Path) -> SignaturePolicy {
    read_signature_policy_from_conf(&rootfs.join("etc/jpkg/repos.conf"))
}

/// Read `signature_policy = "warn|require|ignore"` from a repos.conf-style
/// file.  Returns `SignaturePolicy::default()` (Require) when the file is absent,
/// the key is absent, or the value is unrecognised.
fn read_signature_policy_from_conf(path: &Path) -> SignaturePolicy {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(_) => return SignaturePolicy::default(),
    };
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('[') {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            if key.trim() == "signature_policy" {
                let v = value.trim().trim_matches('"').trim_matches('\'');
                match v {
                    "warn" => return SignaturePolicy::Warn,
                    "require" => return SignaturePolicy::Require,
                    "ignore" => return SignaturePolicy::Ignore,
                    _ => {}
                }
            }
        }
    }
    SignaturePolicy::default()
}

/// Decompress a zstd-compressed INDEX, refusing more than
/// [`MAX_INDEX_BYTES`] of output.  Accepts plain-text input that lacks the
/// zstd magic (matches the C fallback at repo.c:381-453).
fn zstd_decompress(data: &[u8]) -> Result<Vec<u8>, RepoError> {
    zstd_decompress_limited(data, MAX_INDEX_BYTES)
}

fn zstd_decompress_limited(data: &[u8], limit: u64) -> Result<Vec<u8>, RepoError> {
    const ZSTD_MAGIC: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];
    if data.len() >= 4 && data[..4] == ZSTD_MAGIC {
        let mut out = Vec::new();
        zstd::stream::read::Decoder::new(Cursor::new(data))
            .map_err(RepoError::Zstd)?
            .take(limit.saturating_add(1))
            .read_to_end(&mut out)
            .map_err(RepoError::Zstd)?;
        if out.len() as u64 > limit {
            return Err(RepoError::Zstd(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("INDEX decompresses to more than {limit} bytes"),
            )));
        }
        Ok(out)
    } else {
        // Plain-text INDEX (no zstd magic) — pass through as-is.
        log::debug!("INDEX is not zstd-compressed; using as plain text");
        Ok(data.to_vec())
    }
}

/// Whether a failed INDEX cache write aborts the fetch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CacheWrite {
    /// `jpkg update` and the mutating verbs: the cache must be written.
    Required,
    /// Read-only verbs: log the failure and keep the in-memory index.
    BestEffort,
}

/// Write `data` to `path` atomically: write to a sibling tempfile then rename.
///
/// tempfile creates the file 0600; the INDEX is public, signed data, so it is
/// chmod'ed to 0644 before the rename (otherwise non-root `jpkg search`
/// cannot read the cache root wrote).
fn atomic_write(path: &Path, data: &[u8]) -> Result<(), std::io::Error> {
    use std::os::unix::fs::PermissionsExt;
    let parent = path.parent().unwrap_or_else(|| std::path::Path::new("."));
    let tmp = tempfile::Builder::new()
        .prefix(".INDEX.tmp")
        .tempfile_in(parent)?;
    std::fs::write(tmp.path(), data)?;
    tmp.as_file()
        .set_permissions(std::fs::Permissions::from_mode(0o644))?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recipe::IndexEntry;
    use crate::sign::{keygen, sign_detached, write_public_key, write_secret_key};
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread;
    use tempfile::TempDir;

    // ── HTTP test harness ──────────────────────────────────────────────────
    //
    // One-shot minimal HTTP/1.1 server.  Accepts a single GET, returns `body`,
    // then closes the connection.

    struct FakeServer {
        addr: std::net::SocketAddr,
        _handle: thread::JoinHandle<()>,
    }

    /// Serve a map of path → (status_code, body_bytes).
    fn fake_http_server(
        routes: Arc<std::collections::HashMap<String, (u16, Vec<u8>)>>,
    ) -> FakeServer {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("local_addr");

        let handle = thread::spawn(move || {
            // Accept enough connections for retrying index/signature pairs.
            let max_conns = routes.len() * 8 + 16;
            let mut count = 0;
            for stream in listener.incoming() {
                count += 1;
                if count > max_conns {
                    break;
                }
                let stream = match stream {
                    Ok(s) => s,
                    Err(_) => break,
                };
                let routes = Arc::clone(&routes);
                thread::spawn(move || {
                    serve_one(stream, &routes);
                });
            }
        });

        FakeServer {
            addr,
            _handle: handle,
        }
    }

    fn serve_one(
        mut stream: std::net::TcpStream,
        routes: &std::collections::HashMap<String, (u16, Vec<u8>)>,
    ) {
        let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));

        // Read request line.
        let mut request_line = String::new();
        if reader.read_line(&mut request_line).is_err() {
            return;
        }
        let request_line = request_line.trim();
        // "GET /path HTTP/1.1"
        let path = request_line
            .split_whitespace()
            .nth(1)
            .unwrap_or("/")
            .to_owned();

        // Drain headers.
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if line.trim().is_empty() {
                        break;
                    }
                }
            }
        }

        // Respond.
        let (status, body) = routes
            .get(&path)
            .cloned()
            .unwrap_or_else(|| (404, b"not found".to_vec()));

        let status_text = if status == 200 { "OK" } else { "Not Found" };
        let header = format!(
            "HTTP/1.1 {status} {status_text}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(header.as_bytes());
        let _ = stream.write_all(&body);
    }

    /// Serve path -> response queues. The final response for each path is
    /// repeated so callers can model a transient mismatch followed by a stable
    /// state.
    fn fake_http_server_sequences(
        routes: Arc<Mutex<std::collections::HashMap<String, Vec<(u16, Vec<u8>)>>>>,
    ) -> FakeServer {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("local_addr");

        let handle = thread::spawn(move || {
            for stream in listener.incoming().take(32) {
                let stream = match stream {
                    Ok(s) => s,
                    Err(_) => break,
                };
                let routes = Arc::clone(&routes);
                thread::spawn(move || {
                    serve_one_sequence(stream, &routes);
                });
            }
        });

        FakeServer { addr, _handle: handle }
    }

    fn serve_one_sequence(
        mut stream: std::net::TcpStream,
        routes: &Arc<Mutex<std::collections::HashMap<String, Vec<(u16, Vec<u8>)>>>>,
    ) {
        let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));

        let mut request_line = String::new();
        if reader.read_line(&mut request_line).is_err() {
            return;
        }
        let path = request_line
            .trim()
            .split_whitespace()
            .nth(1)
            .unwrap_or("/")
            .to_owned();

        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if line.trim().is_empty() {
                        break;
                    }
                }
            }
        }

        let (status, body) = {
            let mut routes = routes.lock().expect("routes lock");
            match routes.get_mut(&path) {
                Some(seq) if seq.len() > 1 => seq.remove(0),
                Some(seq) if seq.len() == 1 => seq[0].clone(),
                _ => (404, b"not found".to_vec()),
            }
        };

        let status_text = if status == 200 { "OK" } else { "Not Found" };
        let header = format!(
            "HTTP/1.1 {status} {status_text}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(header.as_bytes());
        let _ = stream.write_all(&body);
    }

    // ── Helper: build a minimal Index ──────────────────────────────────────

    fn minimal_index(name: &str, arch: &str, version: &str) -> Index {
        let key = format!("{name}-{arch}");
        let entry = IndexEntry {
            version: version.to_owned(),
            license: "MIT".to_owned(),
            description: "test package".to_owned(),
            arch: arch.to_owned(),
            sha256: "abc123".to_owned(),
            size: 42,
            depends: vec![],
            build_depends: vec![],
        };
        let mut entries = BTreeMap::new();
        entries.insert(key, entry);
        Index { entries, timestamp: Some(TS_NEW.to_owned()) }
    }

    const TS_OLD: &str = "2026-10-21T20:41:15Z";
    const TS_NEW: &str = "2026-12-18T09:00:00Z";

    fn index_at(name: &str, version: &str, ts: Option<&str>) -> Index {
        let mut index = minimal_index(name, "x86_64", version);
        index.timestamp = ts.map(|t| t.to_owned());
        index
    }

    fn compress(index: &Index) -> Vec<u8> {
        zstd::encode_all(index.to_string().expect("serialise index").as_bytes(), 3).expect("zstd encode")
    }

    /// A keyring holding the public half of a fresh key.
    fn keyring() -> (ed25519_dalek::SigningKey, TempDir, PublicKeySet) {
        let sk = keygen();
        let dir = TempDir::new().expect("tempdir");
        write_public_key(&dir.path().join("test.pub"), &sk.verifying_key()).expect("write pub");
        let keys = PublicKeySet::load_dir(dir.path()).expect("load_dir");
        (sk, dir, keys)
    }

    type Routes = Arc<Mutex<std::collections::HashMap<String, Vec<(u16, Vec<u8>)>>>>;

    /// Routes of a mirror that serves `index` signed with `sk`.
    fn signed_routes(index: &Index, sk: &ed25519_dalek::SigningKey) -> Routes {
        let routes: Routes = Arc::new(Mutex::new(std::collections::HashMap::new()));
        publish(&routes, index, sk);
        routes
    }

    /// Replace what the mirror behind `routes` serves.
    fn publish(routes: &Routes, index: &Index, sk: &ed25519_dalek::SigningKey) {
        let compressed = compress(index);
        let sig = sign_detached(sk, &compressed);
        let mut r = routes.lock().expect("routes lock");
        r.insert("/INDEX.zst".to_owned(), vec![(200, compressed)]);
        r.insert("/INDEX.zst.sig".to_owned(), vec![(200, sig.to_vec())]);
    }

    fn url_of(srv: &FakeServer) -> String {
        format!("http://127.0.0.1:{}", srv.addr.port())
    }

    fn repo_with(mirrors: Vec<String>, keys: PublicKeySet, dir: &TempDir) -> Repo {
        Repo::new(mirrors, keys, dir.path().join("cache"), "x86_64".to_owned())
            .with_state_dir(dir.path().join("db"))
    }

    fn mark_of(dir: &TempDir, mirror: &str) -> Option<String> {
        let (state, _) = IndexState::load(&dir.path().join("db"));
        state.mark(mirror).map(|m| m.to_owned())
    }

    // ── Test 1: parse_mirrors_conf ──────────────────────────────────────────

    #[test]
    fn test_parse_mirrors_conf_strips_comments_and_blanks() {
        let conf = r#"
# This is a comment
https://mirror1.example.com/packages

https://mirror2.example.com/packages
  # indented comment
  https://mirror3.example.com/packages
"#;
        let mirrors = parse_mirrors_conf(conf);
        assert_eq!(
            mirrors,
            vec![
                "https://mirror1.example.com/packages",
                "https://mirror2.example.com/packages",
                "https://mirror3.example.com/packages",
            ]
        );
    }

    #[test]
    fn test_parse_mirrors_conf_empty_input() {
        assert!(parse_mirrors_conf("").is_empty());
        assert!(parse_mirrors_conf("# only a comment\n").is_empty());
    }

    #[test]
    fn test_parse_repos_conf_legacy_url() {
        let conf = r#"
# legacy jpkg config
[repo]
url = "https://github.com/stormj-UH/jonerix/releases/download/v1.2.2"
"#;
        assert_eq!(
            parse_repos_conf(conf),
            vec!["https://github.com/stormj-UH/jonerix/releases/download/v1.2.2"],
        );
    }

    #[test]
    fn test_from_rootfs_uses_legacy_repos_conf() {
        let _env = crate::test_env_lock();
        let dir = TempDir::new().expect("tempdir");
        let etc_jpkg = dir.path().join("etc/jpkg");
        std::fs::create_dir_all(etc_jpkg.join("keys")).expect("mkdir keys");
        std::fs::write(
            etc_jpkg.join("repos.conf"),
            "[repo]\nurl = \"https://example.invalid/v1.2.2\"\n",
        )
        .expect("write repos.conf");

        let repo = Repo::from_rootfs(dir.path(), "aarch64").expect("repo");
        assert_eq!(repo.mirrors, vec!["https://example.invalid/v1.2.2"]);
    }

    #[test]
    fn test_from_rootfs_prefers_mirrors_conf() {
        let _env = crate::test_env_lock();
        let dir = TempDir::new().expect("tempdir");
        let etc_jpkg = dir.path().join("etc/jpkg");
        std::fs::create_dir_all(etc_jpkg.join("keys")).expect("mkdir keys");
        std::fs::write(
            etc_jpkg.join("repos.conf"),
            "[repo]\nurl = \"https://example.invalid/legacy\"\n",
        )
        .expect("write repos.conf");
        std::fs::write(
            etc_jpkg.join("mirrors.conf"),
            "https://example.invalid/native\n",
        )
        .expect("write mirrors.conf");

        let repo = Repo::from_rootfs(dir.path(), "aarch64").expect("repo");
        assert_eq!(repo.mirrors, vec!["https://example.invalid/native"]);
    }

    // ── Test 2: fetch_index — no sig file, keys empty: accepted only under
    //    an explicit signature_policy of "warn" or "ignore" ────────────────

    #[test]
    fn test_fetch_index_no_sig_no_keys_warn_accept() {
        let index = minimal_index("toybox", "x86_64", "0.8.11");
        let index_toml = index.to_string().expect("serialise index");
        let compressed = zstd::encode_all(index_toml.as_bytes(), 3).expect("zstd encode");

        let mut routes: std::collections::HashMap<String, (u16, Vec<u8>)> =
            std::collections::HashMap::new();
        routes.insert("/INDEX.zst".to_owned(), (200, compressed));
        // /INDEX.zst.sig deliberately absent → 404
        let srv = fake_http_server(Arc::new(routes));

        let cache_dir = TempDir::new().expect("tempdir");
        let keys_dir = TempDir::new().expect("tempdir");
        let keys = PublicKeySet::load_dir(keys_dir.path()).expect("load_dir empty");
        assert!(keys.is_empty());

        let mut repo = Repo::new(
            vec![format!("http://127.0.0.1:{}", srv.addr.port())],
            keys,
            cache_dir.path().to_path_buf(),
            "x86_64".to_owned(),
        );

        // The default policy requires signatures: an empty keyring is an
        // error, not a reason to skip the check.
        let refused = repo.fetch_index();
        assert!(
            matches!(refused, Err(RepoError::Sign(crate::sign::SignError::EmptyKeyring { .. }))),
            "empty keyring under the default policy must fail closed, got {:?}",
            refused.as_ref().map(|_| ()).map_err(|e| e.to_string())
        );
        assert!(!cache_dir.path().join("INDEX").exists(), "nothing may be cached");

        for policy in [SignaturePolicy::Warn, SignaturePolicy::Ignore] {
            repo.signature_policy = policy;
            let result = repo.fetch_index();
            assert!(
                result.is_ok(),
                "{policy:?}: accept when no keys: {:?}",
                result.err().map(|e| e.to_string())
            );
            let fetched = result.unwrap();
            assert!(fetched.get("toybox", "x86_64").is_some());
            // An unverified INDEX never records a mark.
            assert!(!cache_dir.path().join(index_state::STATE_FILE).exists());
        }
    }

    // fetch_index — no sig file, keys loaded → SignatureRejected

    #[test]
    fn test_fetch_index_no_sig_keys_loaded_rejected() {
        let index = minimal_index("toybox", "x86_64", "0.8.11");
        let index_toml = index.to_string().expect("serialise index");
        let compressed = zstd::encode_all(index_toml.as_bytes(), 3).expect("zstd encode");

        let mut routes: std::collections::HashMap<String, (u16, Vec<u8>)> =
            std::collections::HashMap::new();
        routes.insert("/INDEX.zst".to_owned(), (200, compressed));

        let srv = fake_http_server(Arc::new(routes));

        let cache_dir = TempDir::new().expect("tempdir");
        let keys_dir = TempDir::new().expect("tempdir");

        // Generate and install a real key so the set is non-empty.
        let sk = keygen();
        write_public_key(&keys_dir.path().join("test.pub"), &sk.verifying_key())
            .expect("write pub");
        let keys = PublicKeySet::load_dir(keys_dir.path()).expect("load_dir");
        assert!(!keys.is_empty());

        let repo = Repo::new(
            vec![format!("http://127.0.0.1:{}", srv.addr.port())],
            keys,
            cache_dir.path().to_path_buf(),
            "x86_64".to_owned(),
        );

        let result = repo.fetch_index();
        assert!(
            matches!(result, Err(RepoError::SignatureRejected)),
            "expected SignatureRejected when sig absent and keys loaded"
        );
    }

    // ── Test 3: fetch_index round-trip (sign, serve, verify, parse) ────────

    #[test]
    fn test_fetch_index_roundtrip_with_signature() {
        // Build a rich Index.
        let index = minimal_index("musl", "x86_64", "1.2.5");
        let index_toml = index.to_string().expect("serialise index");
        let compressed = zstd::encode_all(index_toml.as_bytes(), 3).expect("zstd encode");

        // Sign the compressed bytes.
        let sk = keygen();
        let sig_bytes = sign_detached(&sk, &compressed);

        // Set up keys in a tempdir.
        let keys_dir = TempDir::new().expect("tempdir");
        write_public_key(&keys_dir.path().join("jonerix.pub"), &sk.verifying_key())
            .expect("write pub");
        write_secret_key(&keys_dir.path().join("jonerix.sec"), &sk).expect("write sec");

        // Serve INDEX.zst + INDEX.zst.sig.
        let mut routes: std::collections::HashMap<String, (u16, Vec<u8>)> =
            std::collections::HashMap::new();
        routes.insert("/INDEX.zst".to_owned(), (200, compressed.clone()));
        routes.insert("/INDEX.zst.sig".to_owned(), (200, sig_bytes.to_vec()));

        let srv = fake_http_server(Arc::new(routes));

        let cache_dir = TempDir::new().expect("tempdir");
        let keys = PublicKeySet::load_dir(keys_dir.path()).expect("load_dir");

        let repo = Repo::new(
            vec![format!("http://127.0.0.1:{}", srv.addr.port())],
            keys,
            cache_dir.path().to_path_buf(),
            "x86_64".to_owned(),
        );

        let fetched = repo.fetch_index().expect("fetch_index must succeed");

        // Assert round-trip equality.
        let orig_entry = index
            .get("musl", "x86_64")
            .expect("musl-x86_64 in original");
        let got_entry = fetched
            .get("musl", "x86_64")
            .expect("musl-x86_64 in fetched");
        assert_eq!(orig_entry.version, got_entry.version);
        assert_eq!(orig_entry.license, got_entry.license);

        // Cache file must exist.
        assert!(
            cache_dir.path().join("INDEX").exists(),
            "INDEX must be cached on disk"
        );
    }

    #[test]
    fn test_fetch_index_retries_transient_signature_mismatch() {
        let index = minimal_index("toybox", "x86_64", "0.8.11");
        let index_toml = index.to_string().expect("serialise index");
        let compressed = zstd::encode_all(index_toml.as_bytes(), 3).expect("zstd encode");

        let good_sk = keygen();
        let bad_sk = keygen();
        let good_sig = sign_detached(&good_sk, &compressed);
        let bad_sig = sign_detached(&bad_sk, &compressed);

        let keys_dir = TempDir::new().expect("tempdir");
        write_public_key(
            &keys_dir.path().join("jonerix.pub"),
            &good_sk.verifying_key(),
        )
        .expect("write pub");
        let keys = PublicKeySet::load_dir(keys_dir.path()).expect("load_dir");

        let mut routes: std::collections::HashMap<String, Vec<(u16, Vec<u8>)>> =
            std::collections::HashMap::new();
        routes.insert("/INDEX.zst".to_owned(), vec![(200, compressed)]);
        routes.insert(
            "/INDEX.zst.sig".to_owned(),
            vec![(200, bad_sig.to_vec()), (200, good_sig.to_vec())],
        );

        let srv = fake_http_server_sequences(Arc::new(Mutex::new(routes)));
        let cache_dir = TempDir::new().expect("tempdir");
        let repo = Repo::new(
            vec![format!("http://127.0.0.1:{}", srv.addr.port())],
            keys,
            cache_dir.path().to_path_buf(),
            "x86_64".to_owned(),
        );

        let fetched = repo.fetch_index().expect("fetch_index should retry");
        assert!(fetched.get("toybox", "x86_64").is_some());
    }

    // ── Test 4: load_cached_index ───────────────────────────────────────────

    #[test]
    fn test_load_cached_index_present() {
        let cache_dir = TempDir::new().expect("tempdir");
        let index = minimal_index("zstd", "aarch64", "1.5.6");
        let toml_text = index.to_string().expect("serialise");

        std::fs::write(cache_dir.path().join("INDEX"), &toml_text).expect("write cached INDEX");

        let repo = Repo::new(
            vec![],
            PublicKeySet::load_dir(&cache_dir.path().join("nokeys")).unwrap_or_else(|_| {
                PublicKeySet::load_dir(cache_dir.path()).expect("fallback load_dir")
            }),
            cache_dir.path().to_path_buf(),
            "aarch64".to_owned(),
        );

        let cached = repo.load_cached_index().expect("load_cached_index");
        assert!(cached.is_some(), "must return Some when cache file exists");
        let idx = cached.unwrap();
        assert!(idx.get("zstd", "aarch64").is_some());
    }

    #[test]
    fn test_load_cached_index_absent() {
        let cache_dir = TempDir::new().expect("tempdir");
        let repo = Repo::new(
            vec![],
            PublicKeySet::load_dir(&cache_dir.path().join("nokeys")).unwrap_or_else(|_| {
                PublicKeySet::load_dir(cache_dir.path()).expect("fallback load_dir")
            }),
            cache_dir.path().to_path_buf(),
            "x86_64".to_owned(),
        );

        let cached = repo
            .load_cached_index()
            .expect("load_cached_index should not error");
        assert!(cached.is_none(), "must return None when cache file absent");
    }

    // ── Test 5: verify_package ─────────────────────────────────────────────

    #[test]
    fn test_verify_package_ok_on_match() {
        let dir = TempDir::new().expect("tempdir");
        let data = b"fake jpkg payload";
        let path = dir.path().join("test.jpkg");
        std::fs::write(&path, data).expect("write");

        let expected = hex::encode(Sha256::digest(data));
        Repo::verify_package(&path, &expected).expect("must be Ok on hash match");
    }

    #[test]
    fn test_verify_package_err_on_mismatch() {
        let dir = TempDir::new().expect("tempdir");
        let data = b"fake jpkg payload";
        let path = dir.path().join("test.jpkg");
        std::fs::write(&path, data).expect("write");

        let result = Repo::verify_package(&path, "deadbeefdeadbeef");
        assert!(result.is_err(), "must return Err on hash mismatch");
    }

    // ── Test 6: mirror failover ─────────────────────────────────────────────

    #[test]
    fn test_fetch_index_mirror_failover() {
        // Build a valid INDEX.
        let index = minimal_index("mksh", "x86_64", "R59c");
        let index_toml = index.to_string().expect("serialise");
        let compressed = zstd::encode_all(index_toml.as_bytes(), 3).expect("zstd encode");

        // Good server: serves INDEX.zst.
        let mut good_routes: std::collections::HashMap<String, (u16, Vec<u8>)> =
            std::collections::HashMap::new();
        good_routes.insert("/INDEX.zst".to_owned(), (200, compressed));
        // No .sig served: accepted because the policy below is "warn".
        let good_srv = fake_http_server(Arc::new(good_routes));

        // Bad server: returns 404 for everything.
        let bad_routes: std::collections::HashMap<String, (u16, Vec<u8>)> =
            std::collections::HashMap::new();
        let bad_srv = fake_http_server(Arc::new(bad_routes));

        let cache_dir = TempDir::new().expect("tempdir");
        let keys = PublicKeySet::load_dir(&cache_dir.path().join("nokeys"))
            .unwrap_or_else(|_| PublicKeySet::load_dir(cache_dir.path()).expect("load_dir"));

        // Put the bad mirror first.
        let mut repo = Repo::new(
            vec![
                format!("http://127.0.0.1:{}", bad_srv.addr.port()),
                format!("http://127.0.0.1:{}", good_srv.addr.port()),
            ],
            keys,
            cache_dir.path().to_path_buf(),
            "x86_64".to_owned(),
        );
        repo.signature_policy = SignaturePolicy::Warn;

        let result = repo.fetch_index();
        assert!(
            result.is_ok(),
            "second mirror must succeed after first returns 404: {}",
            result
                .as_ref()
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default()
        );
        let idx = result.unwrap();
        assert!(idx.get("mksh", "x86_64").is_some());
    }

    // ── 2.2.10: INDEX cache permissions and read-only fetches ─────────────────

    fn serve_unsigned_index() -> FakeServer {
        let index = minimal_index("toybox", "x86_64", "0.8.11");
        let index_toml = index.to_string().expect("serialise index");
        let compressed = zstd::encode_all(index_toml.as_bytes(), 3).expect("zstd encode");
        let mut routes: std::collections::HashMap<String, (u16, Vec<u8>)> =
            std::collections::HashMap::new();
        routes.insert("/INDEX.zst".to_owned(), (200, compressed));
        fake_http_server(Arc::new(routes))
    }

    fn repo_for(srv: &FakeServer, cache_dir: PathBuf) -> Repo {
        let keys_dir = TempDir::new().expect("tempdir");
        let keys = PublicKeySet::load_dir(keys_dir.path()).expect("load_dir empty");
        let mut repo = Repo::new(
            vec![format!("http://127.0.0.1:{}", srv.addr.port())],
            keys,
            cache_dir,
            "x86_64".to_owned(),
        );
        // These tests are about the cache, not about signatures.
        repo.signature_policy = SignaturePolicy::Warn;
        repo
    }

    #[test]
    fn test_fetch_index_cache_is_world_readable() {
        use std::os::unix::fs::PermissionsExt;
        let srv = serve_unsigned_index();
        let cache_dir = TempDir::new().expect("tempdir");
        let repo = repo_for(&srv, cache_dir.path().to_path_buf());
        repo.fetch_index().expect("fetch_index");
        let mode = std::fs::metadata(cache_dir.path().join("INDEX"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o644, "cached INDEX must be 0644, got {mode:o}");
    }

    #[test]
    fn test_query_fetch_survives_unwritable_cache() {
        // A cache dir that can never be created (its parent is a regular
        // file) stands in for a root-owned /var/cache/jpkg seen by a normal
        // user; unlike chmod tricks this also holds when tests run as root.
        let srv = serve_unsigned_index();
        let tmp = TempDir::new().expect("tempdir");
        std::fs::write(tmp.path().join("not-a-dir"), b"x").unwrap();
        let repo = repo_for(&srv, tmp.path().join("not-a-dir/cache"));

        assert!(
            repo.fetch_index().is_err(),
            "jpkg update semantics: an unwritable cache is an error"
        );
        let idx = repo
            .load_index_for_query()
            .expect("read-only verbs must still get the verified index");
        assert!(idx.get("toybox", "x86_64").is_some());
    }

    // ── 2.2.14: keyring fails closed ──────────────────────────────────────────

    #[test]
    fn empty_keyring_fails_closed_before_any_request() {
        // Nothing listens on this mirror: a transport error would mean the
        // fetch was attempted.  The keyring error must come first.
        let dir = TempDir::new().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let keys = PublicKeySet::load_dir(&dir.path().join("keys")).unwrap();
        let repo = repo_with(vec![format!("http://127.0.0.1:{port}")], keys, &dir);
        let err = repo.fetch_index().err().expect("must fail");
        assert!(matches!(err, RepoError::Sign(crate::sign::SignError::EmptyKeyring { .. })), "{err}");
        // The advice must name recoveries that work with no key: `jpkg
        // install jonerix-keys` is refused by this same check.
        let text = err.to_string();
        assert!(text.contains("jpkg-local install <file>"), "the message names the fix: {text}");
        assert!(text.contains("config/defaults/etc/jpkg/keys/jonerix.pub"), "{text}");
        assert!(text.contains("Recovering an empty keyring"), "{text}");
        // The read-only path is no different.
        let err = repo.fetch_index_uncached_ok().err().expect("must fail");
        assert!(matches!(err, RepoError::Sign(_)), "{err}");
    }

    #[test]
    fn keyring_with_only_damaged_keys_fails_closed_and_names_them() {
        // Audit PoC 7: one truncated *.pub used to disable verification.
        let dir = TempDir::new().unwrap();
        let keys_dir = dir.path().join("keys");
        std::fs::create_dir_all(&keys_dir).unwrap();
        std::fs::write(keys_dir.join("jonerix.pub"), b"short").unwrap();
        let keys = PublicKeySet::load_dir(&keys_dir).unwrap();
        assert!(keys.is_empty());

        let mut routes = std::collections::HashMap::new();
        routes.insert("/INDEX.zst".to_owned(), (200, compress(&index_at("evil", "9.9", Some(TS_NEW)))));
        let srv = fake_http_server(Arc::new(routes));
        let repo = repo_with(vec![url_of(&srv)], keys, &dir);
        let err = repo.fetch_index().err().expect("unsigned INDEX must be refused");
        let text = err.to_string();
        assert!(matches!(err, RepoError::Sign(crate::sign::SignError::EmptyKeyring { .. })), "{text}");
        assert!(text.contains("jonerix.pub"), "the skipped key file is named: {text}");
        assert!(!dir.path().join("cache/INDEX").exists());
    }

    #[test]
    fn from_rootfs_reports_an_unreadable_keyring() {
        let _env = crate::test_env_lock();
        // A keys path that is a file cannot be listed: that is an error at
        // construction, never an empty keyring.
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("etc/jpkg")).unwrap();
        std::fs::write(dir.path().join("etc/jpkg/keys"), b"not a directory").unwrap();
        assert!(matches!(Repo::from_rootfs(dir.path(), "x86_64"), Err(RepoError::Sign(_))));
    }

    // ── 2.2.14: INDEX freshness ───────────────────────────────────────────────

    #[test]
    fn signed_index_without_timestamp_is_refused_when_signatures_are_required() {
        let (sk, _kd, keys) = keyring();
        let routes = signed_routes(&index_at("musl", "1.2.5", None), &sk);
        let srv = fake_http_server_sequences(Arc::clone(&routes));
        let dir = TempDir::new().unwrap();
        let mut repo = repo_with(vec![url_of(&srv)], keys, &dir);
        let err = repo.fetch_index().err().expect("no timestamp");
        assert!(matches!(err, RepoError::IndexTimestamp { .. }), "{err}");
        assert!(!dir.path().join("cache/INDEX").exists());

        // A malformed one is no better.
        publish(&routes, &index_at("musl", "1.2.5", Some("yesterday")), &sk);
        let err = repo.fetch_index().err().expect("bad timestamp");
        assert!(matches!(err, RepoError::IndexTimestamp { .. }), "{err}");

        // signature_policy = "warn" keeps reading such an INDEX (and still
        // verifies it); it just cannot be compared.
        repo.signature_policy = SignaturePolicy::Warn;
        repo.fetch_index().expect("warn policy accepts an undated INDEX");
        assert_eq!(mark_of(&dir, &url_of(&srv)), None);
    }

    #[test]
    fn older_signed_index_is_refused_and_the_newer_cache_is_kept() {
        // Audit PoC 6: a validly signed but older INDEX replayed.
        let (sk, _kd, keys) = keyring();
        let routes = signed_routes(&index_at("openssl-like", "2.0", Some(TS_NEW)), &sk);
        let srv = fake_http_server_sequences(Arc::clone(&routes));
        let dir = TempDir::new().unwrap();
        let repo = repo_with(vec![url_of(&srv)], keys, &dir);

        let first = repo.fetch_index().expect("fresh root accepts the first INDEX");
        assert_eq!(first.get("openssl-like", "x86_64").unwrap().version, "2.0");
        assert_eq!(mark_of(&dir, &url_of(&srv)).as_deref(), Some(TS_NEW));

        publish(&routes, &index_at("openssl-like", "1.0", Some(TS_OLD)), &sk);
        let err = repo.fetch_index().err().expect("the replay must be refused");
        match &err {
            RepoError::IndexRollback { offered, seen, .. } => {
                assert_eq!(offered, TS_OLD);
                assert_eq!(seen, TS_NEW);
            }
            other => panic!("expected IndexRollback, got {other}"),
        }
        assert!(err.to_string().contains("JPKG_ALLOW_INDEX_ROLLBACK"));
        // Cache and mark are those of the newer INDEX.
        let cached = repo.load_cached_index().unwrap().unwrap();
        assert_eq!(cached.get("openssl-like", "x86_64").unwrap().version, "2.0");
        assert_eq!(mark_of(&dir, &url_of(&srv)).as_deref(), Some(TS_NEW));
        // The read-only path refuses it too.
        assert!(matches!(repo.fetch_index_uncached_ok(), Err(RepoError::IndexRollback { .. })));

        // The same INDEX again, and a newer one, are fine.
        publish(&routes, &index_at("openssl-like", "2.0", Some(TS_NEW)), &sk);
        repo.fetch_index().expect("same timestamp is accepted");
        publish(&routes, &index_at("openssl-like", "2.1", Some("2026-12-19T00:00:00Z")), &sk);
        repo.fetch_index().expect("newer timestamp is accepted");
        assert_eq!(mark_of(&dir, &url_of(&srv)).as_deref(), Some("2026-12-19T00:00:00Z"));
    }

    #[test]
    fn rollback_override_accepts_the_older_index_and_lowers_the_mark() {
        let (sk, _kd, keys) = keyring();
        let routes = signed_routes(&index_at("pkg", "2.0", Some(TS_NEW)), &sk);
        let srv = fake_http_server_sequences(Arc::clone(&routes));
        let dir = TempDir::new().unwrap();
        let repo = repo_with(vec![url_of(&srv)], keys, &dir);
        repo.fetch_index().unwrap();
        publish(&routes, &index_at("pkg", "1.0", Some(TS_OLD)), &sk);

        // What JPKG_ALLOW_INDEX_ROLLBACK=1 turns on.
        std::fs::create_dir_all(&repo.cache_dir).unwrap();
        let index = repo
            .index_from_mirror(&url_of(&srv), true, CacheWrite::Required, true)
            .ok()
            .expect("override accepts the older INDEX");
        assert_eq!(index.get("pkg", "x86_64").unwrap().version, "1.0");
        assert_eq!(mark_of(&dir, &url_of(&srv)).as_deref(), Some(TS_OLD));
    }

    #[test]
    fn stale_mirror_is_skipped_for_the_next_one() {
        let (sk, _kd, keys) = keyring();
        let a_routes = signed_routes(&index_at("pkg", "2.0", Some(TS_NEW)), &sk);
        let a = fake_http_server_sequences(Arc::clone(&a_routes));
        let b_routes = signed_routes(&index_at("pkg", "2.0", Some(TS_NEW)), &sk);
        let b = fake_http_server_sequences(Arc::clone(&b_routes));
        let dir = TempDir::new().unwrap();
        let repo = repo_with(vec![url_of(&a), url_of(&b)], keys, &dir);
        repo.fetch_index().unwrap();
        assert_eq!(mark_of(&dir, &url_of(&a)).as_deref(), Some(TS_NEW));

        // Mirror A is rolled back; B moves on.
        publish(&a_routes, &index_at("pkg", "1.0", Some(TS_OLD)), &sk);
        publish(&b_routes, &index_at("pkg", "3.0", Some("2026-12-20T00:00:00Z")), &sk);
        let index = repo.fetch_index().expect("the second mirror answers");
        assert_eq!(index.get("pkg", "x86_64").unwrap().version, "3.0");
        assert_eq!(mark_of(&dir, &url_of(&a)).as_deref(), Some(TS_NEW));
        assert_eq!(mark_of(&dir, &url_of(&b)).as_deref(), Some("2026-12-20T00:00:00Z"));
    }

    /// Stop serving anything from the mirror behind `routes` (every request
    /// gets a 404).
    fn take_down(routes: &Routes) {
        routes.lock().expect("routes lock").clear();
    }

    #[test]
    fn a_failed_primary_does_not_let_an_older_index_in_through_a_secondary() {
        // Review finding A1: the host accepted a December INDEX from A; A then
        // stops answering and B, never used, serves a validly signed January
        // INDEX.  B is judged against A's mark, because both are mirrors of
        // the same list.
        let (sk, _kd, keys) = keyring();
        let a_routes = signed_routes(&index_at("pkg", "2.0", Some(TS_NEW)), &sk);
        let a = fake_http_server_sequences(Arc::clone(&a_routes));
        let b_routes = signed_routes(&index_at("pkg", "1.0", Some(TS_OLD)), &sk);
        let b = fake_http_server_sequences(Arc::clone(&b_routes));
        let dir = TempDir::new().unwrap();
        let repo = repo_with(vec![url_of(&a), url_of(&b)], keys, &dir);
        let (_, from) = repo.fetch_index_and_mirror().unwrap();
        assert_eq!(from, url_of(&a));

        take_down(&a_routes);
        let err = repo.fetch_index().err().expect("the older INDEX from B must be refused");
        match &err {
            RepoError::IndexRollback { mirror, offered, seen, from } => {
                assert_eq!(mirror, &url_of(&b));
                assert_eq!(offered, TS_OLD);
                assert_eq!(seen, TS_NEW);
                assert_eq!(from, &url_of(&a));
            }
            other => panic!("expected IndexRollback, got {other}"),
        }
        assert!(err.to_string().contains("another mirror of the same list"), "{err}");
        let cached = repo.load_cached_index().unwrap().unwrap();
        assert_eq!(cached.get("pkg", "x86_64").unwrap().version, "2.0");
        assert_eq!(mark_of(&dir, &url_of(&b)), None, "a refused INDEX records nothing");
        assert!(matches!(repo.fetch_index_uncached_ok(), Err(RepoError::IndexRollback { .. })));

        // B catching up is accepted, and the supplier is reported as B.
        publish(&b_routes, &index_at("pkg", "2.0", Some(TS_NEW)), &sk);
        let (index, from) = repo.fetch_index_and_mirror().expect("B at the same INDEX");
        assert_eq!(index.get("pkg", "x86_64").unwrap().version, "2.0");
        assert_eq!(from, url_of(&b));
        assert_eq!(mark_of(&dir, &url_of(&b)).as_deref(), Some(TS_NEW));
    }

    #[test]
    fn a_refusal_on_one_mirror_does_not_fall_through_to_an_unmarked_one() {
        // Review finding A2: A replays the old INDEX (refused) and B serves the
        // same old INDEX; trying B must not change the answer.
        let (sk, _kd, keys) = keyring();
        let a_routes = signed_routes(&index_at("pkg", "2.0", Some(TS_NEW)), &sk);
        let a = fake_http_server_sequences(Arc::clone(&a_routes));
        let b_routes: Routes = Arc::new(Mutex::new(std::collections::HashMap::new()));
        let b = fake_http_server_sequences(Arc::clone(&b_routes));
        let dir = TempDir::new().unwrap();
        let repo = repo_with(vec![url_of(&a), url_of(&b)], keys, &dir);
        repo.fetch_index().unwrap();

        let old = index_at("pkg", "1.0", Some(TS_OLD));
        publish(&a_routes, &old, &sk);
        publish(&b_routes, &old, &sk);
        let err = repo.fetch_index().err().expect("refused on both mirrors");
        match &err {
            // The first refusal is reported: A's own mark.
            RepoError::IndexRollback { mirror, from, .. } => {
                assert_eq!(mirror, &url_of(&a));
                assert_eq!(from, &url_of(&a));
            }
            other => panic!("expected IndexRollback, got {other}"),
        }
        assert_eq!(repo.load_cached_index().unwrap().unwrap().get("pkg", "x86_64").unwrap().version, "2.0");
        assert_eq!(mark_of(&dir, &url_of(&b)), None);
    }

    #[test]
    fn rollback_override_lowers_every_mark_of_the_list() {
        let (sk, _kd, keys) = keyring();
        let a_routes = signed_routes(&index_at("pkg", "2.0", Some(TS_NEW)), &sk);
        let a = fake_http_server_sequences(Arc::clone(&a_routes));
        let b_routes = signed_routes(&index_at("pkg", "1.0", Some(TS_OLD)), &sk);
        let b = fake_http_server_sequences(Arc::clone(&b_routes));
        let dir = TempDir::new().unwrap();
        let repo = repo_with(vec![url_of(&a), url_of(&b)], keys, &dir);
        repo.fetch_index().unwrap();
        take_down(&a_routes);

        let index = repo
            .index_from_mirror(&url_of(&b), true, CacheWrite::Required, true)
            .ok()
            .expect("override accepts the older INDEX");
        assert_eq!(index.get("pkg", "x86_64").unwrap().version, "1.0");
        assert_eq!(mark_of(&dir, &url_of(&a)).as_deref(), Some(TS_OLD));
        assert_eq!(mark_of(&dir, &url_of(&b)).as_deref(), Some(TS_OLD));
        // The next run accepts the same INDEX without the override.
        repo.fetch_index().expect("same INDEX after the override");
    }

    #[test]
    fn a_pinned_tag_neither_holds_back_nor_is_held_back_by_the_configured_list() {
        // jpkg conform pins a release tag with JPKG_MIRROR; the tag's INDEX is
        // regenerated after the rolling one, so its mark is newer.  The
        // configured list does not look at it, and the pin does not look at
        // the list's marks.
        let (sk, _kd, keys) = keyring();
        let rolling = fake_http_server_sequences(signed_routes(&index_at("pkg", "2.0", Some(TS_OLD)), &sk));
        let tag = fake_http_server_sequences(signed_routes(&index_at("pkg", "2.0", Some(TS_NEW)), &sk));
        let dir = TempDir::new().unwrap();
        let pinned = repo_with(vec![url_of(&tag)], keys.clone(), &dir);
        pinned.fetch_index().unwrap();
        let configured = repo_with(vec![url_of(&rolling)], keys.clone(), &dir);
        configured.fetch_index().expect("an older rolling INDEX than the pinned tag's is fine");
        assert_eq!(mark_of(&dir, &url_of(&rolling)).as_deref(), Some(TS_OLD));
        assert_eq!(mark_of(&dir, &url_of(&tag)).as_deref(), Some(TS_NEW));
    }

    #[test]
    fn marks_are_per_mirror_url() {
        // A root moved to another mirror list, and a release tag pinned with
        // JPKG_MIRROR: each list compares only its own URLs' marks, so an
        // older INDEX from a URL of a list never used before is accepted.
        let (sk, _kd, keys) = keyring();
        let rolling = fake_http_server_sequences(signed_routes(&index_at("pkg", "2.0", Some(TS_NEW)), &sk));
        let tag = fake_http_server_sequences(signed_routes(&index_at("pkg", "1.0", Some(TS_OLD)), &sk));
        let dir = TempDir::new().unwrap();

        let repo = repo_with(vec![url_of(&rolling)], keys.clone(), &dir);
        repo.fetch_index().unwrap();

        let pinned = repo_with(vec![url_of(&tag)], keys.clone(), &dir);
        let index = pinned.fetch_index().expect("a mirror seen for the first time has no mark");
        assert_eq!(index.get("pkg", "x86_64").unwrap().version, "1.0");
        assert_eq!(mark_of(&dir, &url_of(&tag)).as_deref(), Some(TS_OLD));
        assert_eq!(mark_of(&dir, &url_of(&rolling)).as_deref(), Some(TS_NEW));

        // Back on the rolling mirror nothing was lost.
        repo.fetch_index().expect("rolling mirror still at its mark");

        // A trailing slash is the same mirror.
        let slash = repo_with(vec![format!("{}/", url_of(&rolling))], keys, &dir);
        slash.fetch_index().unwrap();
        let (state, _) = IndexState::load(&dir.path().join("db"));
        assert_eq!(state.len(), 2, "{state:?}");
    }

    #[test]
    fn clock_is_never_a_reason_to_refuse() {
        // An INDEX from years ago on a fresh root (pinned old release, or a
        // machine whose clock is far ahead) and one dated in the future (a
        // machine whose clock is behind) are both accepted: the age check
        // only warns.
        let (sk, _kd, keys) = keyring();
        for ts in ["2021-01-01T00:00:00Z", "2099-01-01T00:00:00Z"] {
            let srv = fake_http_server_sequences(signed_routes(&index_at("pkg", "1.0", Some(ts)), &sk));
            let dir = TempDir::new().unwrap();
            let repo = repo_with(vec![url_of(&srv)], keys.clone(), &dir);
            repo.fetch_index().unwrap_or_else(|e| panic!("{ts}: {e}"));
            assert_eq!(mark_of(&dir, &url_of(&srv)).as_deref(), Some(ts));
        }
    }

    #[test]
    fn corrupt_state_file_does_not_block_updates() {
        let (sk, _kd, keys) = keyring();
        let srv = fake_http_server_sequences(signed_routes(&index_at("pkg", "2.0", Some(TS_NEW)), &sk));
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("db");
        std::fs::create_dir_all(&db).unwrap();
        std::fs::write(db.join(index_state::STATE_FILE), b"\xff\xfe not toml [[[").unwrap();

        let repo = repo_with(vec![url_of(&srv)], keys, &dir);
        repo.fetch_index().expect("a damaged state file must not stop jpkg update");
        // The damaged file is kept for inspection and a good one replaces it.
        assert!(db.join(index_state::CORRUPT_FILE).exists());
        assert_eq!(mark_of(&dir, &url_of(&srv)).as_deref(), Some(TS_NEW));
    }

    #[test]
    fn concurrent_updates_leave_a_valid_state() {
        let (sk, _kd, keys) = keyring();
        let index = index_at("pkg", "2.0", Some(TS_NEW));
        let compressed = compress(&index);
        let sig = sign_detached(&sk, &compressed).to_vec();
        let mut routes = std::collections::HashMap::new();
        routes.insert("/INDEX.zst".to_owned(), (200, compressed));
        routes.insert("/INDEX.zst.sig".to_owned(), (200, sig));
        let srv = fake_http_server(Arc::new(routes));
        let dir = TempDir::new().unwrap();
        let url = url_of(&srv);

        let mut handles = Vec::new();
        for _ in 0..6 {
            let repo = repo_with(vec![url.clone()], keys.clone(), &dir);
            handles.push(thread::spawn(move || repo.fetch_index().map(|_| ()).map_err(|e| e.to_string())));
        }
        for h in handles {
            h.join().unwrap().expect("every concurrent update of the same INDEX succeeds");
        }
        assert_eq!(mark_of(&dir, &url).as_deref(), Some(TS_NEW));
        let cached = repo_with(vec![], keys, &dir).load_cached_index().unwrap().unwrap();
        assert_eq!(cached.timestamp.as_deref(), Some(TS_NEW));
    }

    #[test]
    fn signature_comes_from_the_mirror_that_served_the_index() {
        // Mirror A serves an INDEX with no signature; mirror B serves
        // another one with its signature.  A's INDEX must never be paired
        // with B's signature, and B's INDEX is what is returned.
        let (sk, _kd, keys) = keyring();
        let mut a_routes = std::collections::HashMap::new();
        a_routes.insert("/INDEX.zst".to_owned(), (200, compress(&index_at("from-a", "1.0", Some(TS_NEW)))));
        let a = fake_http_server(Arc::new(a_routes));
        let b = fake_http_server_sequences(signed_routes(&index_at("from-b", "1.0", Some(TS_NEW)), &sk));
        let dir = TempDir::new().unwrap();
        let repo = repo_with(vec![url_of(&a), url_of(&b)], keys, &dir);
        let index = repo.fetch_index().expect("mirror B verifies");
        assert!(index.get("from-b", "x86_64").is_some());
        assert!(index.get("from-a", "x86_64").is_none());
        assert_eq!(mark_of(&dir, &url_of(&a)), None);
    }

    // ── 2.2.14: size limits ───────────────────────────────────────────────────

    #[test]
    fn oversized_signature_is_a_signature_failure() {
        let (sk, _kd, keys) = keyring();
        let index = index_at("pkg", "1.0", Some(TS_NEW));
        let compressed = compress(&index);
        let mut sig = sign_detached(&sk, &compressed).to_vec();
        sig.extend_from_slice(&[0u8; 4096]);
        let mut routes = std::collections::HashMap::new();
        routes.insert("/INDEX.zst".to_owned(), (200, compressed));
        routes.insert("/INDEX.zst.sig".to_owned(), (200, sig));
        let srv = fake_http_server(Arc::new(routes));
        let dir = TempDir::new().unwrap();
        let repo = repo_with(vec![url_of(&srv)], keys, &dir);
        std::fs::create_dir_all(&repo.cache_dir).unwrap();
        assert!(matches!(
            repo.index_from_mirror(&url_of(&srv), true, CacheWrite::Required, false),
            Err(MirrorFailure::Signature)
        ));
    }

    #[test]
    fn the_signature_download_stops_at_64_bytes() {
        // Review finding: a signature limit raised to megabytes went
        // unnoticed, because an oversized signature fails verification
        // anyway.  The download itself must stop.
        assert_eq!(MAX_SIGNATURE_BYTES, 64);
        let mut routes = std::collections::HashMap::new();
        routes.insert("/a/INDEX.zst.sig".to_owned(), (200, vec![7u8; 64]));
        routes.insert("/b/INDEX.zst.sig".to_owned(), (200, vec![7u8; 65]));
        let srv = fake_http_server(Arc::new(routes));
        let base = url_of(&srv);
        assert_eq!(download_index_signature(&format!("{base}/a")).unwrap().len(), 64);
        match download_index_signature(&format!("{base}/b")) {
            Err(FetchError::TooLarge { limit, .. }) => assert_eq!(limit, 64),
            other => panic!("a 65-byte signature must be cut off: {other:?}"),
        }
    }

    #[test]
    fn index_decompression_is_bounded() {
        let big = vec![b'#'; 1 << 20];
        let compressed = zstd::encode_all(&big[..], 3).unwrap();
        assert!(compressed.len() < 4096, "a megabyte of one byte compresses to almost nothing");
        assert!(zstd_decompress_limited(&compressed, 1 << 20).is_ok());
        let err = zstd_decompress_limited(&compressed, (1 << 20) - 1).err().expect("over the limit");
        assert!(err.to_string().contains("more than"), "{err}");
    }

    // ── 2.2.14: names that become paths ───────────────────────────────────────

    #[test]
    fn fetch_package_refuses_strings_that_change_the_path() {
        let _env = crate::test_env_lock();
        // Audit PoC 8.
        let dir = TempDir::new().unwrap();
        let cache = dir.path().join("a/b/c/cache");
        let repo = Repo::new(
            vec!["http://127.0.0.1:9".to_owned()],
            PublicKeySet::empty(),
            cache.clone(),
            "x86_64".to_owned(),
        );
        for (name, version) in [
            ("foo", "x/../../../ESCAPED/evil"),
            ("../../../ESCAPED", "1.0"),
            ("foo", "1.0/../../x"),
            ("", "1.0"),
            ("foo", ""),
        ] {
            let err = repo.fetch_package(name, version).err().expect("must be refused");
            assert!(matches!(err, RepoError::Invalid(_)), "{name:?} {version:?}: {err}");
        }
        assert!(!dir.path().join("a/ESCAPED").exists());
        assert!(!cache.exists(), "refused before the cache directory is touched");

        let bad_arch = Repo::new(vec![], PublicKeySet::empty(), cache, "../x".to_owned());
        assert!(matches!(bad_arch.fetch_package("foo", "1.0"), Err(RepoError::Invalid(_))));
        assert!(matches!(Repo::from_rootfs(dir.path(), "x86/../.."), Err(RepoError::Invalid(_))));
    }

    #[test]
    fn package_download_stops_at_the_size_the_index_gives() {
        let body = vec![7u8; 4096];
        let mut routes = std::collections::HashMap::new();
        routes.insert("/pkg-1.0-x86_64.jpkg".to_owned(), (200, body.clone()));
        let srv = fake_http_server(Arc::new(routes));
        let dir = TempDir::new().unwrap();
        let repo = repo_with(vec![url_of(&srv)], PublicKeySet::empty(), &dir);

        // The size error is logged per mirror; the caller sees that no
        // mirror delivered the package.
        assert!(repo.fetch_package_sized("pkg", "1.0", 4095).is_err(), "larger than announced");
        let leftovers: Vec<_> = std::fs::read_dir(&repo.cache_dir).unwrap().flatten().collect();
        assert!(leftovers.is_empty(), "no partial file is left: {leftovers:?}");

        let path = repo.fetch_package_sized("pkg", "1.0", 4096).expect("exact size");
        assert_eq!(std::fs::read(path).unwrap(), body);
    }

    // ── 2.2.14: JPKG_MIRROR ───────────────────────────────────────────────────

    #[test]
    fn mirror_override_replaces_the_configured_list() {
        let _env = crate::test_env_lock();
        assert!(parse_mirror_env("").is_empty());
        assert!(parse_mirror_env("  \n").is_empty());
        assert_eq!(
            parse_mirror_env(" https://a.example/x \t https://b.example/y\n"),
            vec!["https://a.example/x", "https://b.example/y"]
        );

        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("etc/jpkg/keys")).unwrap();
        std::fs::write(dir.path().join("etc/jpkg/mirrors.conf"), "https://example.invalid/configured\n").unwrap();
        std::env::set_var("JPKG_MIRROR", "https://example.invalid/v1.2.5");
        let repo = Repo::from_rootfs(dir.path(), "aarch64");
        std::env::remove_var("JPKG_MIRROR");
        assert_eq!(repo.expect("repo").mirrors, vec!["https://example.invalid/v1.2.5"]);
        // The file was not touched and is what the next run uses.
        let repo = Repo::from_rootfs(dir.path(), "aarch64").expect("repo");
        assert_eq!(repo.mirrors, vec!["https://example.invalid/configured"]);
        assert_eq!(repo.state_dir, dir.path().join("var/db/jpkg"));
    }
}
