# jpkg — jonerix package manager

**Version 2.2.14** — Rust from-scratch port of the C jpkg 1.1.5.

jpkg is the system package manager for jonerix.  It handles package creation,
installation, removal, dependency resolution, Ed25519 signature verification,
and license-gate enforcement for a merged-usr (`/usr → /`) flat filesystem.

## Architecture

```
src/
├── lib.rs           Crate root — #![forbid(unsafe_code)], #![deny(warnings)]
├── types.rs         Newtypes: Sha256Hash, InstallMode, OrphanMode
├── util.rs          SHA-256, version comparison, license gate, layout audit
├── recipe.rs        recipe.toml + .jpkg metadata + INDEX TOML parsing
├── validate.rs      Package name / version / arch rules (anything that becomes a path)
├── index_state.rs   Per-mirror INDEX high-water marks (rollback protection)
├── archive.rs       .jpkg wire format: read, write, extract (with path-traversal guards)
├── sign.rs          Ed25519 keypair / sign / verify / PublicKeySet
├── canon.rs         Canonical-bytes construction for deterministic signing
├── db.rs            Installed-package database (fcntl-locked, C-format-compatible)
├── config.rs        Config files under etc/: which they are, and when jpkg may touch one
├── fetch.rs         Synchronous HTTPS (ureq + rustls): URL policy, size limits, trust store
├── repo.rs          INDEX management, mirror config, signature policy
├── deps.rs          Dependency resolution (topological sort, cycle detection)
├── cmd/             Subcommand implementations
│   ├── install.rs   Network install with signature verification
│   ├── local_install.rs   Local .jpkg install (files exempt; URLs verified)
│   ├── build.rs     Recipe build → .jpkg archive
│   ├── remove.rs    Package removal with orphan detection
│   ├── upgrade.rs   In-place upgrade
│   ├── update.rs    INDEX refresh
│   ├── search.rs    Package search
│   ├── info.rs      Package info query
│   ├── list.rs      Installed-package listing
│   ├── owns.rs      Path → owning package lookup, file-conflict report
│   ├── sign.rs      Sign a .jpkg in place
│   ├── verify.rs    Verify a .jpkg signature
│   ├── resign.rs    Bulk re-sign packages
│   ├── keygen.rs    Ed25519 keypair generation
│   ├── license_audit.rs   Transitive license compliance audit
│   └── build_world.rs     Full-tree build orchestration
└── bin/
    ├── jpkg.rs      Network subcommand dispatcher
    └── jpkg-local.rs   Local-only subcommand dispatcher
```

## Wire Format

```
[MAGIC      8B]  "JPKG\x00\x01\x00\x00"
[HDR_LEN    4B]  u32 little-endian
[METADATA   var] UTF-8 TOML (hdr_len bytes, NOT NUL-terminated)
[PAYLOAD    var] zstd-compressed tar archive (to EOF)
```

Byte-compatible with C jpkg 1.1.5.  Existing installed-package databases
(`/var/db/jpkg/installed/`) are read as-is; manifests C jpkg wrote with
absolute paths (`/bin/x`) are rewritten to the relative form (`bin/x`) the
first time a mutating verb takes the database lock.

## Upgrading to 2.2.14

Upgrade jpkg on its own first, then the rest:

```sh
jpkg update && jpkg upgrade jpkg &&
    jpkg update && jpkg verify jonerix-keys jpkg && jpkg upgrade
```

For an older image with an unregistered jpkg binary, use `jpkg install jpkg`
in place of `jpkg upgrade jpkg`. The old client installs 2.2.14.  It also
installs `jonerix-keys`, the new package that owns `/etc/jpkg/keys/*.pub`;
its `jonerix.pub` is the key every image already carries, so the keyring
is never empty during the hand-over.

## Repository trust (2.2.14)

- **Signed, fresh INDEX.**  With signatures required (the default), the
  INDEX must verify against a key in `etc/jpkg/keys` *and* carry a
  `[meta] timestamp`.  jpkg keeps, per mirror URL, the newest timestamp it
  accepted (`<root>/var/db/jpkg/index-state`).  The mirrors of the list in
  use (`mirrors.conf`, `repos.conf`, the default, or all of `JPKG_MIRROR`)
  are one repository: an INDEX older than the newest mark of any of them
  is refused, whichever mirror serves it, so a primary that fails or is
  blocked cannot hand the host to a secondary with an older INDEX.  The
  next mirror is still tried, under the same rule.  Marks of URLs outside
  the list are ignored: a release tag pinned with `JPKG_MIRROR` (as
  `jpkg conform` does) is judged against its own mark only, and never
  holds back the rolling list.  What is not covered: the first INDEX from
  a list none of whose mirrors has a mark yet (a fresh root, or a
  replaced mirror list) is accepted as it comes.  An INDEX older than
  `JPKG_INDEX_MAX_AGE_DAYS` (default 120) is used with a warning.
- **Fail closed.**  No usable key (empty, missing or unreadable keyring)
  means nothing is fetched or installed while signatures are required.
  Skipped key files are logged.  Under `--root`, a target without keys
  uses the host's `/etc/jpkg/keys`.  The error says how to put a key back
  (`docs/signing-keys.md`, "Recovering an empty keyring").
- **One validator** (`src/validate.rs`) for package names, versions and
  architectures wherever one becomes a path; invalid INDEX entries are
  dropped with a warning.
- **Transport.**  https only (loopback hosts and `JPKG_ALLOW_HTTP=1`
  excepted); an https-to-http redirect is refused.  Downloads are size
  limited (INDEX.zst 16 MiB, signature 64 bytes, a package to its INDEX
  size) and so is decompression (INDEX 64 MiB, package payload 16 GiB).
  `jpkg build` requires a sha256 for every remote source, and
  `jpkg-local build <url>` a `--recipe-sha256` for the recipe itself (or
  `--allow-unsigned`); without either the URL is not fetched.
- **Hooks** under `--root`: jpkg running as root chroots into a root that
  has `/bin/sh` and hands the hook body to the chrooted shell on stdin
  (the root path is an argument of a fixed wrapper script), so neither is
  ever pasted into shell text.  A root it cannot chroot into gets **no
  hooks** and a loud warning, unless `JPKG_HOST_HOOKS=1` (run them on the
  host with `JPKG_ROOT` set, the pre-2.2.14 behaviour image builders rely
  on).

### Environment

| Variable | Effect |
|----------|--------|
| `JPKG_MIRROR` | Whitespace-separated mirror URLs; replaces `mirrors.conf` and `repos.conf` for this run (`jpkg conform` uses it) |
| `JPKG_ALLOW_INDEX_ROLLBACK=1` | Accept an INDEX older than the marks of the mirror list in use, and lower them to it |
| `JPKG_INDEX_MAX_AGE_DAYS` | Warn when the INDEX is older than this many days (default 120, `0` = never) |
| `JPKG_ALLOW_HTTP=1` | Allow plain-http mirrors and downloads beyond loopback |
| `JPKG_HOST_HOOKS=1` | Run hooks for a root that cannot be chrooted into on the host |
| `JPKG_STAGE_DIR` | Staging directory for installs (as root, `TMPDIR` is ignored without it) |
| `JPKG_ARCH` | Architecture override (validated) |

## Config files (2.2.11)

A regular file a package ships under `etc/` is a config file (except under
`etc/init.d/`, `etc/cron.d/`, `etc/jpkg/keys/` and the CA trust store).
jpkg replaces or
deletes one only while it is pristine, i.e. what jpkg recorded; one the
admin changed is kept, and a new packaged version lands beside it as
`<file>.jpkg-new`.  The rule, its limits and what admins and recipe
authors need to know are in `src/config.rs` (module doc) and
`docs/packaging.md`, "Config files".  Nothing about it is stored in
archives, the INDEX or the database, so 2.2.10 and 2.2.11 verify and read
each other's packages and databases (pinned by the golden tests in
`src/canon.rs`).

## File modes and ownership (2.2.10)

- setuid, setgid and sticky bits survive packaging, extraction and install.
  Directories get the packaged mode only when jpkg creates them; existing
  directories such as `/tmp` and `/root` are never re-moded.
- Installing a package never overwrites a path owned by an installed package
  that declares `replaces = ["<that package>"]`.
- Overwriting a path another package owns (with no `replaces` relationship)
  is reported as a file conflict; upgrade-clean and `jpkg remove` leave paths
  that another installed package still lists.
- `jpkg owns <path>` names the owning package(s); `jpkg owns --conflicts`
  lists every file more than one package claims.

## Security

### Unsafe Code Audit

**Zero `unsafe` blocks.**  The crate root declares `#![forbid(unsafe_code)]`.
All dependencies that use `unsafe` internally (ed25519-dalek, zstd, tar, nix)
are well-audited, widely-deployed crates from the permissive-license ecosystem.

### Security Hardening (2.2.1)

| Finding | Severity | Mitigation |
|---------|----------|------------|
| Path traversal via crafted tar entries (`../`) | Critical | `validate_entry_path` rejects `..` that escapes dest |
| Symlink escape (create symlink then write through it) | High | `validate_symlink_target` uses depth arithmetic to reject escapes |
| Integer overflow in `hdr_len` on 32-bit | Medium | `checked_add` with explicit overflow guard |
| Predictable temp file (symlink attack on `.tmp`) | Medium | Uses `tempfile` crate with `O_EXCL` for atomic writes |
| TOCTOU between verify and extract | Medium | Signature verified on in-memory bytes, not re-read from disk |
| Non-UTF-8 metadata panic | Low | `metadata_str()` returns `Result`; `metadata()` panics documented |

### Signature Verification

- **Default policy: Require** — invalid or missing signatures are hard errors
- **Canonical bytes**: `"jpkg-canon\0" + CANON_VERSION(1B) + payload_sha256(32B) + metadata_toml`
- **Key format**: 32-byte raw Ed25519 public keys in `/etc/jpkg/keys/*.pub`,
  owned by the `jonerix-keys` package; key paths are package data, not
  config, so a key update or removal always lands
- **jpkg-local**: a local file or stdin is trusted as given; a URL is
  verified against the target root's keyring and policy unless
  `--allow-unsigned` is passed.  The download goes to a private staging
  directory (at most 4 GiB) and its signature is checked from the file
  before the package is read into memory, then once more on the bytes
  that are installed

### TLS

- Minimum TLS 1.2 (ring provider, rustls)
- Trust store: the host's `/etc/ssl/certs/ca-certificates.crt` (never the
  `--root` target's) when it holds at least 50 roots, else a compiled-in
  set of 112 roots (the Mozilla 2026-12-03 store without emSign Root CA -
  G1).  Distrusted roots are dropped from either.  `jpkg -v` names the
  store in use.
- 30-second connect + read timeouts
- Up to 10 redirects, each checked against the URL policy

## Building

```sh
# Inside the jonerix build container:
cargo build --release --frozen --target x86_64-unknown-linux-musl \
    --bin jpkg --bin jpkg-local
```

Produces two statically-linked musl binaries:
- `/bin/jpkg` — network subcommands
- `/bin/jpkg-local` — local-only subcommands
- `/bin/jpkg-conform` — version pinning (mksh script)

## Testing

```sh
cargo test          # unit, integration and doc tests
```

Set `JPKG_FETCH_TESTS=1` to enable network-dependent tests, and
`JPKG_TEST_INDEX_DIR` to a directory of published `INDEX` files to check
every entry against the name, version and arch rules.
`JPKG_TEST_CA_BUNDLE` names a Mozilla PEM bundle for the trust-store test
(default: `sources/cacert-2026-12-03.pem` of the jonerix tree; skipped
when neither exists).

`.cargo/config.toml` runs the tests on one thread.  They also pass with
more (`cargo test -- --test-threads=4`, or a run from another directory,
which does not read that file): every test that sets a `JPKG_*` variable,
or runs code that reads one, takes `test_env_lock()` (`src/lib.rs`) first.

## License

MIT — Copyright (c) 2026 Jon-Erik G. Storm, Inc., a California Corporation,
doing business as LAVA GOAT SOFTWARE.

## Dependencies

The signing implementation uses ed25519-dalek 3 and curve25519-dalek 5.
It reads the same 32-byte public keys and 64-byte secret keys as 2.2.13.
Packages and detached INDEX signatures keep the same format. HTTPS uses
rustls. Neither binary needs shared LibreSSL libraries.

Review the licenses of the resolved Cargo dependencies when updating the
lockfile. `jpkg license-audit` checks package metadata and does not inspect
individual Rust crates.

Every crate is vendored in `vendor/` and the build is `--frozen
--offline`.  To change one:

1. Edit `Cargo.toml`, then run `cargo update -p <crate>` and
   `cargo vendor vendor` (with network) from this
   directory.  Delete the directory of any crate that is no longer in
   `Cargo.lock`.
2. Prune what the jonerix tree's `.gitignore` would drop from a clean
   checkout.  `tar` 0.4.47 ships `.claude/CLAUDE.md`, `.cursorrules`,
   `.gemini/config.yaml`, `AGENTS.md` and `REVIEW.md`; delete them and
   remove their entries from the `"files"` map of
   `vendor/tar/.cargo-checksum.json` (cargo checks only the files listed
   there).  For every crate, `git check-ignore --no-index` on the paths of
   its `"files"` map must print nothing.
3. `cargo build --release --frozen --offline` and `cargo test` must pass
   with no warnings, and the OSV check of `Cargo.lock` must come back
   clean except for the entries listed in `recipe.toml`.
