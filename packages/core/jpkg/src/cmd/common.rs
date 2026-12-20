// Copyright (c) 2026 Jon-Erik G. Storm, Inc., a California Corporation,
// doing business as LAVA GOAT SOFTWARE. All rights reserved.
// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fs;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

use walkdir::WalkDir;

use crate::archive::{ArchiveError, JpkgArchive};
use crate::config::{OnDisk, Recorded};
use crate::db::{DbError, FileEntry, InstalledDb, InstalledPkg, Ownership};
use crate::recipe::{Metadata, RecipeError};
use crate::util::sha256_file;

// ─── InstallError ────────────────────────────────────────────────────────────

#[derive(Debug)]
pub enum InstallError {
    Io(io::Error),
    Archive(ArchiveError),
    Db(DbError),
    Recipe(RecipeError),
    HookFailed {
        hook: &'static str,
        status: i32,
    },
    Conflict {
        path: String,
        owned_by: String,
    },
    /// Package has no signature but `signature_policy = require`.
    SignatureMissing {
        name: String,
        version: String,
    },
    /// Package carries a signature but it did not verify.
    SignatureInvalid {
        name: String,
        version: String,
        reason: String,
    },
    /// Package carries a signature referencing an unknown key.
    UnknownSigningKey {
        name: String,
        key_id: String,
    },
    /// Signatures are required and the keyring holds no usable key.
    Keyring(crate::sign::SignError),
    /// The package was refused before anything was written to the root
    /// (a payload that would leave the staging tree or the target root).
    Refused(String),
    /// I/O error tied to a specific filesystem path.
    ///
    /// Used wherever the bare `io::Error` would lose the path that triggered
    /// it — e.g. `symlinkat` returning `EEXIST` with no path attached.  See
    /// `install_files` for the canonical use site.
    FileOp {
        path: PathBuf,
        op: &'static str,
        source: io::Error,
    },
    /// Upgrade-clean discovered a foreign file under a directory the new
    /// package wants to replace with a symlink.  The user must remove the
    /// foreign file by hand (or pass an as-yet-unwritten escape hatch); we
    /// refuse to nuke unowned data.
    UpgradeForeignFiles {
        pkg: String,
        new_version: String,
        dir: PathBuf,
        foreign: Vec<PathBuf>,
    },
}

impl fmt::Display for InstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InstallError::Io(e) => write!(f, "I/O error: {e}"),
            InstallError::Archive(e) => write!(f, "archive error: {e}"),
            InstallError::Db(e) => write!(f, "database error: {e}"),
            InstallError::Recipe(e) => write!(f, "metadata error: {e}"),
            InstallError::HookFailed { hook, status } => {
                write!(f, "{hook} hook failed with exit status {status}")
            }
            InstallError::Conflict { path, owned_by } => {
                write!(f, "file conflict: {path} is owned by {owned_by}")
            }
            InstallError::SignatureMissing { name, version } => {
                write!(f, "signature missing for {name}-{version} (policy=require)")
            }
            InstallError::SignatureInvalid {
                name,
                version,
                reason,
            } => {
                write!(f, "signature invalid for {name}-{version}: {reason}")
            }
            InstallError::UnknownSigningKey { name, key_id } => {
                write!(f, "unknown signing key {key_id} for package {name}")
            }
            InstallError::Keyring(e) => write!(f, "{e}"),
            InstallError::Refused(why) => write!(f, "package refused: {why}"),
            InstallError::FileOp { path, op, source } => {
                write!(f, "cannot {op} at {}: {source}", path.display())
            }
            InstallError::UpgradeForeignFiles {
                pkg,
                new_version,
                dir,
                foreign,
            } => {
                // List up to 5 paths verbatim; truncate the rest.
                let shown: Vec<String> = foreign
                    .iter()
                    .take(5)
                    .map(|p| p.display().to_string())
                    .collect();
                let more = foreign.len().saturating_sub(shown.len());
                write!(
                    f,
                    "cannot install {pkg}-{new_version}: it turns {} from a \
                     directory into a symlink or back, and that directory \
                     holds files that are not this package's unchanged ones; \
                     move them out of the way (or restore the packaged copies) \
                     and retry: {}",
                    dir.display(),
                    if more > 0 {
                        format!("{} (+{} more)", shown.join(", "), more)
                    } else {
                        shown.join(", ")
                    }
                )
            }
        }
    }
}

impl std::error::Error for InstallError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            InstallError::Io(e) => Some(e),
            InstallError::Archive(e) => Some(e),
            InstallError::Db(e) => Some(e),
            InstallError::Recipe(e) => Some(e),
            InstallError::FileOp { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl From<io::Error> for InstallError {
    fn from(e: io::Error) -> Self {
        InstallError::Io(e)
    }
}

impl From<ArchiveError> for InstallError {
    fn from(e: ArchiveError) -> Self {
        InstallError::Archive(e)
    }
}

impl From<DbError> for InstallError {
    fn from(e: DbError) -> Self {
        InstallError::Db(e)
    }
}

impl From<RecipeError> for InstallError {
    fn from(e: RecipeError) -> Self {
        InstallError::Recipe(e)
    }
}

// ─── build_manifest ──────────────────────────────────────────────────────────

/// Walk `tree_root` recursively in sorted order and build a file manifest.
///
/// Paths are stored relative to `tree_root`, without a leading `/`.
/// Mirrors `build_file_manifest` in cmd_install.c:141-204 and
/// main_local.c:103-160.
///
/// Divergence from C: we use `walkdir` instead of raw opendir/readdir to get
/// deterministic sorted traversal for free, and we compute real SHA-256 for
/// regular files (the C code also does this via `sha256_file`).  For symlinks
/// the C code writes 64 zeros; we store an empty string in FileEntry.sha256
/// (matching the db.rs wire format — db.c:88-89 uses the all-zeros sentinel
/// in the manifest but that is re-added at serialisation time by db.rs).
pub fn build_manifest(tree_root: &Path) -> io::Result<Vec<FileEntry>> {
    let mut entries = Vec::new();

    for entry in WalkDir::new(tree_root).sort_by_file_name().into_iter() {
        let entry = entry
            .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("walkdir error: {e}")))?;

        let abs = entry.path();

        // Skip the root itself.
        if abs == tree_root {
            continue;
        }

        // SAFETY: every `abs` came from `WalkDir::new(tree_root)` with the root
        // itself skipped, so `strip_prefix(tree_root)` always succeeds.  The
        // expect is unreachable in production.
        let rel = abs
            .strip_prefix(tree_root)
            .expect("walkdir yields children of root")
            .to_string_lossy()
            .into_owned();

        // The manifest is line based (`<sha256> <mode> <path>[ -> <target>]`):
        // a name holding a line break would add lines of its own to it, and
        // one holding " -> " would read back as a symlink.
        if rel.contains(['\n', '\r']) || rel.contains(" -> ") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("payload path {rel:?} cannot be recorded in a manifest (line break or \" -> \" in its name)"),
            ));
        }

        let meta = abs.symlink_metadata()?;
        let mode = meta.mode();

        if meta.file_type().is_symlink() {
            let target = fs::read_link(abs)?.to_string_lossy().into_owned();
            if target.contains(['\n', '\r']) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("symlink {rel:?} has a line break in its target; it cannot be recorded in a manifest"),
                ));
            }
            entries.push(FileEntry {
                path: rel,
                sha256: String::new(), // db.rs serialises the zeros sentinel for symlinks
                size: 0,
                mode,
                symlink_target: Some(target),
                is_dir: false,
            });
        } else if meta.is_dir() {
            entries.push(FileEntry {
                path: rel,
                sha256: "0".repeat(64),
                size: 0,
                mode,
                symlink_target: None,
                is_dir: true,
            });
        } else {
            // Regular file.
            let digest = sha256_file(abs)?;
            let size = meta.len();
            entries.push(FileEntry {
                path: rel,
                sha256: digest,
                size,
                mode,
                symlink_target: None,
                is_dir: false,
            });
        }
    }

    Ok(entries)
}

// ─── run_hook ─────────────────────────────────────────────────────────────────

/// How a package hook is run for a given root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookPlan {
    /// The root is `/`: run the body with `/bin/sh` on this system.
    Live,
    /// Another root, jpkg is uid 0 and the root has a `/bin/sh`: chroot
    /// into it and run the body there.
    Chroot,
    /// Another root that cannot be chrooted into (not uid 0, or no shell in
    /// it yet) and `JPKG_HOST_HOOKS=1`: run the body on THIS system with
    /// `JPKG_ROOT` and `DESTDIR` naming the root.
    HostForRoot,
    /// Another root that cannot be chrooted into: do not run the hook.
    Skip,
}

/// `JPKG_HOST_HOOKS=1`: hooks for a root that cannot be chrooted into run
/// on the host (the behaviour of every jpkg before 2.2.14).
pub fn host_hooks_allowed_by_env() -> bool {
    std::env::var("JPKG_HOST_HOOKS").as_deref() == Ok("1")
}

/// Decide how a hook is run.  Pure: `is_root` and `host_hooks` are what
/// [`run_hook`] reads from the process (uid 0, `JPKG_HOST_HOOKS=1`).
///
/// Whether the root has a shell is asked inside the root: `<root>/bin/sh`
/// is resolved the way a chroot would, so a link that only resolves on the
/// host does not count.
pub fn hook_plan(rootfs: &Path, is_root: bool, host_hooks: bool) -> HookPlan {
    if rootfs == Path::new("/") {
        return HookPlan::Live;
    }
    let has_shell = crate::config::resolve_in_root(rootfs, Path::new("bin/sh")).is_some_and(|p| p.is_file());
    if is_root && has_shell {
        HookPlan::Chroot
    } else if host_hooks {
        HookPlan::HostForRoot
    } else {
        HookPlan::Skip
    }
}

/// The shell script that prepares a root, chroots into it and runs the hook
/// it reads from its standard input.  It is a constant: the root is passed
/// as the positional parameter `$1` and the hook body arrives on stdin (the
/// chrooted `sh -s` inherits it), so neither is ever pasted into shell
/// text.  A hook body can therefore not end a here-document early, and a
/// root path with a quote in it cannot break out of a quoted string.
const CHROOT_HOOK_SCRIPT: &str = r#"ROOT=$1
mkdir -p "$ROOT/dev" "$ROOT/proc" "$ROOT/sys" 2>/dev/null
_unmount() {
    umount "$ROOT/sys"  2>/dev/null || true
    umount "$ROOT/proc" 2>/dev/null || true
    umount "$ROOT/dev"  2>/dev/null || true
}
mountpoint -q "$ROOT/dev" 2>/dev/null || mount --bind /dev "$ROOT/dev" 2>/dev/null || true
mountpoint -q "$ROOT/proc" 2>/dev/null || mount -t proc proc "$ROOT/proc" 2>/dev/null || mount --bind /proc "$ROOT/proc" 2>/dev/null || true
mountpoint -q "$ROOT/sys" 2>/dev/null || mount -t sysfs sysfs "$ROOT/sys" 2>/dev/null || mount --bind /sys "$ROOT/sys" 2>/dev/null || true
trap _unmount EXIT INT TERM
chroot "$ROOT" /bin/sh -s
_rc=$?
_unmount
trap - EXIT INT TERM
exit $_rc
"#;

/// Run `program args...` with `body` on its standard input and wait for it.
/// The body is written from a thread so a hook that never reads its input
/// (or a body larger than a pipe) cannot block jpkg.
fn run_with_stdin(mut cmd: Command, body: &str) -> io::Result<ExitStatus> {
    use std::io::Write;
    use std::process::Stdio;
    let mut child = cmd.stdin(Stdio::piped()).spawn()?;
    let stdin = child.stdin.take();
    let text = body.to_owned();
    let writer = std::thread::spawn(move || {
        if let Some(mut pipe) = stdin {
            // The shell may exit before it has read everything (`exit 0`
            // early in a hook): a broken pipe is not an error.
            let _ = pipe.write_all(text.as_bytes());
            let _ = pipe.write_all(b"\n");
        }
    });
    let status = child.wait();
    let _ = writer.join();
    status
}

/// A zero exit status, for hooks that are not run.
fn success_status() -> io::Result<ExitStatus> {
    Command::new("true").status()
}

/// Run a hook body from a package's metadata.toml.
///
/// 1. An empty body does nothing.
/// 2. Root `/` ([`HookPlan::Live`]): `/bin/sh -c <body>` on this system with
///    `JPKG_ROOT=/` and `DESTDIR=/` in the environment.
/// 3. Another root with a shell, as uid 0 ([`HookPlan::Chroot`]):
///    /dev, /proc and /sys are mounted into the root by a constant wrapper
///    script, which then runs `chroot <root> /bin/sh -s` with the hook body
///    on standard input and unmounts on exit.  The environment is inherited
///    (so `JPKG_ROOT` still names the root as the host sees it, which the
///    hooks of openrc, shadow and sudo test for).
/// 4. Another root that cannot be chrooted into: the hook is **not run**
///    and a warning says so ([`HookPlan::Skip`]).  Before 2.2.14 it ran on
///    the host, as the invoking user, with `JPKG_ROOT` set; a hook that
///    does not honour `JPKG_ROOT` then changed the host.  `JPKG_HOST_HOOKS=1`
///    restores that ([`HookPlan::HostForRoot`]).
///
/// `JPKG_CONFFILES=1` is exported in every case (see docs/packaging.md).
///
/// Returns `Err(io::Error)` on execution failure; hook non-zero exit is mapped
/// to `InstallError::HookFailed` by the callers in install.rs.  A skipped
/// hook reports success.
pub fn run_hook(rootfs: &Path, hook_body: &str) -> io::Result<ExitStatus> {
    run_hook_with(
        rootfs,
        hook_body,
        hook_plan(rootfs, nix::unistd::getuid().is_root(), host_hooks_allowed_by_env()),
    )
}

/// [`run_hook`] with the decision already taken.
pub fn run_hook_with(rootfs: &Path, hook_body: &str, plan: HookPlan) -> io::Result<ExitStatus> {
    if hook_body.is_empty() {
        // Simulate a zero exit so callers don't have to special-case this.
        return success_status();
    }

    match plan {
        HookPlan::Chroot => {
            // `sh -c <script> <name> <root>`: the root is "$1" inside the
            // constant script; the body goes to the chrooted shell's stdin.
            // JPKG_CONFFILES=1: this jpkg protects config files (2.2.11); a
            // hook can test it (see docs/packaging.md before relying on it
            // to drop a carry).  chroot inherits it.
            let mut cmd = Command::new("/bin/sh");
            cmd.arg("-c")
                .arg(CHROOT_HOOK_SCRIPT)
                .arg("jpkg-hook")
                .arg(rootfs.as_os_str())
                .env("JPKG_CONFFILES", "1");
            run_with_stdin(cmd, hook_body)
        }
        HookPlan::Live | HookPlan::HostForRoot => {
            if plan == HookPlan::HostForRoot {
                log::warn!(
                    "JPKG_HOST_HOOKS=1: running a package hook for the root {} on this system, \
                     not inside that root",
                    rootfs.display()
                );
            }
            Command::new("/bin/sh")
                .arg("-c")
                .arg(hook_body)
                .env("JPKG_ROOT", rootfs.as_os_str())
                .env("DESTDIR", rootfs.as_os_str())
                .env("JPKG_CONFFILES", "1")
                .status()
        }
        HookPlan::Skip => {
            let first = hook_body.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
            let shown: String = first.chars().take(60).collect();
            log::warn!(
                "PACKAGE HOOK NOT RUN for the root {root}: jpkg cannot chroot into it ({why}), and \
                 running the hook on this system could change this system instead of the root.  \
                 The hook starts with: {shown:?}.  Install a shell into the root first (musl, \
                 toybox, mksh) and reinstall the package there, or set JPKG_HOST_HOOKS=1 to run \
                 hooks on this system with JPKG_ROOT/DESTDIR naming the root, as jpkg did before 2.2.14.",
                root = rootfs.display(),
                why = if nix::unistd::getuid().is_root() { "it has no /bin/sh yet" } else { "jpkg is not running as root" },
            );
            success_status()
        }
    }
}

// ─── flatten_merged_usr ───────────────────────────────────────────────────────

/// Flatten `destdir/usr/` into `destdir/` and `destdir/lib64/` into `destdir/lib/`.
///
/// Mirrors the shell one-liners in cmd_build.c:517-535 and main_local.c:174-186:
/// ```sh
/// if [ -d '$destdir/usr' ] && [ ! -L '$destdir/usr' ]; then
///     cp -a '$destdir/usr/.' '$destdir/' && rm -rf '$destdir/usr'
/// fi
/// if [ -d '$destdir/lib64' ] && [ ! -L '$destdir/lib64' ]; then
///     cp -a '$destdir/lib64/.' '$destdir/lib/' && rm -rf '$destdir/lib64'
/// fi
/// ```
///
/// We do this in pure Rust rather than shelling out so we can handle the case
/// where bsdtar / toybox is absent (tests).  The algorithm:
///
/// 1. Enumerate `src/` recursively.
/// 2. For each file, compute `dest = destdir/ + path_relative_to_src`.
/// 3. If dest already exists and both are regular files, overwrite it.
/// 4. If dest is an existing symlink, recreate it.
/// 5. Remove `src/` tree after copying.
pub fn flatten_merged_usr(destdir: &Path) -> io::Result<()> {
    let mut merged = flatten_dir_into(destdir, "usr", destdir)?;
    // Only a real lib64/ directory is merged, and only into a real lib/.
    if destdir.join("lib64").symlink_metadata().is_ok_and(|m| m.file_type().is_dir()) {
        let lib_dest = destdir.join("lib");
        ensure_real_dir(&lib_dest)?;
        merged |= flatten_dir_into(destdir, "lib64", &lib_dest)?;
    }
    if merged {
        // Relative links were validated where the archive had them.  The
        // merge moved them up a level: `usr/a/b/l -> ../../../x` stayed
        // inside the tree, `a/b/l -> ../../../x` does not.
        revalidate_symlinks(destdir)?;
    }
    Ok(())
}

fn flatten_refused(what: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

/// Make sure `dir` is a real directory (never a symlink to one), creating
/// it when nothing is there.  The parent is known to be a real directory.
fn ensure_real_dir(dir: &Path) -> io::Result<()> {
    match dir.symlink_metadata() {
        Ok(m) if m.file_type().is_dir() => Ok(()),
        Ok(_) => Err(flatten_refused(format!(
            "payload cannot be merged: {} is not a directory but a usr/ or lib64/ subtree needs it to be one",
            dir.display()
        ))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => fs::create_dir(dir),
        Err(e) => Err(e),
    }
}

/// Check every symlink of the staged tree against
/// [`crate::archive::validate_symlink_target`] at its final place.
fn revalidate_symlinks(stage: &Path) -> io::Result<()> {
    for entry in WalkDir::new(stage).into_iter() {
        let entry =
            entry.map_err(|e| io::Error::new(io::ErrorKind::Other, format!("walkdir: {e}")))?;
        if !entry.path_is_symlink() {
            continue;
        }
        let link = entry.path();
        let target = fs::read_link(link)?;
        let parent = link.parent().unwrap_or(stage);
        crate::archive::validate_symlink_target(parent, &target, stage).map_err(|msg| {
            flatten_refused(format!(
                "{} once usr/ is merged into the package root: {msg}",
                link.strip_prefix(stage).unwrap_or(link).display()
            ))
        })?;
    }
    Ok(())
}

/// Move all contents of `destdir/<src_name>/` into `dest_dir/`, then remove
/// the src dir.  Returns whether there was anything to merge.
///
/// Nothing here follows a symlink: directories are only merged into real
/// directories, and files and links are renamed into place (which replaces
/// a link at the destination instead of writing through it).  A payload
/// that ships `bin -> /somewhere` next to `usr/bin/x` is refused; before
/// 2.2.14 `x` was copied through the link, out of the staging tree.
fn flatten_dir_into(destdir: &Path, src_name: &str, dest_dir: &Path) -> io::Result<bool> {
    let src = destdir.join(src_name);

    // Only act on a real directory, not a symlink.
    match src.symlink_metadata() {
        Ok(m) if m.file_type().is_dir() => {}
        _ => return Ok(false), // not present or is a symlink — nothing to do
    }

    // Walk src top-down, recreate tree under dest_dir.  A directory is
    // visited before its contents, so by the time an entry is placed every
    // directory above its destination has been checked to be a real one.
    for entry in WalkDir::new(&src).sort_by_file_name().into_iter() {
        let entry =
            entry.map_err(|e| io::Error::new(io::ErrorKind::Other, format!("walkdir: {e}")))?;
        let abs = entry.path();
        if abs == src {
            continue;
        }
        // SAFETY: every `abs` came from `WalkDir::new(&src)`, so
        // `strip_prefix(&src)` always succeeds.  The expect is unreachable.
        let rel = abs.strip_prefix(&src).expect("walkdir child of src");
        let dest = dest_dir.join(rel);

        let m = abs.symlink_metadata()?;

        if m.is_dir() {
            let existed = dest.symlink_metadata().is_ok();
            ensure_real_dir(&dest)?;
            if !existed {
                fs::set_permissions(&dest, fs::Permissions::from_mode(m.mode() & 0o7777))?;
            }
        } else {
            // A file or a link.  Whatever non-directory is at the
            // destination is replaced, never followed.
            match dest.symlink_metadata() {
                Ok(dm) if dm.file_type().is_dir() => {
                    return Err(flatten_refused(format!(
                        "payload cannot be merged: {}/{} is a file or link, but the payload also ships a directory at that path",
                        src_name,
                        rel.display()
                    )));
                }
                _ => {}
            }
            fs::rename(abs, &dest)?;
        }
    }

    // Only directories are left.
    fs::remove_dir_all(&src)?;

    Ok(true)
}

// ─── install_files ────────────────────────────────────────────────────────────

/// Wrap a path-bound `io::Result` into an `InstallError::FileOp` so the
/// final error message tells the user which path tripped over which syscall.
///
/// Without this wrapper, the bare `io::Error` from `symlinkat(2)` is something
/// like `File exists (os error 17)` with no file path — useless triage info.
/// Every callsite in `install_files` and `clean_old_files_for_upgrade` that
/// touches the filesystem goes through this helper.
fn wrap_io<T>(result: io::Result<T>, path: &Path, op: &'static str) -> Result<T, InstallError> {
    result.map_err(|e| InstallError::FileOp {
        path: path.to_path_buf(),
        op,
        source: e,
    })
}

/// Copy all files from `stage_dir` into `rootfs`.
///
/// Uses `WalkDir` + per-file copy (regular files) / symlink recreation
/// rather than shelling out to tar.  This avoids the toybox-symlink-follow bug
/// documented in cmd_install.c:248-260 and the pipe deadlock with large packages
/// (cmd_install.c:260-262).
///
/// Directories are created first; symlinks are recreated verbatim; regular files
/// are overwritten.  This mirrors `tar -x` semantics: a destination symlink is
/// replaced by the new file, not followed.
///
/// # Modes (2.2.10)
///
/// Regular files get the staged mode **including** setuid/setgid/sticky
/// (`mode & 0o7777`), applied after the data is written: `fs::copy` sets the
/// mode before writing, and the kernel clears S_ISUID/S_ISGID on that write
/// unless the writer holds CAP_FSETID.  Directories get the staged mode only
/// when this install creates them; an existing directory keeps its mode, so a
/// package that ships `tmp/` or `root/` at 0755 cannot re-mode `/tmp` (1777)
/// or `/root` (0700).
///
/// # Config paths (2.2.11)
///
/// Called twice.  [`Pass::Rest`] writes everything except regular files and
/// symlinks at config paths (see [`crate::config`]); [`Pass::Config`] then
/// writes those, offers included, each under a scratch name (`<path>.jpkg-tmp`)
/// that is fsynced and renamed into place.  The caller re-checks the config
/// decisions between the two.  A failure in the first pass, or a crash in
/// either, leaves no half-written config file, and a failure before the
/// second pass leaves the copies the database still records.
///
/// # Errors
///
/// Returns [`InstallError::FileOp`] with the offending path on any filesystem
/// failure.  The 2.2.2-and-earlier behaviour of returning a bare `io::Error`
/// with no path attached made triage of upgrade-time collisions impossible
/// (see the 2.2.3 changelog: `symlinkat ... = -1 EEXIST` with no path).
fn install_files(stage_dir: &Path, rootfs: &Path, pass: Pass) -> Result<(), InstallError> {
    for entry in WalkDir::new(stage_dir).sort_by_file_name().into_iter() {
        let entry = entry.map_err(|e| {
            InstallError::Io(io::Error::new(
                io::ErrorKind::Other,
                format!("walkdir: {e}"),
            ))
        })?;
        let abs = entry.path();

        if abs == stage_dir {
            continue; // skip root
        }

        let rel = abs
            .strip_prefix(stage_dir)
            .expect("walkdir child of stage_dir");
        let dest = dest_in_root(rootfs, rel)?;

        let m = wrap_io(abs.symlink_metadata(), abs, "stat staged file")?;

        let at_config = !m.is_dir() && crate::config::is_config_path(&rel.to_string_lossy());
        if at_config != (pass == Pass::Config) {
            continue;
        }
        if pass == Pass::Config {
            install_config_object(abs, &dest, &m)?;
            continue;
        }

        if m.file_type().is_symlink() {
            let target = wrap_io(fs::read_link(abs), abs, "read staged symlink")?;
            // Remove any existing dest (symlink, file, or empty dir) before
            // recreating — matches tar -x "replace symlinks, not follow"
            // behaviour.  If the existing dest is a populated directory the
            // upgrade-clean step in extract_and_register should have already
            // emptied it; if it didn't, fall through and let the symlink call
            // surface the EEXIST with its path so the user can see exactly
            // what got in the way.
            if let Ok(dm) = dest.symlink_metadata() {
                if dm.is_dir() && !dm.file_type().is_symlink() {
                    // Try a plain rmdir first (empty dir case).  If that
                    // fails (ENOTEMPTY) leave the directory in place — the
                    // subsequent symlink() will fail with EEXIST and surface
                    // dest as the conflicting path.  We deliberately do NOT
                    // remove_dir_all here unconditionally; the caller is
                    // responsible for proving the directory is owned by the
                    // old version (see clean_old_files_for_upgrade).
                    let _ = fs::remove_dir(&dest);
                } else {
                    wrap_io(fs::remove_file(&dest), &dest, "remove existing file")?;
                }
            }
            if let Some(p) = dest.parent() {
                wrap_io(fs::create_dir_all(p), p, "create parent directory")?;
            }
            wrap_io(
                std::os::unix::fs::symlink(&target, &dest),
                &dest,
                "create symlink",
            )?;
        } else if m.is_dir() {
            let existed = dest.symlink_metadata().is_ok();
            if rootfs == Path::new("/") {
                wrap_io(fs::create_dir_all(&dest), &dest, "create directory")?;
            } else {
                // A link at this path is followed inside the root, never
                // on the host.
                wrap_io(crate::config::dir_in_root(rootfs, rel), &dest, "create directory")?;
            }
            if !existed {
                wrap_io(
                    fs::set_permissions(&dest, fs::Permissions::from_mode(m.mode() & 0o7777)),
                    &dest,
                    "set directory mode",
                )?;
            }
        } else if crate::config::is_key_path(&rel.to_string_lossy()) {
            // A package signing key: written under a scratch name and
            // renamed into place, so the keyring never lacks the key while
            // it is being replaced (the scratch name does not end in .pub
            // and is never loaded as a key).
            install_config_object(abs, &dest, &m)?;
        } else {
            // Regular file — remove any existing symlink/file at dest first so
            // we do not inadvertently write through a symlink.  Tolerate
            // missing files (first install) and existing-as-symlink (upgrade
            // from symlink → regular file).
            if let Ok(dm) = dest.symlink_metadata() {
                if dm.is_dir() && !dm.file_type().is_symlink() {
                    // Populated dir where a file should go — same constraint
                    // as the symlink branch: caller must have cleaned it.
                    let _ = fs::remove_dir(&dest);
                } else {
                    wrap_io(fs::remove_file(&dest), &dest, "remove existing file")?;
                }
            }
            if let Some(p) = dest.parent() {
                wrap_io(fs::create_dir_all(p), p, "create parent directory")?;
            }
            wrap_io(fs::copy(abs, &dest), &dest, "copy file")?;
            wrap_io(
                fs::set_permissions(&dest, fs::Permissions::from_mode(m.mode() & 0o7777)),
                &dest,
                "set file mode",
            )?;
        }
    }
    Ok(())
}

/// Where the staged entry `rel` goes in `rootfs`.
///
/// For the live root that is `/` + `rel`.  For any other root the parent
/// directory is resolved the way a chroot into the root would resolve it
/// ([`crate::config::dir_in_root`]): a link of the target tree that is
/// absolute, or that climbs with `..`, leads to a place inside the root,
/// never to the host.  Before 2.2.14 the host kernel resolved such a link
/// and the file landed on the machine running jpkg.
fn dest_in_root(rootfs: &Path, rel: &Path) -> Result<PathBuf, InstallError> {
    if rootfs == Path::new("/") {
        return Ok(rootfs.join(rel));
    }
    let (Some(parent), Some(name)) = (rel.parent(), rel.file_name()) else {
        return Ok(rootfs.join(rel));
    };
    if parent.as_os_str().is_empty() {
        return Ok(rootfs.join(name));
    }
    let dir = wrap_io(
        crate::config::dir_in_root(rootfs, parent),
        &rootfs.join(parent),
        "resolve directory inside the target root",
    )?;
    Ok(dir.join(name))
}

/// Which entries [`install_files`] writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pass {
    /// Everything except regular files and symlinks at config paths.
    Rest,
    /// Only regular files and symlinks at config paths.
    Config,
}

/// Write one regular file or symlink at a config path for
/// [`install_files`]: create it under a scratch name next to `dest`
/// (`<dest>.jpkg-tmp`; an interrupted install's leftover there is removed,
/// anything else is stepped around), apply the mode after the data (the
/// setuid reason above) and fsync, then rename it over `dest`.  `dest`
/// therefore holds either what was there or the whole new object.
fn install_config_object(src: &Path, dest: &Path, m: &fs::Metadata) -> Result<(), InstallError> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(p) = dest.parent() {
        wrap_io(fs::create_dir_all(p), p, "create parent directory")?;
    }
    let tmp = scratch_name(dest)?;
    let written = if m.file_type().is_symlink() {
        fs::read_link(src).and_then(|t| std::os::unix::fs::symlink(t, &tmp))
    } else {
        fs::File::open(src)
            .and_then(|mut from| {
                let mut to = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
                io::copy(&mut from, &mut to)?;
                to.flush()?;
                to.sync_all()
            })
            .and_then(|()| fs::set_permissions(&tmp, fs::Permissions::from_mode(m.mode() & 0o7777)))
    };
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        return Err(InstallError::FileOp { path: tmp, op: "write file", source: e });
    }
    if let Ok(dm) = dest.symlink_metadata() {
        if dm.is_dir() && !dm.file_type().is_symlink() {
            // Same constraint as for other files: only an empty directory
            // goes; a populated one makes the rename fail with its path.
            let _ = fs::remove_dir(dest);
        }
    }
    if let Err(e) = fs::rename(&tmp, dest) {
        let _ = fs::remove_file(&tmp);
        return Err(InstallError::FileOp { path: dest.to_path_buf(), op: "rename file into place", source: e });
    }
    Ok(())
}

/// A free scratch name next to `dest`: `<dest>.jpkg-tmp`, or `.jpkg-tmp.1`
/// to `.9` when something that is not jpkg's leftover (a directory, a FIFO)
/// sits there.  A leftover regular file or symlink is removed.
fn scratch_name(dest: &Path) -> Result<PathBuf, InstallError> {
    let base = crate::config::with_suffix(dest, crate::config::TMP_SUFFIX);
    for n in 0..10 {
        let tmp = if n == 0 { base.clone() } else { crate::config::with_suffix(&base, &format!(".{n}")) };
        match tmp.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(tmp),
            Err(e) => return Err(InstallError::FileOp { path: tmp, op: "check scratch name", source: e }),
            Ok(m) if m.file_type().is_file() || m.file_type().is_symlink() => {
                wrap_io(fs::remove_file(&tmp), &tmp, "remove stale scratch file")?;
                return Ok(tmp);
            }
            Ok(_) => {}
        }
    }
    Err(InstallError::FileOp {
        path: base,
        op: "find a free scratch name",
        source: io::Error::new(io::ErrorKind::AlreadyExists, "all taken"),
    })
}

// ─── cross-package ownership ─────────────────────────────────────────────────

/// How the package being installed relates to other packages' claims on the
/// non-directory paths it ships.
#[derive(Debug, Default, PartialEq, Eq)]
struct ClaimPlan {
    /// `(path, owner)`: `owner` declares `replaces = [<us>]` and still owns
    /// `path`, so we leave the path alone and do not claim it.
    yield_to: Vec<(String, String)>,
    /// `(path, owner)`: `owner` also owns `path` and neither package replaces
    /// the other.  We still install the path (last install wins, as before)
    /// but report the conflict.
    conflicts: Vec<(String, String)>,
}

/// Decide, for every non-directory path in `files`, whether another installed
/// package owns it and what to do about that.
///
/// * The other package replaces us (and we do not replace it) → yield.
/// * We replace the other package → no action here; `transfer_ownership`
///   moves the path to us after install.
/// * Anything else → conflict.
fn plan_claims(
    pkg_name: &str,
    our_replaces: &[String],
    files: &[FileEntry],
    others: &Ownership,
) -> ClaimPlan {
    let mut plan = ClaimPlan::default();
    for e in files.iter().filter(|e| !e.is_dir) {
        let claims = others.owners_of(&e.path);
        if claims.is_empty() {
            continue;
        }
        let we_replace = |owner: &str| our_replaces.iter().any(|r| r == owner);
        if let Some(c) = claims
            .iter()
            .find(|c| others.owner_replaces(&c.owner, pkg_name) && !we_replace(&c.owner))
        {
            plan.yield_to.push((e.path.clone(), c.owner.clone()));
            continue;
        }
        for c in claims.iter().filter(|c| !we_replace(&c.owner)) {
            plan.conflicts.push((e.path.clone(), c.owner.clone()));
        }
    }
    plan
}

/// Summarise `(path, owner)` pairs as `owner (n)` in owner-name order.
fn count_by_owner(pairs: &[(String, String)]) -> String {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for (_, owner) in pairs {
        *counts.entry(owner.as_str()).or_default() += 1;
    }
    counts
        .iter()
        .map(|(o, n)| format!("{o} ({n})"))
        .collect::<Vec<_>>()
        .join(", ")
}

// ─── config files (2.2.11) ───────────────────────────────────────────────────

/// What step 5c decided, for the steps that write to the root later.  Each
/// list carries what jpkg recorded for the path, so 6b and 7a can decide
/// again just before writing.
#[derive(Debug, Default)]
struct ConfigPlan<'a> {
    /// Config files whose package copy is staged to land.
    install: Vec<(&'a FileEntry, Recorded<'a>)>,
    /// Config files kept, with the package's copy staged as `<path>.jpkg-new`.
    offer: Vec<(&'a FileEntry, Recorded<'a>)>,
    /// Symlinks and directories the package places at config paths (see
    /// [`crate::config::displace`]), with the link target this package's
    /// previous version recorded there, if any.
    displace: Vec<(&'a FileEntry, Recorded<'a>, Option<&'a str>)>,
}

/// Everything jpkg recorded for `path` before this install: this package's
/// previous manifest entry plus every other installed owner's.
fn recorded_for<'a>(
    path: &str,
    old_by_path: &std::collections::HashMap<&str, &'a FileEntry>,
    others: &'a Ownership,
) -> Recorded<'a> {
    let mut rec = Recorded::default();
    for c in others.owners_of(path) {
        rec.add(&c.sha256, c.symlink_target.as_deref(), c.is_dir);
    }
    if let Some(o) = old_by_path.get(path) {
        rec.add(&o.sha256, o.symlink_target.as_deref(), o.is_dir);
    }
    rec
}

/// Every hash that counts as package content at `e.path`: what jpkg
/// recorded there plus the copy being installed.
fn package_shas<'a>(e: &'a FileEntry, rec: &Recorded<'a>) -> Vec<&'a str> {
    let mut shas = rec.shas.clone();
    shas.push(&e.sha256);
    shas
}

/// What [`stage_config_file`] did with the staged copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Staged {
    /// Left in place; install_files writes it.
    Install,
    /// Dropped; the object on disk stays.
    Kept,
    /// Moved to `<path>.jpkg-new`; the object on disk stays.
    Offered,
}

/// Apply the decision for one config file to the STAGING tree: leave the
/// package's copy, drop it, or move it to `<path>.jpkg-new` -- the last only
/// when that slot on disk holds nothing or package content and the package
/// does not ship that path itself, so an admin's merge in progress there is
/// never overwritten.
fn stage_config_file(
    rootfs: &Path,
    stage_dir: &Path,
    pkg_name: &str,
    e: &FileEntry,
    rec: &Recorded<'_>,
    disk: &OnDisk,
) -> Result<Staged, InstallError> {
    use crate::config::{self, Action};
    let staged = stage_dir.join(&e.path);
    let (p, s) = (&e.path, config::NEW_SUFFIX);
    // Say "changed locally" only when jpkg recorded something here.
    let why = if rec.shas.is_empty() && rec.links.is_empty() && !rec.dir {
        "which no package installed"
    } else {
        "changed locally"
    };
    match config::action(disk, &e.sha256, rec) {
        Action::Install => Ok(Staged::Install),
        Action::Keep => {
            wrap_io(fs::remove_file(&staged), &staged, "drop staged config file")?;
            log::info!("jpkg: {pkg_name}: kept /{p} ({why})");
            Ok(Staged::Kept)
        }
        Action::KeepAndNew => {
            let new = config::with_suffix(&staged, s);
            let free = new.symlink_metadata().is_err()
                && config::new_slot_free(rootfs, p, &package_shas(e, rec)).unwrap_or_else(|err| {
                    log::warn!("jpkg: cannot check /{p}{s} ({err}); leaving it alone");
                    false
                });
            if free {
                wrap_io(fs::rename(&staged, &new), &staged, "stage config .jpkg-new")?;
                log::warn!("jpkg: {pkg_name}: kept /{p} ({why}); the packaged version is /{p}{s}");
                Ok(Staged::Offered)
            } else {
                wrap_io(fs::remove_file(&staged), &staged, "drop staged config file")?;
                log::warn!(
                    "jpkg: {pkg_name}: kept /{p} ({why}); the packaged version was NOT written: \
                     /{p}{s} is not an earlier packaged copy, so it is left alone (the package \
                     offers its copy again the next time it changes /{p})"
                );
                Ok(Staged::Kept)
            }
        }
    }
}

/// Step 5c.  For every config file in `files` (see [`crate::config`]) decide
/// whether the package's copy may land; for every symlink or directory the
/// package places at a config path, check that what [`crate::config::displace`]
/// will need is possible.  Only the STAGING tree is touched, so an error here
/// (including a probe error) aborts before the root is written.  Runs after
/// the yield step, so yielded paths never get here.
fn plan_config_files<'a>(
    rootfs: &Path,
    stage_dir: &Path,
    pkg_name: &str,
    pkg_version: &str,
    replaced: &[(&str, InstalledPkg)],
    old_pkg: Option<&'a InstalledPkg>,
    files: &'a [FileEntry],
    others: &'a Ownership,
) -> Result<ConfigPlan<'a>, InstallError> {
    use crate::config::{self, Displace};
    let mut plan = ConfigPlan::default();
    let old_by_path: std::collections::HashMap<&str, &'a FileEntry> = old_pkg
        .map(|o| o.files.iter().map(|e| (e.path.as_str(), e)).collect())
        .unwrap_or_default();

    // Symlinks and directories the package places at config paths first,
    // parents before children: where a link is removed or saved aside to
    // make room for a directory, everything below it is decided as if
    // nothing were there yet (6b clears the link before anything is written
    // through it), never by looking through the link.
    let shipped: HashSet<&str> = files.iter().map(|e| e.path.as_str()).collect();
    let mut gone_links: Vec<&str> = Vec::new();
    let below = |links: &[&str], p: &str| {
        links.iter().any(|l| p.strip_prefix(l).is_some_and(|r| r.starts_with('/')))
    };
    for n in files.iter().filter(|n| config::is_config_path(&n.path) && !config::is_config(n)) {
        let rec = recorded_for(&n.path, &old_by_path, others);
        let own = old_by_path.get(n.path.as_str()).and_then(|o| o.symlink_target.as_deref());
        let dest = rootfs.join(&n.path);
        let disk = if below(&gone_links, &n.path) {
            OnDisk::Missing
        } else {
            wrap_io(config::on_disk(rootfs, &n.path), &dest, "check config path")?
        };
        let own_link = own.is_some_and(|t| matches!(&disk, OnDisk::Link(d) if d == t));
        let decision = config::displace(&disk, n, &rec, leads_to_dir(&disk, &dest, &n.path, rootfs), own_link);
        if decision == Displace::Keep {
            keep_admin_object(stage_dir, pkg_name, n, &rec)?;
        }
        if decision == Displace::Remove && own_link {
            check_link_contents(rootfs, &n.path, &old_by_path, replaced, pkg_name, pkg_version)?;
        }
        if decision == Displace::Remove && !own_link && matches!(disk, OnDisk::Link(_)) {
            // Another package's link that cannot be followed here (an
            // absolute one under --root) but does lead to a directory in the
            // root: removing it would break that package, following it would
            // write outside the root.  Refuse before any write -- unless this
            // package replaces every owner of the link (a takeover), and the
            // directory the link leads to holds only their unchanged files.
            let owners = others.owners_of(&n.path);
            let taken_over = !owners.is_empty() && owners.iter().all(|c| replaced.iter().any(|(r, _)| *r == c.owner));
            if taken_over {
                check_link_contents(rootfs, &n.path, &old_by_path, replaced, pkg_name, pkg_version)?;
            } else if config::resolve_in_root(rootfs, Path::new(&n.path)).is_some_and(|p| p.is_dir()) {
                return Err(InstallError::FileOp {
                    path: dest,
                    op: "place a directory over another package's symlink to a directory, which cannot be \
                         followed inside this root (install without --root, or have that package use a \
                         relative link)",
                    source: io::Error::new(io::ErrorKind::AlreadyExists, "in use by another package"),
                });
            }
        }
        if matches!(decision, Displace::Remove | Displace::Save) && matches!(disk, OnDisk::Link(_)) {
            gone_links.push(&n.path);
        }
        if decision == Displace::Save {
            let save = config::with_suffix(&dest, config::SAVE_SUFFIX);
            let refuse = |why: &'static str, source: io::Error| InstallError::FileOp {
                path: save.clone(),
                op: why,
                source,
            };
            if shipped.contains(format!("{}{}", n.path, config::SAVE_SUFFIX).as_str()) {
                return Err(refuse(
                    "keep a locally changed config path (the package itself ships its .jpkg-save)",
                    io::Error::new(io::ErrorKind::AlreadyExists, "would overwrite"),
                ));
            }
            match save.symlink_metadata() {
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Ok(_) => {
                    return Err(InstallError::FileOp {
                        path: save,
                        op: "keep a locally changed config file (move the existing .jpkg-save away and retry)",
                        source: io::Error::new(io::ErrorKind::AlreadyExists, "would overwrite"),
                    });
                }
                Err(err) => return Err(refuse("check config .jpkg-save", err)),
            }
        }
        plan.displace.push((n, rec, own));
    }

    for e in files.iter().filter(|e| config::is_config(e)) {
        let rec = recorded_for(&e.path, &old_by_path, others);
        let dest = rootfs.join(&e.path);
        let disk = if below(&gone_links, &e.path) {
            OnDisk::Missing
        } else {
            wrap_io(config::on_disk(rootfs, &e.path), &dest, "check config file")?
        };
        // A directory jpkg recorded here (the package's own old layout, or
        // another owner's) is decided in 7a, once upgrade-clean has had the
        // chance to empty it.
        let staged = if disk == OnDisk::Dir && rec.dir {
            Staged::Install
        } else {
            stage_config_file(rootfs, stage_dir, pkg_name, e, &rec, &disk)?
        };
        match staged {
            Staged::Install => plan.install.push((e, rec)),
            Staged::Offered => plan.offer.push((e, rec)),
            Staged::Kept => {}
        }
    }
    Ok(plan)
}

/// True when `disk` is a symlink at `abs` (`rel` under `rootfs`) that
/// install_files may follow: create_dir_all resolves it on the host, so it
/// counts only when that host resolution is the same directory the link
/// leads to inside the root.  Under an alternate root that rules out an
/// absolute link, and a relative one that climbs out of the root.
fn leads_to_dir(disk: &OnDisk, abs: &Path, rel: &str, rootfs: &Path) -> bool {
    if !matches!(disk, OnDisk::Link(_)) {
        return false;
    }
    let (Ok(host), Some(inside)) = (fs::canonicalize(abs), crate::config::resolve_in_root(rootfs, Path::new(rel))) else {
        return false;
    };
    let inside = fs::canonicalize(&inside).unwrap_or(inside);
    host == inside && host.is_dir()
}

/// Before 6b removes a link to make room for the directory this package now
/// ships -- its own previous link, or the link of packages it replaces:
/// everything below the directory the link leads to (resolved inside the
/// root, as a chroot would, and through any further links that lead to
/// directories) must be what this package's previous version or a package
/// it replaces (`replaced`) recorded there (by its real path) and still
/// pristine, or an untouched offer or scratch file of jpkg's for one of
/// those.  Anything else -- the admin's files, another package's -- would
/// silently drop out of /etc, so the install is refused before any write,
/// naming it, the same way a directory turning into a link is refused.  A
/// link that leads nowhere has nothing below it.
fn check_link_contents(
    rootfs: &Path,
    link_rel: &str,
    old_by_path: &std::collections::HashMap<&str, &FileEntry>,
    replaced: &[(&str, InstalledPkg)],
    pkg_name: &str,
    pkg_version: &str,
) -> Result<(), InstallError> {
    // Each replaced package's manifest by path (two of them may record the
    // same path with different contents).
    let theirs: Vec<std::collections::HashMap<&str, &FileEntry>> = replaced
        .iter()
        .map(|(_, p)| p.files.iter().map(|e| (e.path.as_str(), e)).collect())
        .collect();
    let Some(target) = crate::config::resolve_in_root(rootfs, Path::new(link_rel)) else {
        return Ok(());
    };
    let top = target.clone();
    let mut dirs = vec![target];
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut foreign: Vec<PathBuf> = Vec::new();
    while let Some(dir) = dirs.pop() {
        if !dir.is_dir() || !seen.insert(dir.clone()) {
            continue;
        }
        for entry in WalkDir::new(&dir).min_depth(1) {
            let entry = entry.map_err(|e| {
                InstallError::Io(io::Error::new(io::ErrorKind::Other, format!("walkdir {}: {e}", dir.display())))
            })?;
            if entry.file_type().is_dir() {
                continue;
            }
            let Ok(rel) = entry.path().strip_prefix(rootfs) else {
                continue;
            };
            let key = rel.to_string_lossy();
            let pristine = |rec: &Recorded<'_>| !crate::config::keep_probe(crate::config::on_disk(rootfs, &key), rec);
            let ours = match old_by_path.get(key.as_ref()) {
                Some(o) => pristine(&Recorded::entry(o)),
                None => crate::config::is_package_leftover(rootfs, &key, old_by_path),
            } || theirs.iter().any(|m| match m.get(key.as_ref()) {
                Some(e) => pristine(&Recorded::entry(e)),
                None => crate::config::is_package_leftover(rootfs, &key, m),
            });
            if !ours {
                foreign.push(entry.path().to_path_buf());
            }
            // A link below that leads to a directory: what is behind it
            // drops out of /etc too.
            // (Not one that points back up to the directory itself, an
            // ancestor or the root: nothing new is behind that.)
            if entry.path_is_symlink() {
                if let Some(next) = crate::config::resolve_in_root(rootfs, rel) {
                    if !top.starts_with(&next) {
                        dirs.push(next);
                    }
                }
            }
        }
    }
    if foreign.is_empty() {
        return Ok(());
    }
    foreign.sort();
    foreign.dedup();
    Err(InstallError::UpgradeForeignFiles {
        pkg: pkg_name.to_string(),
        new_version: pkg_version.to_string(),
        dir: rootfs.join(link_rel),
        foreign,
    })
}

/// [`crate::config::Displace::Keep`]: the admin's object stays, so the
/// package's symlink is dropped from staging (it may already be gone when
/// 6b repeats 5c's decision).
fn keep_admin_object(
    stage_dir: &Path,
    pkg_name: &str,
    n: &FileEntry,
    rec: &Recorded<'_>,
) -> Result<(), InstallError> {
    let staged = stage_dir.join(&n.path);
    if staged.symlink_metadata().is_ok() {
        wrap_io(fs::remove_file(&staged), &staged, "drop staged symlink")?;
        let why = if rec.shas.is_empty() && rec.links.is_empty() && !rec.dir {
            "which no package installed"
        } else {
            "changed locally"
        };
        log::warn!(
            "jpkg: {pkg_name}: kept /{} ({why}); the package's link to {} was not written",
            n.path,
            n.symlink_target.as_deref().unwrap_or("?")
        );
    }
    Ok(())
}

/// A config path this package is giving up (remove, or an upgrade that no
/// longer ships it) stays because another package also lists it.  If what
/// is there is this package's copy and no remaining owner recorded those
/// bytes, the remaining owner will treat it as changed locally from now
/// on: say so, and how to get the owner's own copy back.
pub(crate) fn warn_left_for_co_owner(rootfs: &Path, pkg_name: &str, e: &FileEntry, others: &Ownership) {
    if !crate::config::is_config(e) {
        return;
    }
    let claims = others.owners_of(&e.path);
    match crate::config::on_disk(rootfs, &e.path) {
        Ok(OnDisk::File(h)) if h == e.sha256 && !claims.iter().any(|c| c.sha256 == h) => {
            let owners: Vec<&str> = claims.iter().map(|c| c.owner.as_str()).collect();
            log::warn!(
                "jpkg: /{p} stays for {o}, but it holds {pkg_name}'s copy, which {o} will keep as \
                 changed locally; to get {first}'s own copy: rm /{p} && jpkg install --force {first}",
                p = e.path,
                o = owners.join(", "),
                first = owners.first().copied().unwrap_or("?"),
            );
        }
        _ => {}
    }
}

/// Step 6b.  Clear the way for the symlinks and directories the package
/// places at config paths, deciding again on what is there now: a pristine
/// file in the way of a directory is removed, anything not pristine is
/// moved to `<path>.jpkg-save` (never over an existing one).
fn displace_config_paths(
    rootfs: &Path,
    stage_dir: &Path,
    pkg_name: &str,
    pkg_version: &str,
    plan: &ConfigPlan<'_>,
) -> Result<(), InstallError> {
    use crate::config::{self, Displace};
    for (n, rec, own) in &plan.displace {
        let from = rootfs.join(&n.path);
        let disk = config::on_disk(rootfs, &n.path).unwrap_or_else(|err| {
            log::warn!("jpkg: cannot check /{} ({err}); treating it as changed", n.path);
            OnDisk::Other
        });
        let own_link = own.is_some_and(|t| matches!(&disk, OnDisk::Link(d) if d == t));
        match config::displace(&disk, n, rec, leads_to_dir(&disk, &from, &n.path, rootfs), own_link) {
            Displace::Leave => {}
            Displace::Keep => keep_admin_object(stage_dir, pkg_name, n, rec)?,
            Displace::Remove => wrap_io(fs::remove_file(&from), &from, "remove packaged file in the way of a directory")?,
            Displace::Save => {
                let to = config::with_suffix(&from, config::SAVE_SUFFIX);
                if to.symlink_metadata().is_ok() {
                    return Err(InstallError::FileOp {
                        path: to,
                        op: "keep a locally changed config file (move the existing .jpkg-save away and retry)",
                        source: io::Error::new(io::ErrorKind::AlreadyExists, "would overwrite"),
                    });
                }
                match fs::rename(&from, &to) {
                    Ok(()) => log::warn!(
                        "jpkg: {pkg_name}-{pkg_version} replaces /{p} with a link or a directory; \
                         what was there is now /{p}{s}",
                        p = n.path,
                        s = config::SAVE_SUFFIX
                    ),
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                    Err(err) => {
                        return Err(InstallError::FileOp {
                            path: from,
                            op: "save locally changed config file",
                            source: err,
                        })
                    }
                }
            }
        }
    }
    Ok(())
}

/// Step 7a.  Upgrade-clean, 6b and the non-config copy have run; look at
/// every config path once more right before its file is written, so an
/// object that changed since 5c is kept the same way, an offer slot the
/// admin started using is left alone, and a directory jpkg recorded is
/// replaced only if it is now empty.  The writes themselves (7b) follow
/// immediately; an edit made during them can still be lost.  Probe errors
/// keep: nothing here aborts on one, because the root has already been
/// written.
fn recheck_config_files(
    rootfs: &Path,
    stage_dir: &Path,
    pkg_name: &str,
    plan: &mut ConfigPlan<'_>,
) -> Result<(), InstallError> {
    use crate::config;
    let (s, mut offer) = (config::NEW_SUFFIX, Vec::new());
    for (e, rec) in std::mem::take(&mut plan.offer) {
        let free = config::new_slot_free(rootfs, &e.path, &package_shas(e, &rec)).unwrap_or(false);
        if free {
            offer.push((e, rec));
        } else {
            let staged = config::with_suffix(&stage_dir.join(&e.path), s);
            wrap_io(fs::remove_file(&staged), &staged, "drop staged config .jpkg-new")?;
            log::warn!(
                "jpkg: {pkg_name}: /{p}{s} changed during the upgrade; the packaged version of /{p} was NOT written",
                p = e.path
            );
        }
    }
    let mut install = Vec::new();
    for (e, rec) in std::mem::take(&mut plan.install) {
        let disk = config::on_disk(rootfs, &e.path).unwrap_or_else(|err| {
            log::warn!("jpkg: cannot check /{} ({err}); keeping it", e.path);
            OnDisk::Other
        });
        let empty_recorded_dir =
            disk == OnDisk::Dir && rec.dir && config::is_empty_dir(rootfs, &e.path).unwrap_or(false);
        let staged = if empty_recorded_dir {
            Staged::Install
        } else {
            stage_config_file(rootfs, stage_dir, pkg_name, e, &rec, &disk)?
        };
        match staged {
            Staged::Install => install.push((e, rec)),
            Staged::Offered => offer.push((e, rec)),
            Staged::Kept => {}
        }
    }
    plan.install = install;
    plan.offer = offer;
    Ok(())
}

// ─── upgrade-clean ────────────────────────────────────────────────────────────

/// Remove old-manifest files that are no longer in the new manifest, and
/// resolve dir→symlink (or symlink→dir) collisions for the same package
/// being upgraded.
///
/// This is what every real package manager does on upgrade (apt's dpkg
/// backend, rpm, pacman, …): the manifest of the previous version tells you
/// which files YOU put on disk, so you know which files YOU are allowed to
/// take back.  Anything you find under a path you used to own that isn't in
/// the old manifest is unowned data — the user's, or another package's — and
/// must not be silently destroyed.
///
/// # Algorithm
///
/// 1. Read the OLD installed pkg from the db (caller guarantees same name).
/// 2. Build a set of paths in the NEW manifest (`new_paths`).
/// 3. For each entry in `old_files - new_files` that no OTHER installed
///    package still lists (`others`), delete it from rootfs:
///    - Regular file or symlink → `remove_file`
///    - Directory → defer (we collect them and rmdir at the end in reverse
///      sorted order so leaves come before parents).
/// 4. For each path that is a populated directory in old_files but a SYMLINK
///    in the new manifest (`dir_to_symlink`):
///    - Walk the on-disk directory.
///    - Every file underneath must be in the OLD manifest (i.e. owned by us).
///    - If any foreign file is found, return [`InstallError::UpgradeForeignFiles`].
///    - Otherwise `remove_dir_all` it.
///
/// The reverse for symlink→dir is handled by `install_files`' `remove_file`
/// branch (symlinks always rm cheaply, no contents to worry about).
///
/// # Why we tolerate failures at this stage
///
/// Old-manifest entries that are already gone (because a previous failed
/// upgrade half-cleaned, or an admin deleted them) must not abort the new
/// install.  ENOENT is silently tolerated; any other error is propagated.
fn clean_old_files_for_upgrade(
    rootfs: &Path,
    old_pkg: &InstalledPkg,
    new_files: &[FileEntry],
    new_pkg_name: &str,
    new_pkg_version: &str,
    others: &Ownership,
) -> Result<(), InstallError> {
    use std::collections::HashMap;

    // Build a lookup of new manifest entries keyed by path.
    let new_by_path: HashMap<&str, &FileEntry> =
        new_files.iter().map(|e| (e.path.as_str(), e)).collect();

    // Collect dir paths to rmdir at the very end, leaves first.
    let mut stale_dirs: Vec<PathBuf> = Vec::new();

    // First pass — handle dir→symlink transitions before bulk file removal.
    // We need to validate ownership of dir contents BEFORE we start removing
    // anything, so a failed validation leaves the system untouched (atomicity:
    // either we succeed and the dir is gone, or we error and on-disk state
    // matches the pre-upgrade db).
    let mut dirs_to_blast: Vec<PathBuf> = Vec::new();

    // Build a set of file paths (no-leading-slash, relative to rootfs)
    // that the OLD package owned, for the foreign-file check below.
    let old_owned: std::collections::HashMap<&str, &FileEntry> =
        old_pkg.files.iter().map(|e| (e.path.as_str(), e)).collect();

    for old in &old_pkg.files {
        let new_entry = new_by_path.get(old.path.as_str()).copied();
        let is_dir_in_old = old.is_dir;
        let is_symlink_in_new = new_entry
            .map(|e| e.symlink_target.is_some())
            .unwrap_or(false);
        if is_dir_in_old && is_symlink_in_new {
            // Verify the on-disk dir is entirely owned by the old package.
            let Some(on_disk) = crate::config::existing_in_root(rootfs, Path::new(&old.path)) else {
                continue; // nothing at that path inside this root
            };
            // Use symlink_metadata to avoid following a stray symlink at the
            // ownership-check target (defence in depth — the old manifest
            // says it's a dir, but if reality differs we just bail).
            let md = match on_disk.symlink_metadata() {
                Ok(m) => m,
                Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => {
                    // Old dir already gone (admin cleanup or prior failed
                    // upgrade) — nothing to do.
                    continue;
                }
                Err(e) => {
                    return Err(InstallError::FileOp {
                        path: on_disk,
                        op: "stat old directory",
                        source: e,
                    });
                }
            };
            if !md.is_dir() || md.file_type().is_symlink() {
                // Manifest says dir but reality says something else — leave
                // it alone and let install_files surface the collision.
                continue;
            }
            // Walk the on-disk dir, checking every contained path is in
            // old_owned (with the rootfs-relative form).
            let mut foreign: Vec<PathBuf> = Vec::new();
            for entry in WalkDir::new(&on_disk).into_iter() {
                let entry = entry.map_err(|e| {
                    InstallError::Io(io::Error::new(
                        io::ErrorKind::Other,
                        format!("walkdir while scanning {}: {e}", on_disk.display()),
                    ))
                })?;
                let abs = entry.path();
                if abs == on_disk {
                    continue;
                }
                // Compute the rootfs-relative key for old_owned lookup.
                let rel = match abs.strip_prefix(rootfs) {
                    Ok(r) => r,
                    Err(_) => continue,
                };
                let rel_str = rel.to_string_lossy();
                // If the entry isn't in the old manifest, it's foreign.
                // is_dir entries get skipped: directories on disk that
                // happen to be unowned (e.g. an empty subdir made by the
                // user) shouldn't be flagged — only their CONTENTS matter
                // for the "is it safe to nuke?" question.  But a foreign
                // FILE inside a foreign DIR still surfaces correctly
                // because the file's path itself isn't in old_owned.
                let on_disk_md = match abs.symlink_metadata() {
                    Ok(m) => m,
                    Err(_) => continue,
                };
                let is_dir = on_disk_md.is_dir() && !on_disk_md.file_type().is_symlink();
                match old_owned.get(rel_str.as_ref()) {
                    // An untouched offer, or an interrupted install's
                    // scratch, next to an owned path is jpkg's, not the
                    // admin's.
                    None if !is_dir
                        && !crate::config::is_package_leftover(rootfs, &rel_str, &old_owned) =>
                    {
                        foreign.push(abs.to_path_buf())
                    }
                    None => {}
                    // 2.2.11: an owned file or link at a config path that the
                    // admin changed -- also into a directory -- is theirs now;
                    // blasting the directory would destroy it, so it stops
                    // the upgrade like a foreign file.
                    Some(owned) if crate::config::keep_on_disk(rootfs, owned) => {
                        foreign.push(abs.to_path_buf())
                    }
                    Some(_) => {}
                }
            }
            if !foreign.is_empty() {
                foreign.sort();
                return Err(InstallError::UpgradeForeignFiles {
                    pkg: new_pkg_name.to_string(),
                    new_version: new_pkg_version.to_string(),
                    dir: on_disk,
                    foreign,
                });
            }
            dirs_to_blast.push(on_disk);
        }
    }

    // Second pass — bulk-delete old files that aren't in the new manifest.
    // (Same-path-different-kind transitions get handled in install_files,
    // EXCEPT for the populated-dir-to-symlink case, which we just validated
    // above and are about to blast.)
    for old in &old_pkg.files {
        let still = new_by_path.get(old.path.as_str());
        // 2.2.11: jpkg's own leftovers next to a config file this version no
        // longer ships as one (dropped, turned into a link or a directory,
        // or left to a co-owner): an untouched offer is stale, and so is an
        // interrupted install's scratch.  Dropping them first also lets a
        // directory holding one empty out.
        if crate::config::is_config(old) && !still.is_some_and(|n| crate::config::is_config(n)) {
            if let Err(e) = crate::config::drop_stale_new(rootfs, &old.path, &[&old.sha256]) {
                log::warn!("jpkg: could not check /{}{}: {e}", old.path, crate::config::NEW_SUFFIX);
            }
        }
        if crate::config::is_config_path(&old.path) && still.map_or(true, |n| n.is_dir) {
            if let Err(e) = crate::config::drop_scratch(rootfs, &old.path) {
                log::warn!("jpkg: could not check /{}{}: {e}", old.path, crate::config::TMP_SUFFIX);
            }
        }
        if still.is_some() {
            // Path still owned in new manifest — install_files will overwrite
            // appropriately.  Don't remove it here or there'd be a window
            // where the rootfs is missing the file.
            continue;
        }
        if others.is_claimed(&old.path) {
            // Another installed package still lists this path (a shared
            // init script, a link a `replaces` package took over, …).  It
            // is theirs now; deleting it would break them.
            warn_left_for_co_owner(rootfs, new_pkg_name, old, others);
            log::debug!(
                "jpkg: upgrade-clean: keeping {} (still owned by {})",
                old.path,
                others
                    .owners_of(&old.path)
                    .iter()
                    .map(|c| c.owner.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            continue;
        }
        if crate::config::keep_on_disk(rootfs, old) {
            // 2.2.11: a config file the admin changed (or that cannot be
            // checked) stays where it is and is theirs from now on.
            log::warn!(
                "jpkg: {new_pkg_name}-{new_pkg_version} no longer ships /{}; kept your locally changed copy (no package owns it now)",
                old.path
            );
            continue;
        }
        let Some(on_disk) = crate::config::existing_in_root(rootfs, Path::new(&old.path)) else {
            continue; // nothing at that path inside this root
        };
        if old.is_dir {
            // Defer; remove after all child files are unlinked.
            stale_dirs.push(on_disk);
            continue;
        }
        // Regular file or symlink.  Tolerate ENOENT (admin cleanup, prior
        // failed upgrade).  symlink_metadata to avoid following symlinks.
        match fs::symlink_metadata(&on_disk) {
            Ok(_) => {
                wrap_io(
                    fs::remove_file(&on_disk),
                    &on_disk,
                    "remove old-manifest file",
                )?;
            }
            // ENOTDIR: a parent is no longer a directory (the admin replaced
            // it with a file), so this path cannot exist.
            Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => {}
            Err(e) => {
                return Err(InstallError::FileOp {
                    path: on_disk,
                    op: "stat old-manifest file",
                    source: e,
                });
            }
        }
    }

    // Blast the validated dir→symlink directories.
    for dir in &dirs_to_blast {
        wrap_io(
            fs::remove_dir_all(dir),
            dir,
            "remove old-manifest directory contents",
        )?;
    }

    // Sort stale dirs longest-first so we rmdir leaves before parents.
    stale_dirs.sort_by(|a, b| b.as_os_str().len().cmp(&a.as_os_str().len()));
    for d in &stale_dirs {
        // rmdir, not remove_dir_all — only succeed if empty, otherwise
        // leave it.  Matches `db.remove` semantics in db.rs (line 512).
        // ENOENT and ENOTEMPTY are both silently ignored (same as the C
        // jpkg-1.1.5 behaviour).
        match fs::remove_dir(d) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => { /* ENOTEMPTY etc. — leave it */ }
        }
    }

    Ok(())
}

// ─── extract_and_register ────────────────────────────────────────────────────

/// Extract `archive` into `rootfs`, build the file manifest, register in `db`,
/// and handle `replaces = [...]` ownership transfer.
///
/// Shape:
/// 1. Parse the embedded TOML metadata.
/// 2. Create a temp staging directory under the target root's `var/tmp`, unless
///    `JPKG_STAGE_DIR` or the standard temp environment explicitly overrides it.
/// 3. `archive.extract(stage)` — decompresses the zstd(tar) payload.
/// 4. `flatten_merged_usr(stage)` — jonerix merged-usr layout.
/// 5. Build the NEW file manifest from the staged tree (needed before step 6).
///    5b. Cross-package ownership (2.2.10): drop staged paths still owned by
///    a package that declares `replaces = [<this package>]`, and warn about
///    paths another package owns without any `replaces` relationship.
///    5c. Config files (2.2.11): decide, in the staging tree only, which
///    config files land, which are kept, and which get a `.jpkg-new`; refuse
///    here, before any write, what 6b could not do safely.
/// 6. Upgrade-clean: if `db.get(name)?` returns Some(old), remove old-manifest
///    files that aren't in the new manifest and that no other package owns,
///    and resolve dir→symlink layout flips owned by the same package.
///    6b. Clear the way for symlinks and directories at config paths
///    (`.jpkg-save`, or jpkg's own link removed).
/// 7. `install_files(stage, rootfs, Pass::Rest)` — copy everything but
///    files and links at config paths.  7a. Decide every config file again.
///    7b. `Pass::Config` — write those, each atomically.  7c. Remove offers
///    made stale by a config file that now matches.
/// 8. `db.insert(InstalledPkg { metadata, files })`.
/// 9. For each name in `metadata.package.replaces`:
///    `db.transfer_ownership(replaced, pkg_name, &shared_paths)`.
/// 10. Clean up the staging directory.
///
/// # 2.2.3 — upgrade-clean
///
/// Steps 5 & 6 are new in 2.2.3.  Without them, replacing `/lib/terminfo`
/// (populated dir, owned by ncurses-r3) with a symlink (`lib/terminfo ->
/// ../share/terminfo` in ncurses-r4) failed at step 7 with `EEXIST` because
/// install_files' `remove_dir` only succeeds on empty dirs.  Now we read
/// old_pkg's manifest, verify every file under the doomed dir is owned by
/// the same package being upgraded, and only then `remove_dir_all` it.  If
/// foreign files are found, we surface them in the error message and refuse
/// to nuke user data.
///
/// Divergences from C:
/// - We build the manifest from the staging dir, not from the rootfs, so
///   paths are relative without the rootfs prefix — matching db.c's format.
/// - We do the flatten before copying so the staging dir is canonical; the C
///   code's `install_files` does a safety-re-flatten inline (cmd_install.c:268).
/// - No `audit_layout_tree` call; the archive crate already enforces this at
///   create time via `ArchiveError::UnflatLayout`.
pub fn extract_and_register(
    archive: &JpkgArchive,
    rootfs: &Path,
    db: &InstalledDb,
) -> Result<InstalledPkg, InstallError> {
    // ── 1. Parse metadata ─────────────────────────────────────────────────
    // Use metadata_str() rather than metadata() so a corrupt archive with
    // non-UTF-8 metadata bytes returns an error instead of panicking.
    let metadata = Metadata::from_str(archive.metadata_str()?)?;
    // The name becomes a database directory, and the names in `replaces`
    // are looked up there: nothing is staged for a header that fails the
    // validator.
    metadata.validate_identity()?;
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
        .unwrap_or("(unversioned)")
        .to_string();

    // ── 2. Staging dir ────────────────────────────────────────────────────
    // Use a randomly named, newly-created directory.  The old
    // jpkg-stage-<pkg>-<pid> path was predictable and collided when parallel
    // installs extracted the same package name inside one process.
    let stage_guard = make_install_stage_dir(rootfs)?;
    let stage_dir = stage_guard.path().to_path_buf();

    // ── 3. Extract ────────────────────────────────────────────────────────
    archive.extract(&stage_dir)?;

    // ── 4. Flatten usr/ and lib64/ ────────────────────────────────────────
    flatten_merged_usr(&stage_dir).map_err(|e| match e.kind() {
        io::ErrorKind::InvalidData => InstallError::Refused(e.to_string()),
        _ => InstallError::Io(e),
    })?;

    // ── 5. Build the new manifest now (before install) so upgrade-clean can
    //       diff it against the old manifest.  Built from the staging dir so
    //       sha256s etc. are computed exactly once.
    let mut files = build_manifest(&stage_dir).map_err(|e| match e.kind() {
        io::ErrorKind::InvalidData => InstallError::Refused(e.to_string()),
        _ => InstallError::Io(e),
    })?;

    // ── 5b. Cross-package ownership.  Look up which OTHER installed packages
    //        list any path we ship (or used to ship).
    let old_pkg = db.get(&pkg_name)?;
    let others = {
        let mut wanted: HashSet<&str> = files.iter().map(|e| e.path.as_str()).collect();
        if let Some(old) = &old_pkg {
            wanted.extend(old.files.iter().map(|e| e.path.as_str()));
        }
        db.path_owners(Some(&wanted), Some(&pkg_name))?
    };
    let plan = plan_claims(&pkg_name, &metadata.package.replaces, &files, &others);

    // Yield: a package that declares `replaces = [<us>]` owns these paths.
    // Drop them from the staging tree and from our manifest so installing
    // (or reinstalling) us cannot clobber them — e.g. toybox must not lay
    // its /bin/<applet> links over uutils', bsdtar's or ncurses'.
    if !plan.yield_to.is_empty() {
        for (path, owner) in &plan.yield_to {
            log::debug!("jpkg: {pkg_name}: leaving {path} to {owner}");
            let staged = stage_dir.join(path);
            wrap_io(fs::remove_file(&staged), &staged, "drop yielded path")?;
        }
        let yielded: HashSet<&str> = plan.yield_to.iter().map(|(p, _)| p.as_str()).collect();
        files.retain(|e| !yielded.contains(e.path.as_str()));
        log::info!(
            "jpkg: {pkg_name}: left {} path(s) to packages that replace it: {}",
            plan.yield_to.len(),
            count_by_owner(&plan.yield_to)
        );
    }

    // Conflict: someone else owns a path we are about to overwrite, and
    // neither package replaces the other.  Keep the historical behaviour
    // (install it; last install wins) but say so, naming the paths.
    if !plan.conflicts.is_empty() {
        const SHOW: usize = 8;
        let shown: Vec<String> = plan
            .conflicts
            .iter()
            .take(SHOW)
            .map(|(p, o)| format!("/{p} ({o})"))
            .collect();
        let more = plan.conflicts.len().saturating_sub(SHOW);
        log::warn!(
            "jpkg: file conflict: {pkg_name}-{pkg_version} overwrites {} path(s) also owned by \
             other packages: {}{}; see `jpkg owns --conflicts`",
            plan.conflicts.len(),
            shown.join(", "),
            if more > 0 {
                format!(" (+{more} more)")
            } else {
                String::new()
            }
        );
    }

    // ── 5c. Config files (2.2.11): keep what the admin changed.  Touches
    //        only the staging tree.  The manifest keeps the package's hash
    //        either way.
    // Installed packages this one replaces, by name, for 5c's checks of
    // links it removes.  An unreadable record fails here, before any write,
    // as step 9 would fail on it after the root is written.
    let mut replaced: Vec<(&str, InstalledPkg)> = Vec::new();
    for r in metadata.package.replaces.iter().filter(|r| !r.is_empty()) {
        if let Some(p) = db.get(r)? {
            replaced.push((r.as_str(), p));
        }
    }
    let mut config_plan = plan_config_files(
        rootfs,
        &stage_dir,
        &pkg_name,
        &pkg_version,
        &replaced,
        old_pkg.as_ref(),
        &files,
        &others,
    )?;

    // ── 6. Upgrade-clean — only when an older version of this package is
    //       already in the db.  We do this BEFORE install_files so the
    //       populated-dir-to-symlink case (the ncurses bug) doesn't trip the
    //       symlink call's `EEXIST`.  Paths another package still owns are
    //       never removed.
    if let Some(old_pkg) = &old_pkg {
        log::debug!(
            "jpkg: upgrade-clean: {} {} -> {}",
            pkg_name,
            old_pkg.metadata.package.version.as_deref().unwrap_or("?"),
            pkg_version,
        );
        clean_old_files_for_upgrade(rootfs, old_pkg, &files, &pkg_name, &pkg_version, &others)?;
    }

    // ── 6b. Config paths (2.2.11): clear the way for a symlink or a
    //        directory the package places at a config path; anything not
    //        pristine there goes to <path>.jpkg-save.  After upgrade-clean,
    //        whose validation can still refuse the upgrade, and which never
    //        touches a path the new version still lists.
    displace_config_paths(rootfs, &stage_dir, &pkg_name, &pkg_version, &config_plan)?;

    // ── 7. Install files into rootfs, all but config files and links ─────
    install_files(&stage_dir, rootfs, Pass::Rest)?;

    // ── 7a. Config files (2.2.11): decide again right before writing them.
    recheck_config_files(rootfs, &stage_dir, &pkg_name, &mut config_plan)?;

    // ── 7b. Config files and links at config paths, each atomically.
    install_files(&stage_dir, rootfs, Pass::Config)?;

    // ── 7c. Config files (2.2.11): once a path holds the package's copy, a
    //        leftover <path>.jpkg-new that is pure package content is stale.
    //        Anything else there is the admin's and stays.  Only warns.
    for (e, rec) in &config_plan.install {
        let p = &e.path;
        match crate::config::drop_stale_new(rootfs, p, &package_shas(e, rec)) {
            Ok(true) => log::debug!("jpkg: removed stale /{p}{}", crate::config::NEW_SUFFIX),
            Ok(false) => {}
            Err(e) => log::warn!("jpkg: could not check /{p}{}: {e}", crate::config::NEW_SUFFIX),
        }
    }

    // ── 8. Register in DB ─────────────────────────────────────────────────
    let pkg = InstalledPkg {
        metadata: metadata.clone(),
        files: files.clone(),
    };
    db.insert(&pkg)?;

    // ── 9. Transfer ownership for replaces = [...] ───────────────────────
    // Collect paths we now own.
    let our_paths: Vec<&str> = files.iter().map(|e| e.path.as_str()).collect();

    for replaced_name in &metadata.package.replaces {
        if replaced_name.is_empty() {
            continue;
        }
        // Only transfer if they exist in the db.
        if db.get(replaced_name)?.is_some() {
            db.transfer_ownership(replaced_name, &pkg_name, &our_paths)?;
        }
    }

    Ok(pkg)
}

fn temp_env_is_set() -> bool {
    ["TMPDIR", "TEMP", "TMP"]
        .iter()
        .any(|key| std::env::var_os(key).is_some_and(|v| !v.is_empty()))
}

/// Where the staging directory is created.
///
/// `JPKG_STAGE_DIR` always wins.  Otherwise an unprivileged jpkg follows
/// TMPDIR/TEMP/TMP (`None`: the system temporary directory), and uid 0
/// ignores them: a root jpkg started with someone else's TMPDIR (`sudo -E`)
/// would stage in a directory that user owns, who could then swap the
/// staged tree before it is installed.
fn choose_install_stage_parent(
    rootfs: &Path,
    explicit_stage_dir: Option<PathBuf>,
    temp_env_set: bool,
    is_root: bool,
) -> Option<PathBuf> {
    if explicit_stage_dir
        .as_ref()
        .is_some_and(|p| !p.as_os_str().is_empty())
    {
        return explicit_stage_dir;
    }
    if temp_env_set && !is_root {
        return None;
    }
    if rootfs == Path::new("/") {
        Some(PathBuf::from("/var/tmp"))
    } else {
        Some(rootfs.join("var/tmp"))
    }
}

pub(crate) fn make_install_stage_dir(rootfs: &Path) -> Result<tempfile::TempDir, InstallError> {
    let explicit_stage_dir = std::env::var_os("JPKG_STAGE_DIR").map(PathBuf::from);
    let stage_parent = choose_install_stage_parent(
        rootfs,
        explicit_stage_dir,
        temp_env_is_set(),
        nix::unistd::getuid().is_root(),
    );
    let mut builder = tempfile::Builder::new();
    builder.prefix("jpkg-stage-");

    if let Some(parent) = stage_parent {
        fs::create_dir_all(&parent).map_err(|source| InstallError::FileOp {
            path: parent.clone(),
            op: "create staging directory parent",
            source,
        })?;
        builder
            .tempdir_in(&parent)
            .map_err(|source| InstallError::FileOp {
                path: parent,
                op: "create staging directory",
                source,
            })
    } else {
        builder.tempdir().map_err(InstallError::Io)
    }
}

// ─── resolve_rootfs ──────────────────────────────────────────────────────────

/// Determine the effective rootfs path.
///
/// Precedence: `--root` CLI arg > `$JPKG_ROOT` env > `"/"`.
pub fn resolve_rootfs(root_arg: Option<&str>) -> PathBuf {
    if let Some(r) = root_arg {
        return PathBuf::from(r);
    }
    if let Ok(r) = std::env::var("JPKG_ROOT") {
        if !r.is_empty() {
            return PathBuf::from(r);
        }
    }
    PathBuf::from("/")
}

// ─── resolve_arch ────────────────────────────────────────────────────────────

/// Determine the target architecture string.
/// Falls back to uname(2) via the `nix` crate.
pub fn resolve_arch() -> String {
    if let Ok(a) = std::env::var("JPKG_ARCH") {
        if !a.is_empty() {
            // The architecture is part of every package file name.
            match crate::validate::arch(&a) {
                Ok(()) => return a,
                Err(e) => log::error!("ignoring JPKG_ARCH: {e}"),
            }
        }
    }
    match nix::sys::utsname::uname() {
        Ok(u) => u.machine().to_string_lossy().into_owned(),
        Err(_) => "x86_64".to_string(),
    }
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::archive;
    use crate::db::InstalledDb;
    use crate::recipe::{DependsSection, FilesSection, HooksSection, Metadata, PackageSection};
    use std::os::unix::fs::symlink;
    use tempfile::TempDir;

    // ── Helpers ───────────────────────────────────────────────────────────────

    pub fn make_metadata(name: &str, version: &str) -> Metadata {
        Metadata {
            package: PackageSection {
                name: Some(name.to_string()),
                version: Some(version.to_string()),
                license: Some("MIT".to_string()),
                description: Some(format!("{name} test package")),
                arch: Some("x86_64".to_string()),
                replaces: vec![],
                conflicts: vec![],
            },
            depends: DependsSection::default(),
            hooks: HooksSection::default(),
            files: FilesSection::default(),
            signature: None,
        }
    }

    pub fn make_metadata_with_replaces(
        name: &str,
        version: &str,
        replaces: Vec<String>,
    ) -> Metadata {
        let mut m = make_metadata(name, version);
        m.package.replaces = replaces;
        m
    }

    /// Build a minimal synthetic .jpkg for testing.
    /// Contents:
    ///   bin/foo  — regular file with "foo content\n"
    ///   lib/bar  — regular file with "bar content\n"
    pub fn build_test_jpkg(tmp: &Path, name: &str, version: &str) -> PathBuf {
        let destdir = tmp.join(format!("destdir-{name}"));
        fs::create_dir_all(destdir.join("bin")).unwrap();
        fs::create_dir_all(destdir.join("lib")).unwrap();
        fs::write(destdir.join("bin/foo"), b"foo content\n").unwrap();
        fs::write(destdir.join("lib/bar"), b"bar content\n").unwrap();

        let meta = Metadata {
            package: PackageSection {
                name: Some(name.to_string()),
                version: Some(version.to_string()),
                license: Some("MIT".to_string()),
                description: Some("test".to_string()),
                arch: Some("x86_64".to_string()),
                replaces: vec![],
                conflicts: vec![],
            },
            depends: DependsSection::default(),
            hooks: HooksSection::default(),
            files: FilesSection::default(),
            signature: None,
        };
        let meta_toml = meta.to_string().unwrap();

        let out = tmp.join(format!("{name}-{version}-x86_64.jpkg"));
        archive::create(&out, &meta_toml, &destdir).unwrap();
        out
    }

    /// Build a .jpkg with a custom post_install hook.
    pub fn build_test_jpkg_with_hook(
        tmp: &Path,
        name: &str,
        version: &str,
        post_install: &str,
    ) -> PathBuf {
        let destdir = tmp.join(format!("destdir-hook-{name}"));
        fs::create_dir_all(destdir.join("bin")).unwrap();
        fs::write(destdir.join("bin/foo"), b"hook content\n").unwrap();

        let meta = Metadata {
            package: PackageSection {
                name: Some(name.to_string()),
                version: Some(version.to_string()),
                license: Some("MIT".to_string()),
                description: Some("hook test".to_string()),
                arch: Some("x86_64".to_string()),
                replaces: vec![],
                conflicts: vec![],
            },
            depends: DependsSection::default(),
            hooks: HooksSection {
                post_install: Some(post_install.to_string()),
                ..Default::default()
            },
            files: FilesSection::default(),
            signature: None,
        };
        let meta_toml = meta.to_string().unwrap();
        let out = tmp.join(format!("{name}-{version}-x86_64.jpkg"));
        archive::create(&out, &meta_toml, &destdir).unwrap();
        out
    }

    /// Build a .jpkg with `replaces = [replaced_name]` that owns bin/sh.
    pub fn build_jpkg_with_replaces(
        tmp: &Path,
        name: &str,
        version: &str,
        replaces: Vec<String>,
    ) -> PathBuf {
        let destdir = tmp.join(format!("destdir-replaces-{name}"));
        fs::create_dir_all(destdir.join("bin")).unwrap();
        fs::write(destdir.join("bin/sh"), b"#!/bin/sh\n").unwrap();

        let meta = Metadata {
            package: PackageSection {
                name: Some(name.to_string()),
                version: Some(version.to_string()),
                license: Some("MIT".to_string()),
                description: Some("replaces test".to_string()),
                arch: Some("x86_64".to_string()),
                replaces,
                conflicts: vec![],
            },
            depends: DependsSection::default(),
            hooks: HooksSection::default(),
            files: FilesSection::default(),
            signature: None,
        };
        let meta_toml = meta.to_string().unwrap();
        let out = tmp.join(format!("{name}-{version}-x86_64.jpkg"));
        archive::create(&out, &meta_toml, &destdir).unwrap();
        out
    }

    /// Build a .jpkg that ships `lib/terminfo/` as a populated DIRECTORY
    /// (mirrors ncurses-6.5-r3's layout pre-bug).  Two files live under it:
    /// `lib/terminfo/a` and `lib/terminfo/b`.  Used as the v1 in the
    /// dir→symlink upgrade test.
    pub fn build_jpkg_with_populated_terminfo_dir(
        tmp: &Path,
        name: &str,
        version: &str,
    ) -> PathBuf {
        let destdir = tmp.join(format!("destdir-popdir-{name}-{version}"));
        fs::create_dir_all(destdir.join("lib/terminfo")).unwrap();
        fs::write(destdir.join("lib/terminfo/a"), b"a entry\n").unwrap();
        fs::write(destdir.join("lib/terminfo/b"), b"b entry\n").unwrap();

        let meta = Metadata {
            package: PackageSection {
                name: Some(name.to_string()),
                version: Some(version.to_string()),
                license: Some("MIT".to_string()),
                description: Some("populated-terminfo test".to_string()),
                arch: Some("x86_64".to_string()),
                replaces: vec![],
                conflicts: vec![],
            },
            depends: DependsSection::default(),
            hooks: HooksSection::default(),
            files: FilesSection::default(),
            signature: None,
        };
        let meta_toml = meta.to_string().unwrap();
        let out = tmp.join(format!("{name}-{version}-x86_64.jpkg"));
        archive::create(&out, &meta_toml, &destdir).unwrap();
        out
    }

    /// Build a .jpkg that ships `lib/terminfo` as a SYMLINK to
    /// `../share/terminfo`, with the real terminfo content under
    /// `share/terminfo/`.  Mirrors ncurses-6.5-r4's intended layout.
    /// This is the v2 in the dir→symlink upgrade test.
    pub fn build_jpkg_with_terminfo_symlink(tmp: &Path, name: &str, version: &str) -> PathBuf {
        let destdir = tmp.join(format!("destdir-sym-{name}-{version}"));
        fs::create_dir_all(destdir.join("share/terminfo")).unwrap();
        fs::write(destdir.join("share/terminfo/a"), b"a entry\n").unwrap();
        fs::write(destdir.join("share/terminfo/b"), b"b entry\n").unwrap();
        fs::create_dir_all(destdir.join("lib")).unwrap();
        symlink("../share/terminfo", destdir.join("lib/terminfo")).unwrap();

        let meta = Metadata {
            package: PackageSection {
                name: Some(name.to_string()),
                version: Some(version.to_string()),
                license: Some("MIT".to_string()),
                description: Some("terminfo-symlink test".to_string()),
                arch: Some("x86_64".to_string()),
                replaces: vec![],
                conflicts: vec![],
            },
            depends: DependsSection::default(),
            hooks: HooksSection::default(),
            files: FilesSection::default(),
            signature: None,
        };
        let meta_toml = meta.to_string().unwrap();
        let out = tmp.join(format!("{name}-{version}-x86_64.jpkg"));
        archive::create(&out, &meta_toml, &destdir).unwrap();
        out
    }

    /// Build a .jpkg with a single file at a custom path.  Used for the
    /// "old file gone in new manifest" test (v1 has lib/extra, v2 doesn't).
    pub fn build_jpkg_with_extra_file(
        tmp: &Path,
        name: &str,
        version: &str,
        extra_rel: &str,
    ) -> PathBuf {
        let destdir = tmp.join(format!("destdir-extra-{name}-{version}"));
        fs::create_dir_all(destdir.join("bin")).unwrap();
        fs::write(destdir.join("bin/foo"), b"foo content\n").unwrap();
        if let Some(p) = std::path::Path::new(extra_rel).parent() {
            fs::create_dir_all(destdir.join(p)).unwrap();
        }
        fs::write(destdir.join(extra_rel), b"extra content\n").unwrap();

        let meta = Metadata {
            package: PackageSection {
                name: Some(name.to_string()),
                version: Some(version.to_string()),
                license: Some("MIT".to_string()),
                description: Some("extra-file test".to_string()),
                arch: Some("x86_64".to_string()),
                replaces: vec![],
                conflicts: vec![],
            },
            depends: DependsSection::default(),
            hooks: HooksSection::default(),
            files: FilesSection::default(),
            signature: None,
        };
        let meta_toml = meta.to_string().unwrap();
        let out = tmp.join(format!("{name}-{version}-x86_64.jpkg"));
        archive::create(&out, &meta_toml, &destdir).unwrap();
        out
    }

    // ── 1. build_manifest ─────────────────────────────────────────────────────

    #[test]
    fn test_build_manifest_walks_tree() {
        let tmp = TempDir::new().unwrap();
        let tree = tmp.path().join("tree");
        fs::create_dir_all(tree.join("bin")).unwrap();
        fs::create_dir_all(tree.join("lib")).unwrap();
        fs::write(tree.join("bin/foo"), b"hello").unwrap();
        fs::write(tree.join("lib/bar"), b"world").unwrap();
        symlink("bar", tree.join("lib/baz")).unwrap();

        let entries = build_manifest(&tree).unwrap();

        let paths: Vec<&str> = entries.iter().map(|e| e.path.as_str()).collect();
        assert!(paths.contains(&"bin"), "dir bin should appear");
        assert!(paths.contains(&"bin/foo"), "bin/foo should appear");
        assert!(paths.contains(&"lib/bar"), "lib/bar should appear");
        assert!(paths.contains(&"lib/baz"), "lib/baz symlink should appear");

        let baz = entries.iter().find(|e| e.path == "lib/baz").unwrap();
        assert_eq!(baz.symlink_target.as_deref(), Some("bar"));
        assert!(
            baz.sha256.is_empty(),
            "symlink sha256 should be empty in FileEntry"
        );
    }

    // ── 2. flatten_merged_usr ─────────────────────────────────────────────────

    #[test]
    fn test_flatten_merged_usr_moves_usr() {
        let tmp = TempDir::new().unwrap();
        let destdir = tmp.path().join("d");
        fs::create_dir_all(destdir.join("usr/bin")).unwrap();
        fs::write(destdir.join("usr/bin/hello"), b"hello").unwrap();

        flatten_merged_usr(&destdir).unwrap();

        assert!(
            destdir.join("bin/hello").exists(),
            "bin/hello should exist after flatten"
        );
        assert!(!destdir.join("usr").exists(), "usr/ should be gone");
    }

    #[test]
    fn test_flatten_merged_usr_moves_lib64() {
        let tmp = TempDir::new().unwrap();
        let destdir = tmp.path().join("d");
        fs::create_dir_all(destdir.join("lib64")).unwrap();
        fs::create_dir_all(destdir.join("lib")).unwrap();
        fs::write(destdir.join("lib64/ld.so"), b"elf stub").unwrap();

        flatten_merged_usr(&destdir).unwrap();

        assert!(
            destdir.join("lib/ld.so").exists(),
            "lib/ld.so should exist after flatten"
        );
        assert!(!destdir.join("lib64").exists(), "lib64/ should be gone");
    }

    #[test]
    fn test_flatten_merged_usr_symlink_usr_left_alone() {
        // If usr/ is a symlink (already merged), do nothing.
        let tmp = TempDir::new().unwrap();
        let destdir = tmp.path().join("d");
        fs::create_dir_all(&destdir).unwrap();
        symlink(".", destdir.join("usr")).unwrap();

        // Should not error, and the symlink should still be there.
        flatten_merged_usr(&destdir).unwrap();
        assert!(destdir
            .join("usr")
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_symlink());
    }

    // ── 3. extract_and_register ───────────────────────────────────────────────

    #[test]
    fn test_extract_and_register_basic() {
        let tmp = TempDir::new().unwrap();
        let rootfs = tmp.path().join("rootfs");
        fs::create_dir_all(&rootfs).unwrap();

        let jpkg_path = build_test_jpkg(tmp.path(), "mypkg", "1.0.0");
        let archive = JpkgArchive::open(&jpkg_path).unwrap();

        let db = InstalledDb::open(&rootfs).unwrap();
        let _lock = db.lock().unwrap();

        let _pkg = extract_and_register(&archive, &rootfs, &db).unwrap();

        // Verify on-disk.
        assert!(
            rootfs.join("bin/foo").exists(),
            "bin/foo should be installed"
        );
        assert!(
            rootfs.join("lib/bar").exists(),
            "lib/bar should be installed"
        );

        // Verify DB record.
        let got = db.get("mypkg").unwrap().expect("mypkg should be in db");
        assert_eq!(got.metadata.package.name.as_deref(), Some("mypkg"));
        assert!(!got.files.is_empty(), "files manifest should be non-empty");
    }

    // ── 4. extract_and_register + replaces ────────────────────────────────────

    #[test]
    fn test_extract_and_register_replaces_transfers_ownership() {
        let tmp = TempDir::new().unwrap();
        let rootfs = tmp.path().join("rootfs");
        fs::create_dir_all(&rootfs).unwrap();

        let db = InstalledDb::open(&rootfs).unwrap();
        let _lock = db.lock().unwrap();

        // Install pkg A — it owns bin/sh.
        let a_jpkg = build_jpkg_with_replaces(tmp.path(), "pkgA", "1.0.0", vec![]);
        let a_arc = JpkgArchive::open(&a_jpkg).unwrap();
        extract_and_register(&a_arc, &rootfs, &db).unwrap();

        let a_before = db.get("pkgA").unwrap().unwrap();
        assert!(
            a_before.files.iter().any(|e| e.path == "bin/sh"),
            "A should own bin/sh"
        );

        // Install pkg B — it replaces A and installs its own bin/sh.
        let b_jpkg =
            build_jpkg_with_replaces(tmp.path(), "pkgB", "1.0.0", vec!["pkgA".to_string()]);
        let b_arc = JpkgArchive::open(&b_jpkg).unwrap();
        extract_and_register(&b_arc, &rootfs, &db).unwrap();

        // A's manifest should no longer list bin/sh.
        let a_after = db.get("pkgA").unwrap().unwrap();
        assert!(
            !a_after.files.iter().any(|e| e.path == "bin/sh"),
            "A should not own bin/sh after B replaces it"
        );

        // B's manifest should list bin/sh.
        let b = db.get("pkgB").unwrap().unwrap();
        assert!(
            b.files.iter().any(|e| e.path == "bin/sh"),
            "B should own bin/sh"
        );
    }

    // ── 5. run_hook (non-root / host path) ────────────────────────────────────

    #[test]
    fn test_run_hook_empty_succeeds() {
        let tmp = TempDir::new().unwrap();
        let status = run_hook_with(tmp.path(), "", HookPlan::HostForRoot).unwrap();
        assert!(status.success());
    }

    #[test]
    fn test_run_hook_creates_marker_file() {
        let tmp = TempDir::new().unwrap();
        let marker = tmp.path().join("marker");
        // Hook uses JPKG_ROOT to place the marker inside our temp rootfs.
        let hook = format!("touch \"$JPKG_ROOT/marker\"",);
        let status = run_hook_with(tmp.path(), &hook, HookPlan::HostForRoot).unwrap();
        assert!(status.success(), "hook should exit 0");
        assert!(marker.exists(), "hook should have created the marker file");
    }

    #[test]
    fn test_run_hook_nonzero_exit_preserved() {
        let tmp = TempDir::new().unwrap();
        let status = run_hook_with(tmp.path(), "exit 42", HookPlan::HostForRoot).unwrap();
        assert!(!status.success());
        // status.code() returns the exit code from the shell.
        // In the non-root host path we get it directly.
        assert_eq!(status.code().unwrap_or(-1), 42);
    }

    // ── 6. Upgrade-clean: the user's exact ncurses bug ────────────────────────
    //
    // ncurses-6.5-r3 ships /lib/terminfo as a populated DIRECTORY (with
    // terminfo entries inside it).  ncurses-6.5-r4 wants to make it a
    // SYMLINK to ../share/terminfo.  Before 2.2.3, install_files'
    // `fs::remove_dir` silently failed with ENOTEMPTY and the subsequent
    // symlink call returned EEXIST.  Now we read the old manifest, verify
    // every file under /lib/terminfo is owned by ncurses, and remove_dir_all
    // it before extracting v2.

    #[test]
    fn upgrade_replacing_populated_dir_with_symlink_succeeds() {
        let tmp = TempDir::new().unwrap();
        let rootfs = tmp.path().join("rootfs");
        fs::create_dir_all(&rootfs).unwrap();

        let db = InstalledDb::open(&rootfs).unwrap();
        let _lock = db.lock().unwrap();

        // v1: lib/terminfo as a populated directory.
        let v1 = build_jpkg_with_populated_terminfo_dir(tmp.path(), "ncurses", "6.5-r3");
        let arc_v1 = JpkgArchive::open(&v1).unwrap();
        extract_and_register(&arc_v1, &rootfs, &db).unwrap();

        // Sanity: dir + entries are there.
        let lib_terminfo = rootfs.join("lib/terminfo");
        assert!(
            lib_terminfo.is_dir(),
            "v1 should install lib/terminfo as a directory"
        );
        assert!(
            lib_terminfo.join("a").exists(),
            "v1 should install lib/terminfo/a"
        );
        assert!(
            lib_terminfo.join("b").exists(),
            "v1 should install lib/terminfo/b"
        );

        // v2: lib/terminfo as a symlink to ../share/terminfo.
        let v2 = build_jpkg_with_terminfo_symlink(tmp.path(), "ncurses", "6.5-r4");
        let arc_v2 = JpkgArchive::open(&v2).unwrap();
        extract_and_register(&arc_v2, &rootfs, &db).expect("v2 upgrade should succeed");

        // /lib/terminfo must now be a symlink.
        let md = lib_terminfo.symlink_metadata().unwrap();
        assert!(
            md.file_type().is_symlink(),
            "lib/terminfo should be a symlink after upgrade, got {:?}",
            md.file_type()
        );
        let target = fs::read_link(&lib_terminfo).unwrap();
        assert_eq!(
            target.to_string_lossy(),
            "../share/terminfo",
            "lib/terminfo should point to ../share/terminfo"
        );

        // DB should reflect v2.
        let after = db.get("ncurses").unwrap().unwrap();
        assert_eq!(after.metadata.package.version.as_deref(), Some("6.5-r4"));
    }

    // ── 7. Upgrade-clean: old files not in new manifest get removed ───────────

    #[test]
    fn upgrade_drops_old_files_not_in_new_manifest() {
        let tmp = TempDir::new().unwrap();
        let rootfs = tmp.path().join("rootfs");
        fs::create_dir_all(&rootfs).unwrap();

        let db = InstalledDb::open(&rootfs).unwrap();
        let _lock = db.lock().unwrap();

        // v1: bin/foo + share/dropme.
        let v1 = build_jpkg_with_extra_file(tmp.path(), "droptest", "1.0.0", "share/dropme");
        let arc_v1 = JpkgArchive::open(&v1).unwrap();
        extract_and_register(&arc_v1, &rootfs, &db).unwrap();

        assert!(
            rootfs.join("share/dropme").exists(),
            "v1 should install share/dropme"
        );
        assert!(rootfs.join("bin/foo").exists(), "v1 should install bin/foo");

        // v2: bin/foo + lib/bar (build_test_jpkg's layout, no share/dropme).
        let v2 = build_test_jpkg(tmp.path(), "droptest", "2.0.0");
        let arc_v2 = JpkgArchive::open(&v2).unwrap();
        extract_and_register(&arc_v2, &rootfs, &db).unwrap();

        // share/dropme should be gone.
        assert!(
            !rootfs.join("share/dropme").exists(),
            "share/dropme should be removed during upgrade (not in v2's manifest)"
        );
        // bin/foo should still be there (in both manifests).
        assert!(
            rootfs.join("bin/foo").exists(),
            "bin/foo should survive upgrade"
        );
        // lib/bar (new in v2) should appear.
        assert!(
            rootfs.join("lib/bar").exists(),
            "lib/bar should be installed by v2"
        );

        // DB reflects v2.
        let after = db.get("droptest").unwrap().unwrap();
        assert_eq!(after.metadata.package.version.as_deref(), Some("2.0.0"));
        assert!(
            !after.files.iter().any(|e| e.path == "share/dropme"),
            "share/dropme should not be in v2's manifest"
        );
    }

    // ── 8. Upgrade-clean: foreign file in dir to be replaced by symlink ───────

    #[test]
    fn upgrade_refuses_to_blast_foreign_files_in_dir_being_replaced_by_symlink() {
        let tmp = TempDir::new().unwrap();
        let rootfs = tmp.path().join("rootfs");
        fs::create_dir_all(&rootfs).unwrap();

        let db = InstalledDb::open(&rootfs).unwrap();
        let _lock = db.lock().unwrap();

        // v1: populated lib/terminfo directory owned by ncurses.
        let v1 = build_jpkg_with_populated_terminfo_dir(tmp.path(), "ncurses", "6.5-r3");
        let arc_v1 = JpkgArchive::open(&v1).unwrap();
        extract_and_register(&arc_v1, &rootfs, &db).unwrap();

        // User drops a foreign file into lib/terminfo by hand.
        let foreign = rootfs.join("lib/terminfo/user-dropped-file");
        fs::write(&foreign, b"user data\n").unwrap();

        // v2 wants lib/terminfo as a symlink — should error out cleanly.
        let v2 = build_jpkg_with_terminfo_symlink(tmp.path(), "ncurses", "6.5-r4");
        let arc_v2 = JpkgArchive::open(&v2).unwrap();
        let err = extract_and_register(&arc_v2, &rootfs, &db)
            .expect_err("upgrade should fail when foreign files are present in dir being replaced");

        // Error must name the foreign file.
        let msg = err.to_string();
        assert!(
            msg.contains("user-dropped-file"),
            "error should mention the foreign file path, got: {msg}"
        );
        assert!(
            msg.contains("ncurses-6.5-r4"),
            "error should mention the new package version, got: {msg}"
        );
        assert!(
            matches!(err, InstallError::UpgradeForeignFiles { .. }),
            "error variant should be UpgradeForeignFiles, got: {err:?}"
        );

        // DB unchanged: still pinned at v1.
        let still = db.get("ncurses").unwrap().unwrap();
        assert_eq!(still.metadata.package.version.as_deref(), Some("6.5-r3"));

        // The foreign file must still be on disk — we refused to blast it.
        assert!(
            foreign.exists(),
            "foreign file should not have been touched"
        );
    }

    // ── 9. Path-aware error wrapping: io::Error now carries the path ──────────

    #[test]
    fn install_error_message_includes_path() {
        // Construct an install_files scenario that fails: pre-place an empty
        // directory at a path the staged tree wants to make a symlink to,
        // but ALSO drop a foreign file inside.  install_files only does a
        // plain remove_dir (not remove_dir_all), so the rmdir silently fails
        // on ENOTEMPTY and the subsequent symlink call returns EEXIST — the
        // ncurses bug reproduction at the install_files layer.  The wrapper
        // must convert that into an InstallError::FileOp carrying the path.
        let tmp = TempDir::new().unwrap();
        let stage = tmp.path().join("stage");
        let rootfs = tmp.path().join("rootfs");
        fs::create_dir_all(stage.join("lib")).unwrap();
        fs::create_dir_all(&rootfs).unwrap();
        // Staged: lib/symlink -> ../share/target  (the new package's intent).
        symlink("../share/target", stage.join("lib/symlink")).unwrap();

        // Pre-place a populated directory at the dest path so install_files'
        // bare remove_dir fails ENOTEMPTY and the symlink call hits EEXIST.
        let collision = rootfs.join("lib/symlink");
        fs::create_dir_all(&collision).unwrap();
        fs::write(collision.join("squatter"), b"x").unwrap();

        let err = install_files(&stage, &rootfs, Pass::Rest)
            .expect_err("install_files should fail when target dir is populated");

        match &err {
            InstallError::FileOp { path, op, source } => {
                assert_eq!(
                    path, &collision,
                    "FileOp.path should be the colliding dest path"
                );
                assert!(
                    op == &"create symlink" || op == &"create directory",
                    "op should describe the failing operation, got {op:?}"
                );
                // The underlying error should be EEXIST-like.
                let _ = source; // any io::Error is fine
            }
            other => panic!("expected FileOp, got {other:?}"),
        }
        let msg = err.to_string();
        assert!(
            msg.contains(&*collision.to_string_lossy()),
            "error message should include the conflicting path, got: {msg}"
        );
    }

    #[test]
    fn install_stage_parent_defaults_to_root_var_tmp() {
        let parent = choose_install_stage_parent(Path::new("/"), None, false, false);
        assert_eq!(parent.as_deref(), Some(Path::new("/var/tmp")));
    }

    #[test]
    fn install_stage_parent_tracks_alternate_root() {
        let parent = choose_install_stage_parent(Path::new("/alt-root"), None, false, false);
        assert_eq!(parent.as_deref(), Some(Path::new("/alt-root/var/tmp")));
    }

    #[test]
    fn install_stage_parent_respects_explicit_override() {
        let parent = choose_install_stage_parent(
            Path::new("/"),
            Some(PathBuf::from("/scratch/jpkg")),
            false,
            true,
        );
        assert_eq!(parent.as_deref(), Some(Path::new("/scratch/jpkg")));
    }

    #[test]
    fn install_stage_parent_defers_to_standard_temp_env() {
        let parent = choose_install_stage_parent(Path::new("/"), None, true, false);
        assert!(parent.is_none());
    }

    #[test]
    fn install_stage_parent_ignores_temp_env_for_root() {
        // uid 0 with TMPDIR set (sudo -E): the stage stays in the root's
        // own var/tmp unless JPKG_STAGE_DIR names another place.
        let parent = choose_install_stage_parent(Path::new("/"), None, true, true);
        assert_eq!(parent.as_deref(), Some(Path::new("/var/tmp")));
        let parent = choose_install_stage_parent(Path::new("/alt-root"), None, true, true);
        assert_eq!(parent.as_deref(), Some(Path::new("/alt-root/var/tmp")));
        let parent = choose_install_stage_parent(Path::new("/"), Some(PathBuf::from("/scratch")), true, true);
        assert_eq!(parent.as_deref(), Some(Path::new("/scratch")));
    }

    // ── 10. Reinstall with identical manifest is a no-op for upgrade-clean ────

    #[test]
    fn upgrade_clean_reinstall_same_version_is_safe() {
        // Regression guard: `jpkg install --force ncurses` of the SAME
        // version should still work; upgrade-clean must not delete files
        // that are in both manifests.
        let tmp = TempDir::new().unwrap();
        let rootfs = tmp.path().join("rootfs");
        fs::create_dir_all(&rootfs).unwrap();

        let db = InstalledDb::open(&rootfs).unwrap();
        let _lock = db.lock().unwrap();

        let v1 = build_test_jpkg(tmp.path(), "samepkg", "1.0.0");
        let arc1 = JpkgArchive::open(&v1).unwrap();
        extract_and_register(&arc1, &rootfs, &db).unwrap();

        // Reinstall the EXACT same jpkg (simulates --force --reinstall).
        let arc2 = JpkgArchive::open(&v1).unwrap();
        extract_and_register(&arc2, &rootfs, &db).expect("reinstall should succeed");

        assert!(
            rootfs.join("bin/foo").exists(),
            "bin/foo should still exist"
        );
        assert!(
            rootfs.join("lib/bar").exists(),
            "lib/bar should still exist"
        );
    }

    // ── 11. 2.2.10: modes, cross-package ownership, legacy manifests ─────────

    /// One entry of a synthetic package tree.
    #[derive(Clone, Copy)]
    pub(crate) enum Node<'a> {
        File(&'a [u8], u32),
        Link(&'a str),
        Dir(u32),
    }

    /// Build a .jpkg whose payload is exactly `nodes` (parents are created
    /// 0755 as needed; listed directories get the given mode).
    pub(crate) fn build_jpkg_tree(
        tmp: &Path,
        name: &str,
        version: &str,
        replaces: &[&str],
        nodes: &[(&str, Node<'_>)],
    ) -> PathBuf {
        let destdir = tmp.join(format!("tree-{name}-{version}"));
        fs::create_dir_all(&destdir).unwrap();
        for (path, node) in nodes {
            let p = destdir.join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            match node {
                Node::File(data, mode) => {
                    fs::write(&p, data).unwrap();
                    fs::set_permissions(&p, fs::Permissions::from_mode(*mode)).unwrap();
                }
                Node::Link(target) => symlink(target, &p).unwrap(),
                Node::Dir(mode) => {
                    fs::create_dir_all(&p).unwrap();
                    fs::set_permissions(&p, fs::Permissions::from_mode(*mode)).unwrap();
                }
            }
        }
        let meta = make_metadata_with_replaces(
            name,
            version,
            replaces.iter().map(|r| r.to_string()).collect(),
        );
        let out = tmp.join(format!("{name}-{version}-x86_64.jpkg"));
        archive::create(&out, &meta.to_string().unwrap(), &destdir).unwrap();
        out
    }

    fn install(rootfs: &Path, db: &InstalledDb, jpkg: &Path) -> InstalledPkg {
        let arc = JpkgArchive::open(jpkg).unwrap();
        extract_and_register(&arc, rootfs, db).unwrap()
    }

    fn mode_of(p: &Path) -> u32 {
        p.symlink_metadata().unwrap().permissions().mode() & 0o7777
    }

    fn manifest_has(db: &InstalledDb, pkg: &str, path: &str) -> bool {
        db.get(pkg)
            .unwrap()
            .unwrap()
            .files
            .iter()
            .any(|e| e.path == path)
    }

    #[test]
    fn install_preserves_setuid_setgid_modes_on_disk_and_in_manifest() {
        let tmp = TempDir::new().unwrap();
        let rootfs = tmp.path().join("rootfs");
        fs::create_dir_all(&rootfs).unwrap();
        let db = InstalledDb::open(&rootfs).unwrap();
        let _lock = db.lock().unwrap();

        let pkg = build_jpkg_tree(
            tmp.path(),
            "suidpkg",
            "1.0.0",
            &[],
            &[
                ("bin/sudo", Node::File(b"sudo stub", 0o4755)),
                ("bin/wall", Node::File(b"wall stub", 0o2755)),
                ("bin/plain", Node::File(b"plain", 0o755)),
            ],
        );
        let got = install(&rootfs, &db, &pkg);

        assert_eq!(mode_of(&rootfs.join("bin/sudo")), 0o4755);
        assert_eq!(mode_of(&rootfs.join("bin/wall")), 0o2755);
        assert_eq!(mode_of(&rootfs.join("bin/plain")), 0o755);
        let m = |p: &str| got.files.iter().find(|e| e.path == p).unwrap().mode & 0o7777;
        assert_eq!(m("bin/sudo"), 0o4755, "manifest must record the setuid bit");
        assert_eq!(m("bin/wall"), 0o2755);

        // Reinstall over the existing file keeps the bits too.
        install(&rootfs, &db, &pkg);
        assert_eq!(mode_of(&rootfs.join("bin/sudo")), 0o4755);
    }

    #[test]
    fn install_never_remodes_existing_directories() {
        let tmp = TempDir::new().unwrap();
        let rootfs = tmp.path().join("rootfs");
        fs::create_dir_all(rootfs.join("tmp")).unwrap();
        fs::create_dir_all(rootfs.join("root")).unwrap();
        fs::set_permissions(rootfs.join("tmp"), fs::Permissions::from_mode(0o1777)).unwrap();
        fs::set_permissions(rootfs.join("root"), fs::Permissions::from_mode(0o700)).unwrap();
        let db = InstalledDb::open(&rootfs).unwrap();
        let _lock = db.lock().unwrap();

        // Ships tmp/ and root/ at 0755, like zig and rust do.
        let pkg = build_jpkg_tree(
            tmp.path(),
            "dirpkg",
            "1.0.0",
            &[],
            &[
                ("tmp", Node::Dir(0o755)),
                ("tmp/junk", Node::Dir(0o755)),
                ("root", Node::Dir(0o755)),
                ("root/.cargo/config.toml", Node::File(b"x", 0o644)),
                ("var/spool/mail", Node::Dir(0o1777)),
                ("etc/secret", Node::Dir(0o700)),
            ],
        );
        install(&rootfs, &db, &pkg);

        assert_eq!(mode_of(&rootfs.join("tmp")), 0o1777, "/tmp must stay 1777");
        assert_eq!(mode_of(&rootfs.join("root")), 0o700, "/root must stay 0700");
        // Directories this install created get the packaged mode.
        assert_eq!(mode_of(&rootfs.join("tmp/junk")), 0o755);
        assert_eq!(mode_of(&rootfs.join("var/spool/mail")), 0o1777);
        assert_eq!(mode_of(&rootfs.join("etc/secret")), 0o700);
    }

    #[test]
    fn plan_claims_classifies_yield_conflict_and_takeover() {
        let tmp = TempDir::new().unwrap();
        let db = InstalledDb::open(tmp.path()).unwrap();
        let entry = |p: &str| FileEntry {
            path: p.to_string(),
            sha256: "a".repeat(64),
            size: 0,
            mode: 0o100755,
            symlink_target: None,
            is_dir: false,
        };
        let add = |name: &str, replaces: &[&str], paths: &[&str]| {
            db.insert(&InstalledPkg {
                metadata: make_metadata_with_replaces(
                    name,
                    "1",
                    replaces.iter().map(|r| r.to_string()).collect(),
                ),
                files: paths.iter().map(|p| entry(p)).collect(),
            })
            .unwrap();
        };
        add("uutils", &["toybox"], &["bin/sort"]);
        add("openrc", &[], &["bin/rc"]);
        add("oldbox", &[], &["bin/old"]);

        let ours = vec![
            entry("bin/sort"),
            entry("bin/rc"),
            entry("bin/old"),
            entry("bin/mine"),
        ];
        let others = db.path_owners(None, Some("toybox")).unwrap();
        let plan = plan_claims("toybox", &["oldbox".to_string()], &ours, &others);
        assert_eq!(
            plan,
            ClaimPlan {
                yield_to: vec![("bin/sort".into(), "uutils".into())],
                conflicts: vec![("bin/rc".into(), "openrc".into())],
            }
        );
    }

    /// The tormenta bug: installing toybox after uutils/bsdtar/jonerix-util
    /// (all `replaces = ["toybox"]`) laid toybox's links over theirs.
    #[test]
    fn installing_replaced_package_does_not_clobber_replacers() {
        let tmp = TempDir::new().unwrap();
        let rootfs = tmp.path().join("rootfs");
        fs::create_dir_all(&rootfs).unwrap();
        let db = InstalledDb::open(&rootfs).unwrap();
        let _lock = db.lock().unwrap();

        let toybox_nodes = [
            ("bin/toybox", Node::File(b"toybox", 0o755)),
            ("bin/sort", Node::Link("toybox")),
            ("bin/tar", Node::Link("toybox")),
            ("bin/hwclock", Node::Link("toybox")),
            ("bin/ping", Node::Link("toybox")),
        ];
        let tb1 = build_jpkg_tree(tmp.path(), "toybox", "0.8.11-r14", &[], &toybox_nodes);
        install(&rootfs, &db, &tb1);

        let uu = build_jpkg_tree(
            tmp.path(),
            "uutils",
            "0.7.0-r2",
            &["toybox"],
            &[
                ("bin/uutils", Node::File(b"uutils", 0o755)),
                ("bin/sort", Node::Link("uutils")),
            ],
        );
        install(&rootfs, &db, &uu);
        let bt = build_jpkg_tree(
            tmp.path(),
            "bsdtar",
            "3.8",
            &["toybox"],
            &[
                ("bin/bsdtar", Node::File(b"bsdtar", 0o755)),
                ("bin/tar", Node::Link("bsdtar")),
            ],
        );
        install(&rootfs, &db, &bt);
        let ju = build_jpkg_tree(
            tmp.path(),
            "jonerix-util",
            "0.1.1",
            &["toybox"],
            &[("bin/hwclock", Node::File(b"real hwclock", 0o755))],
        );
        install(&rootfs, &db, &ju);
        assert!(
            !manifest_has(&db, "toybox", "bin/sort"),
            "replaces took it over"
        );

        // Reinstall and upgrade toybox: nothing of the replacers may move.
        install(&rootfs, &db, &tb1);
        let tb2 = build_jpkg_tree(tmp.path(), "toybox", "0.8.11-r15", &[], &toybox_nodes);
        install(&rootfs, &db, &tb2);

        assert_eq!(
            fs::read_link(rootfs.join("bin/sort")).unwrap(),
            Path::new("uutils")
        );
        assert_eq!(
            fs::read_link(rootfs.join("bin/tar")).unwrap(),
            Path::new("bsdtar")
        );
        assert_eq!(
            fs::read(rootfs.join("bin/hwclock")).unwrap(),
            b"real hwclock"
        );
        assert_eq!(
            fs::read_link(rootfs.join("bin/ping")).unwrap(),
            Path::new("toybox")
        );
        for p in ["bin/sort", "bin/tar", "bin/hwclock"] {
            assert!(
                !manifest_has(&db, "toybox", p),
                "toybox must not re-claim {p}"
            );
        }
        assert!(manifest_has(&db, "toybox", "bin/ping"));
        assert!(manifest_has(&db, "uutils", "bin/sort"));
        assert!(manifest_has(&db, "bsdtar", "bin/tar"));
        assert!(manifest_has(&db, "jonerix-util", "bin/hwclock"));
    }

    /// A host where the replaced package's manifest still claims the shared
    /// path (it was installed last under jpkg <= 2.2.9).  Upgrading it must
    /// neither overwrite nor delete the replacer's file.
    #[test]
    fn upgrade_clean_keeps_paths_owned_by_other_packages() {
        let tmp = TempDir::new().unwrap();
        let rootfs = tmp.path().join("rootfs");
        fs::create_dir_all(rootfs.join("bin")).unwrap();
        let db = InstalledDb::open(&rootfs).unwrap();
        let _lock = db.lock().unwrap();

        // jonerix-util owns bin/hwclock and replaces toybox …
        let ju = build_jpkg_tree(
            tmp.path(),
            "jonerix-util",
            "0.1.1",
            &["toybox"],
            &[("bin/hwclock", Node::File(b"real hwclock", 0o755))],
        );
        install(&rootfs, &db, &ju);
        // … but toybox's old record also lists it (both-claim state).
        let link = |p: &str| FileEntry {
            path: p.to_string(),
            sha256: String::new(),
            size: 0,
            mode: 0o120777,
            symlink_target: Some("toybox".to_string()),
            is_dir: false,
        };
        db.insert(&InstalledPkg {
            metadata: make_metadata("toybox", "0.8.11-r12"),
            files: vec![link("bin/hwclock"), link("bin/ping")],
        })
        .unwrap();
        // … and openrc/fixups share an init script with no replaces at all.
        let rc = build_jpkg_tree(
            tmp.path(),
            "openrc",
            "0.54-r7",
            &[],
            &[("etc/init.d/hwclock", Node::File(b"stock", 0o755))],
        );
        install(&rootfs, &db, &rc);
        let fx = build_jpkg_tree(
            tmp.path(),
            "fixups",
            "1.6.32",
            &[],
            &[
                ("etc/init.d/hwclock", Node::File(b"pi5", 0o755)),
                ("bin/pi5", Node::File(b"x", 0o755)),
            ],
        );
        install(&rootfs, &db, &fx);

        // toybox r15 no longer ships hwclock at all; fixups 1.6.33 drops its copy.
        let tb = build_jpkg_tree(
            tmp.path(),
            "toybox",
            "0.8.11-r15",
            &[],
            &[
                ("bin/toybox", Node::File(b"toybox", 0o755)),
                ("bin/ping", Node::Link("toybox")),
            ],
        );
        install(&rootfs, &db, &tb);
        let fx2 = build_jpkg_tree(
            tmp.path(),
            "fixups",
            "1.6.33",
            &[],
            &[("bin/pi5", Node::File(b"x", 0o755))],
        );
        install(&rootfs, &db, &fx2);

        assert_eq!(
            fs::read(rootfs.join("bin/hwclock")).unwrap(),
            b"real hwclock"
        );
        assert!(
            rootfs.join("etc/init.d/hwclock").exists(),
            "openrc still owns etc/init.d/hwclock"
        );
        assert!(!manifest_has(&db, "toybox", "bin/hwclock"));
    }

    /// C jpkg 1.1.5 manifests store absolute paths.  Under an alternate root,
    /// `rootfs.join("/share/dropme")` used to resolve to the HOST path, so
    /// upgrade-clean missed the file in the target root.
    #[test]
    fn upgrade_clean_of_legacy_manifest_stays_inside_alternate_root() {
        let tmp = TempDir::new().unwrap();
        let rootfs = tmp.path().join("rootfs");
        fs::create_dir_all(rootfs.join("share")).unwrap();
        fs::create_dir_all(rootfs.join("bin")).unwrap();
        fs::write(rootfs.join("share/dropme"), b"old").unwrap();
        fs::write(rootfs.join("bin/foo"), b"old").unwrap();
        let pkg_dir = rootfs.join("var/db/jpkg/installed/droptest");
        fs::create_dir_all(&pkg_dir).unwrap();
        fs::write(
            pkg_dir.join("metadata.toml"),
            "[package]\nname = \"droptest\"\nversion = \"1.0.0\"\nlicense = \"MIT\"\n",
        )
        .unwrap();
        let sha = "ab".repeat(32);
        fs::write(
            pkg_dir.join("files"),
            format!("{sha} 000644 /share/dropme\n{sha} 000755 /bin/foo\n"),
        )
        .unwrap();

        let db = InstalledDb::open(&rootfs).unwrap();
        let _lock = db.lock().unwrap();
        assert!(
            !fs::read_to_string(pkg_dir.join("files"))
                .unwrap()
                .contains(" /"),
            "taking the lock migrates the legacy manifest"
        );
        let v2 = build_test_jpkg(tmp.path(), "droptest", "2.0.0");
        install(&rootfs, &db, &v2);

        assert!(
            !rootfs.join("share/dropme").exists(),
            "stale legacy path must be removed inside the target root"
        );
        assert_eq!(fs::read(rootfs.join("bin/foo")).unwrap(), b"foo content\n");
    }

    // ── 2.2.11 config files ──────────────────────────────────────────────────

    fn conf_pkg(tmp: &Path, version: &str, nodes: &[(&str, Node<'_>)]) -> PathBuf {
        build_jpkg_tree(tmp, "confpkg", version, &[], nodes)
    }

    fn fresh_root(tmp: &TempDir) -> (PathBuf, InstalledDb) {
        let rootfs = tmp.path().join("rootfs");
        fs::create_dir_all(&rootfs).unwrap();
        let db = InstalledDb::open(&rootfs).unwrap();
        (rootfs, db)
    }

    fn manifest_sha(db: &InstalledDb, pkg: &str, path: &str) -> String {
        db.get(pkg)
            .unwrap()
            .unwrap()
            .files
            .into_iter()
            .find(|e| e.path == path)
            .unwrap()
            .sha256
    }

    #[test]
    fn upgrade_replaces_unchanged_config() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "1", &[("etc/x.conf", Node::File(b"v1\n", 0o644))]));
        install(&rootfs, &db, &conf_pkg(tmp.path(), "2", &[("etc/x.conf", Node::File(b"v2\n", 0o644))]));
        assert_eq!(fs::read(rootfs.join("etc/x.conf")).unwrap(), b"v2\n");
        assert!(!rootfs.join("etc/x.conf.jpkg-new").exists());
    }

    #[test]
    fn upgrade_keeps_changed_config_and_writes_jpkg_new() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "1", &[("etc/x.conf", Node::File(b"v1\n", 0o644))]));
        fs::write(rootfs.join("etc/x.conf"), b"mine\n").unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "2", &[("etc/x.conf", Node::File(b"v2\n", 0o600))]));
        assert_eq!(fs::read(rootfs.join("etc/x.conf")).unwrap(), b"mine\n");
        assert_eq!(fs::read(rootfs.join("etc/x.conf.jpkg-new")).unwrap(), b"v2\n");
        assert_eq!(mode_of(&rootfs.join("etc/x.conf.jpkg-new")), 0o600);
        assert!(!manifest_has(&db, "confpkg", "etc/x.conf.jpkg-new"), ".jpkg-new is unowned");
        assert_eq!(
            manifest_sha(&db, "confpkg", "etc/x.conf"),
            crate::util::sha256_file(&rootfs.join("etc/x.conf.jpkg-new")).unwrap(),
            "manifest records the package's copy"
        );
    }

    #[test]
    fn reinstall_keeps_changed_config_without_jpkg_new() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        let v1 = conf_pkg(tmp.path(), "1", &[("etc/x.conf", Node::File(b"v1\n", 0o644))]);
        install(&rootfs, &db, &v1);
        fs::write(rootfs.join("etc/x.conf"), b"mine\n").unwrap();
        install(&rootfs, &db, &v1);
        assert_eq!(fs::read(rootfs.join("etc/x.conf")).unwrap(), b"mine\n");
        assert!(!rootfs.join("etc/x.conf.jpkg-new").exists());
    }

    #[test]
    fn upgrade_restores_deleted_config_and_keeps_admin_symlink() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        let n1 = [("etc/a.conf", Node::File(b"a1\n", 0o644)), ("etc/b.conf", Node::File(b"b1\n", 0o644))];
        install(&rootfs, &db, &conf_pkg(tmp.path(), "1", &n1));
        fs::remove_file(rootfs.join("etc/a.conf")).unwrap();
        fs::remove_file(rootfs.join("etc/b.conf")).unwrap();
        symlink("/data/b.conf", rootfs.join("etc/b.conf")).unwrap();
        let n2 = [("etc/a.conf", Node::File(b"a2\n", 0o644)), ("etc/b.conf", Node::File(b"b2\n", 0o644))];
        install(&rootfs, &db, &conf_pkg(tmp.path(), "2", &n2));
        assert_eq!(fs::read(rootfs.join("etc/a.conf")).unwrap(), b"a2\n");
        assert_eq!(fs::read_link(rootfs.join("etc/b.conf")).unwrap(), Path::new("/data/b.conf"));
        assert_eq!(fs::read(rootfs.join("etc/b.conf.jpkg-new")).unwrap(), b"b2\n");
    }

    #[test]
    fn upgrade_applies_package_mode_to_unchanged_config() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "1", &[("etc/x.conf", Node::File(b"same\n", 0o644))]));
        install(&rootfs, &db, &conf_pkg(tmp.path(), "2", &[("etc/x.conf", Node::File(b"same\n", 0o600))]));
        assert_eq!(mode_of(&rootfs.join("etc/x.conf")), 0o600);
    }

    /// dhcpcd r10 -> r11: the new version stops shipping /etc/dhcpcd.conf.
    #[test]
    fn upgrade_clean_keeps_changed_config_and_drops_unchanged_one() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        let n1 = [
            ("bin/d", Node::File(b"d\n", 0o755)),
            ("etc/edited.conf", Node::File(b"stock\n", 0o644)),
            ("etc/pristine.conf", Node::File(b"stock\n", 0o644)),
        ];
        install(&rootfs, &db, &conf_pkg(tmp.path(), "1", &n1));
        fs::write(rootfs.join("etc/edited.conf"), b"nohook resolv.conf\n").unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "2", &[("bin/d", Node::File(b"d\n", 0o755))]));
        assert_eq!(fs::read(rootfs.join("etc/edited.conf")).unwrap(), b"nohook resolv.conf\n");
        assert!(!manifest_has(&db, "confpkg", "etc/edited.conf"), "now the admin's");
        assert!(!rootfs.join("etc/pristine.conf").exists());
    }

    #[test]
    fn first_install_adopts_identical_and_keeps_different_preexisting_config() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        fs::create_dir_all(rootfs.join("etc")).unwrap();
        fs::write(rootfs.join("etc/same.conf"), b"pkg\n").unwrap();
        fs::write(rootfs.join("etc/mine.conf"), b"seeded and edited\n").unwrap();
        let n = [("etc/same.conf", Node::File(b"pkg\n", 0o644)), ("etc/mine.conf", Node::File(b"pkg\n", 0o644))];
        install(&rootfs, &db, &conf_pkg(tmp.path(), "1", &n));
        assert!(!rootfs.join("etc/same.conf.jpkg-new").exists());
        assert_eq!(fs::read(rootfs.join("etc/mine.conf")).unwrap(), b"seeded and edited\n");
        assert_eq!(fs::read(rootfs.join("etc/mine.conf.jpkg-new")).unwrap(), b"pkg\n");
    }

    #[test]
    fn takeover_replaces_previous_owners_unchanged_config() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        let a = build_jpkg_tree(tmp.path(), "olda", "1", &[], &[("etc/x.conf", Node::File(b"a\n", 0o644))]);
        install(&rootfs, &db, &a);
        let b = build_jpkg_tree(tmp.path(), "newb", "1", &["olda"], &[("etc/x.conf", Node::File(b"b\n", 0o644))]);
        install(&rootfs, &db, &b);
        assert_eq!(fs::read(rootfs.join("etc/x.conf")).unwrap(), b"b\n");
        assert!(!rootfs.join("etc/x.conf.jpkg-new").exists());
        assert!(!manifest_has(&db, "olda", "etc/x.conf"));
    }

    #[test]
    fn init_d_and_cron_d_files_are_always_replaced() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        let n1 = [("etc/init.d/svc", Node::File(b"v1\n", 0o755)), ("etc/cron.d/job", Node::File(b"v1\n", 0o644))];
        install(&rootfs, &db, &conf_pkg(tmp.path(), "1", &n1));
        fs::write(rootfs.join("etc/init.d/svc"), b"hacked\n").unwrap();
        fs::write(rootfs.join("etc/cron.d/job"), b"hacked\n").unwrap();
        let n2 = [("etc/init.d/svc", Node::File(b"v2\n", 0o755)), ("etc/cron.d/job", Node::File(b"v2\n", 0o644))];
        install(&rootfs, &db, &conf_pkg(tmp.path(), "2", &n2));
        assert_eq!(fs::read(rootfs.join("etc/init.d/svc")).unwrap(), b"v2\n");
        assert_eq!(fs::read(rootfs.join("etc/cron.d/job")).unwrap(), b"v2\n");
        assert!(!rootfs.join("etc/init.d/svc.jpkg-new").exists());
        assert!(!rootfs.join("etc/cron.d/job.jpkg-new").exists());
    }

    #[test]
    fn package_symlink_becoming_config_file_is_installed() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        let n1 = [("etc/x.conf", Node::Link("x.conf.default")), ("etc/x.conf.default", Node::File(b"d\n", 0o644))];
        install(&rootfs, &db, &conf_pkg(tmp.path(), "1", &n1));
        install(&rootfs, &db, &conf_pkg(tmp.path(), "2", &[("etc/x.conf", Node::File(b"v2\n", 0o644))]));
        let m = rootfs.join("etc/x.conf").symlink_metadata().unwrap();
        assert!(m.file_type().is_file(), "the package's own old link is pristine");
        assert_eq!(fs::read(rootfs.join("etc/x.conf")).unwrap(), b"v2\n");
        assert!(!rootfs.join("etc/x.conf.jpkg-new").exists());
    }

    #[test]
    fn stale_jpkg_new_is_removed_once_config_matches_package() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "1", &[("etc/x.conf", Node::File(b"v1\n", 0o644))]));
        fs::write(rootfs.join("etc/x.conf"), b"mine\n").unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "2", &[("etc/x.conf", Node::File(b"v2\n", 0o644))]));
        assert_eq!(fs::read(rootfs.join("etc/x.conf.jpkg-new")).unwrap(), b"v2\n");
        // The admin adopts the packaged version but leaves the .jpkg-new.
        fs::copy(rootfs.join("etc/x.conf.jpkg-new"), rootfs.join("etc/x.conf")).unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "3", &[("etc/x.conf", Node::File(b"v3\n", 0o644))]));
        assert_eq!(fs::read(rootfs.join("etc/x.conf")).unwrap(), b"v3\n");
        assert!(!rootfs.join("etc/x.conf.jpkg-new").exists(), "package content: removed");
    }

    #[test]
    fn stale_jpkg_new_holding_admin_edits_is_kept() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "1", &[("etc/x.conf", Node::File(b"v1\n", 0o644))]));
        fs::write(rootfs.join("etc/x.conf.jpkg-new"), b"the admin's draft\n").unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "2", &[("etc/x.conf", Node::File(b"v2\n", 0o644))]));
        assert_eq!(fs::read(rootfs.join("etc/x.conf.jpkg-new")).unwrap(), b"the admin's draft\n");
    }

    fn dir_then_link(tmp: &Path, version: &str, as_link: bool) -> PathBuf {
        if as_link {
            conf_pkg(tmp, version, &[
                ("share/foo.d/a.conf", Node::File(b"a\n", 0o644)),
                ("etc/foo.d", Node::Link("../share/foo.d")),
            ])
        } else {
            conf_pkg(tmp, version, &[("etc/foo.d", Node::Dir(0o755)), ("etc/foo.d/a.conf", Node::File(b"a\n", 0o644))])
        }
    }

    #[test]
    fn dir_to_symlink_refuses_when_owned_config_inside_is_changed() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &dir_then_link(tmp.path(), "1", false));
        fs::write(rootfs.join("etc/foo.d/a.conf"), b"mine\n").unwrap();
        let err = extract_and_register(&JpkgArchive::open(&dir_then_link(tmp.path(), "2", true)).unwrap(), &rootfs, &db)
            .expect_err("a changed config file must not be blasted with its directory");
        assert!(matches!(err, InstallError::UpgradeForeignFiles { .. }), "{err:?}");
        assert!(err.to_string().contains("a.conf"), "{err}");
        assert_eq!(fs::read(rootfs.join("etc/foo.d/a.conf")).unwrap(), b"mine\n");
        assert_eq!(db.get("confpkg").unwrap().unwrap().metadata.package.version.as_deref(), Some("1"));
    }

    #[test]
    fn dir_to_symlink_proceeds_when_owned_config_inside_is_unchanged() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &dir_then_link(tmp.path(), "1", false));
        install(&rootfs, &db, &dir_then_link(tmp.path(), "2", true));
        assert!(rootfs.join("etc/foo.d").symlink_metadata().unwrap().file_type().is_symlink());
    }

    /// Step 5c only edits staging, so when upgrade-clean refuses, the root
    /// holds no .jpkg-new and the admin's file is as it was.
    #[test]
    fn config_step_failure_leaves_root_untouched() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        let v1 = conf_pkg(tmp.path(), "1", &[
            ("etc/x.conf", Node::File(b"v1\n", 0o644)),
            ("etc/foo.d", Node::Dir(0o755)),
            ("etc/foo.d/a.conf", Node::File(b"a\n", 0o644)),
        ]);
        install(&rootfs, &db, &v1);
        fs::write(rootfs.join("etc/x.conf"), b"mine\n").unwrap();
        fs::write(rootfs.join("etc/foo.d/dropped-by-hand"), b"?\n").unwrap();
        let v2 = conf_pkg(tmp.path(), "2", &[
            ("etc/x.conf", Node::File(b"v2\n", 0o644)),
            ("share/foo.d/a.conf", Node::File(b"a\n", 0o644)),
            ("etc/foo.d", Node::Link("../share/foo.d")),
        ]);
        extract_and_register(&JpkgArchive::open(&v2).unwrap(), &rootfs, &db).expect_err("foreign file");
        assert_eq!(fs::read(rootfs.join("etc/x.conf")).unwrap(), b"mine\n");
        assert!(!rootfs.join("etc/x.conf.jpkg-new").exists(), "nothing written to the root");
    }

    /// Opening the FIFO would block this test forever.
    #[test]
    fn fifo_at_config_path_is_kept_and_never_opened() {
        use std::os::unix::fs::FileTypeExt;
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "1", &[("etc/x.conf", Node::File(b"v1\n", 0o644))]));
        fs::remove_file(rootfs.join("etc/x.conf")).unwrap();
        nix::unistd::mkfifo(&rootfs.join("etc/x.conf"), nix::sys::stat::Mode::from_bits_truncate(0o644)).unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "2", &[("etc/x.conf", Node::File(b"v2\n", 0o644))]));
        assert!(rootfs.join("etc/x.conf").symlink_metadata().unwrap().file_type().is_fifo());
        assert_eq!(fs::read(rootfs.join("etc/x.conf.jpkg-new")).unwrap(), b"v2\n");
    }

    #[test]
    fn run_hook_exports_jpkg_conffiles() {
        let tmp = TempDir::new().unwrap();
        let out = tmp.path().join("seen");
        let body = format!("printf '%s' \"${{JPKG_CONFFILES:-unset}}\" > '{}'", out.display());
        let st = run_hook_with(tmp.path(), &body, HookPlan::HostForRoot).unwrap();
        assert!(st.success());
        assert_eq!(fs::read_to_string(&out).unwrap(), "1");
    }

    #[test]
    fn conflict_keeps_locally_changed_copy_of_other_owners_config() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &build_jpkg_tree(tmp.path(), "pkga", "1", &[], &[("etc/x.conf", Node::File(b"a\n", 0o644))]));
        fs::write(rootfs.join("etc/x.conf"), b"mine\n").unwrap();
        install(&rootfs, &db, &build_jpkg_tree(tmp.path(), "pkgb", "1", &[], &[("etc/x.conf", Node::File(b"b\n", 0o644))]));
        assert_eq!(fs::read(rootfs.join("etc/x.conf")).unwrap(), b"mine\n");
        assert_eq!(fs::read(rootfs.join("etc/x.conf.jpkg-new")).unwrap(), b"b\n");
    }

    fn file_then_link(tmp: &Path, version: &str, as_link: bool) -> PathBuf {
        if as_link {
            conf_pkg(tmp, version, &[("etc/x.d/main", Node::File(b"v2\n", 0o644)), ("etc/x.conf", Node::Link("x.d/main"))])
        } else {
            conf_pkg(tmp, version, &[("etc/x.conf", Node::File(b"v1\n", 0o644))])
        }
    }

    #[test]
    fn changed_config_becoming_symlink_is_saved_as_jpkg_save() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &file_then_link(tmp.path(), "1", false));
        fs::write(rootfs.join("etc/x.conf"), b"mine\n").unwrap();
        install(&rootfs, &db, &file_then_link(tmp.path(), "2", true));
        assert!(rootfs.join("etc/x.conf").symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(fs::read(rootfs.join("etc/x.conf.jpkg-save")).unwrap(), b"mine\n");
    }

    #[test]
    fn unchanged_config_becoming_symlink_leaves_no_jpkg_save() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &file_then_link(tmp.path(), "1", false));
        install(&rootfs, &db, &file_then_link(tmp.path(), "2", true));
        assert!(rootfs.join("etc/x.conf").symlink_metadata().unwrap().file_type().is_symlink());
        assert!(!rootfs.join("etc/x.conf.jpkg-save").exists());
    }

    #[test]
    fn changed_config_becoming_symlink_never_overwrites_a_jpkg_save() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        let v1 = conf_pkg(tmp.path(), "1", &[
            ("etc/x.conf", Node::File(b"v1\n", 0o644)),
            ("bin/dropped-in-v2", Node::File(b"x\n", 0o755)),
        ]);
        install(&rootfs, &db, &v1);
        fs::write(rootfs.join("etc/x.conf"), b"mine\n").unwrap();
        fs::write(rootfs.join("etc/x.conf.jpkg-save"), b"an older save\n").unwrap();
        extract_and_register(&JpkgArchive::open(&file_then_link(tmp.path(), "2", true)).unwrap(), &rootfs, &db)
            .expect_err("must not overwrite an existing .jpkg-save");
        assert_eq!(fs::read(rootfs.join("etc/x.conf")).unwrap(), b"mine\n");
        assert_eq!(fs::read(rootfs.join("etc/x.conf.jpkg-save")).unwrap(), b"an older save\n");
        assert!(rootfs.join("bin/dropped-in-v2").exists(), "refused in 5c, before upgrade-clean");
        assert_eq!(db.get("confpkg").unwrap().unwrap().metadata.package.version.as_deref(), Some("1"));
    }

    /// Review S1: the admin is merging inside the earlier offer.
    #[test]
    fn admin_work_in_jpkg_new_is_never_overwritten() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "1", &[("etc/x.conf", Node::File(b"v1\n", 0o644))]));
        fs::write(rootfs.join("etc/x.conf"), b"mine\n").unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "2", &[("etc/x.conf", Node::File(b"v2\n", 0o644))]));
        fs::write(rootfs.join("etc/x.conf.jpkg-new"), b"v2 half merged\n").unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "3", &[("etc/x.conf", Node::File(b"v3\n", 0o644))]));
        assert_eq!(fs::read(rootfs.join("etc/x.conf")).unwrap(), b"mine\n");
        assert_eq!(fs::read(rootfs.join("etc/x.conf.jpkg-new")).unwrap(), b"v2 half merged\n");
        assert_eq!(db.get("confpkg").unwrap().unwrap().metadata.package.version.as_deref(), Some("3"));
    }

    /// An untouched earlier offer is package content: replaced by the newer one.
    #[test]
    fn earlier_offer_is_replaced_by_the_newer_one() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "1", &[("etc/x.conf", Node::File(b"v1\n", 0o644))]));
        fs::write(rootfs.join("etc/x.conf"), b"mine\n").unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "2", &[("etc/x.conf", Node::File(b"v2\n", 0o644))]));
        install(&rootfs, &db, &conf_pkg(tmp.path(), "3", &[("etc/x.conf", Node::File(b"v3\n", 0o644))]));
        assert_eq!(fs::read(rootfs.join("etc/x.conf.jpkg-new")).unwrap(), b"v3\n");
    }

    /// A non-empty directory at the offer slot used to abort the upgrade
    /// half-way (EISDIR in install_files).
    #[test]
    fn directory_or_link_at_jpkg_new_is_left_alone_and_upgrade_completes() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        let n1 = [("etc/a.conf", Node::File(b"a1\n", 0o644)), ("etc/b.conf", Node::File(b"b1\n", 0o644))];
        install(&rootfs, &db, &conf_pkg(tmp.path(), "1", &n1));
        fs::write(rootfs.join("etc/a.conf"), b"mine\n").unwrap();
        fs::write(rootfs.join("etc/b.conf"), b"mine\n").unwrap();
        fs::create_dir(rootfs.join("etc/a.conf.jpkg-new")).unwrap();
        fs::write(rootfs.join("etc/a.conf.jpkg-new/notes"), b"keep\n").unwrap();
        symlink("/data/b.draft", rootfs.join("etc/b.conf.jpkg-new")).unwrap();
        let n2 = [("etc/a.conf", Node::File(b"a2\n", 0o644)), ("etc/b.conf", Node::File(b"b2\n", 0o644))];
        install(&rootfs, &db, &conf_pkg(tmp.path(), "2", &n2));
        assert_eq!(fs::read(rootfs.join("etc/a.conf.jpkg-new/notes")).unwrap(), b"keep\n");
        assert_eq!(fs::read_link(rootfs.join("etc/b.conf.jpkg-new")).unwrap(), Path::new("/data/b.draft"));
        assert_eq!(fs::read(rootfs.join("etc/a.conf")).unwrap(), b"mine\n");
        assert_eq!(db.get("confpkg").unwrap().unwrap().metadata.package.version.as_deref(), Some("2"));
    }

    fn dir_then_file(tmp: &Path, version: &str, as_file: bool) -> PathBuf {
        if as_file {
            conf_pkg(tmp, version, &[("etc/x.conf", Node::File(b"file\n", 0o644))])
        } else {
            conf_pkg(tmp, version, &[("etc/x.conf", Node::Dir(0o755)), ("etc/x.conf/a", Node::File(b"a\n", 0o644))])
        }
    }

    /// Review regression: 2.2.10 turned a package's own directory into a
    /// config file; 2.2.11 at first called the directory "changed".
    #[test]
    fn package_dir_becoming_config_file_is_installed() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &dir_then_file(tmp.path(), "1", false));
        install(&rootfs, &db, &dir_then_file(tmp.path(), "2", true));
        assert!(rootfs.join("etc/x.conf").symlink_metadata().unwrap().file_type().is_file());
        assert_eq!(fs::read(rootfs.join("etc/x.conf")).unwrap(), b"file\n");
        assert!(!rootfs.join("etc/x.conf.jpkg-new").exists());
    }

    #[test]
    fn package_dir_holding_admin_files_is_kept_when_it_becomes_a_config_file() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &dir_then_file(tmp.path(), "1", false));
        fs::write(rootfs.join("etc/x.conf/local"), b"mine\n").unwrap();
        install(&rootfs, &db, &dir_then_file(tmp.path(), "2", true));
        assert_eq!(fs::read(rootfs.join("etc/x.conf/local")).unwrap(), b"mine\n");
        assert!(!rootfs.join("etc/x.conf/a").exists(), "the package's own file went");
        assert_eq!(fs::read(rootfs.join("etc/x.conf.jpkg-new")).unwrap(), b"file\n");
    }

    #[test]
    fn config_file_becoming_directory_removes_pristine_and_saves_changed() {
        for changed in [false, true] {
            let tmp = TempDir::new().unwrap();
            let (rootfs, db) = fresh_root(&tmp);
            let _lock = db.lock().unwrap();
            install(&rootfs, &db, &dir_then_file(tmp.path(), "1", true));
            if changed {
                fs::write(rootfs.join("etc/x.conf"), b"mine\n").unwrap();
            }
            install(&rootfs, &db, &dir_then_file(tmp.path(), "2", false));
            assert_eq!(fs::read(rootfs.join("etc/x.conf/a")).unwrap(), b"a\n", "changed={changed}");
            assert_eq!(
                fs::read(rootfs.join("etc/x.conf.jpkg-save")).ok(),
                changed.then(|| b"mine\n".to_vec()),
                "changed={changed}"
            );
        }
    }

    /// A package placing a symlink where another ships a config file (as
    /// ca-certificates did over libressl's cert.pem before the trust store
    /// became package data).
    #[test]
    fn other_packages_changed_config_replaced_by_symlink_is_saved() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        let ssl = build_jpkg_tree(tmp.path(), "ssl", "1", &[], &[("etc/pki/default.pem", Node::File(b"bundle\n", 0o644))]);
        install(&rootfs, &db, &ssl);
        fs::write(rootfs.join("etc/pki/default.pem"), b"bundle + private CA\n").unwrap();
        let ca = build_jpkg_tree(tmp.path(), "ca", "1", &["ssl"], &[
            ("etc/pki/certs/ca.crt", Node::File(b"ca\n", 0o644)),
            ("etc/pki/default.pem", Node::Link("certs/ca.crt")),
        ]);
        install(&rootfs, &db, &ca);
        assert_eq!(fs::read_link(rootfs.join("etc/pki/default.pem")).unwrap(), Path::new("certs/ca.crt"));
        assert_eq!(fs::read(rootfs.join("etc/pki/default.pem.jpkg-save")).unwrap(), b"bundle + private CA\n");
    }

    #[test]
    fn unchanged_other_owners_config_replaced_by_symlink_leaves_no_save() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        let ssl = build_jpkg_tree(tmp.path(), "ssl", "1", &[], &[("etc/pki/default.pem", Node::File(b"bundle\n", 0o644))]);
        install(&rootfs, &db, &ssl);
        let ca = build_jpkg_tree(tmp.path(), "ca", "1", &["ssl"], &[
            ("etc/pki/certs/ca.crt", Node::File(b"ca\n", 0o644)),
            ("etc/pki/default.pem", Node::Link("certs/ca.crt")),
        ]);
        install(&rootfs, &db, &ca);
        install(&rootfs, &db, &ca);
        assert!(rootfs.join("etc/pki/default.pem").symlink_metadata().unwrap().file_type().is_symlink());
        assert!(!rootfs.join("etc/pki/default.pem.jpkg-save").exists());
    }

    /// Nothing recorded at the path: the admin's link is theirs, like a
    /// pre-existing different config file.
    #[test]
    fn admin_symlink_where_package_first_places_a_symlink_is_kept() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        fs::create_dir_all(rootfs.join("etc")).unwrap();
        symlink("/data/x.conf", rootfs.join("etc/x.conf")).unwrap();
        install(&rootfs, &db, &file_then_link(tmp.path(), "1", true));
        assert_eq!(fs::read_link(rootfs.join("etc/x.conf")).unwrap(), Path::new("/data/x.conf"));
        assert!(rootfs.join("etc/x.conf.jpkg-save").symlink_metadata().is_err());
        assert!(manifest_has(&db, "confpkg", "etc/x.conf"), "the manifest still records the package's link");
    }

    fn ca_pkg(tmp: &Path, version: &str) -> PathBuf {
        build_jpkg_tree(tmp, "ca", version, &[], &[
            ("etc/ssl/certs/ca-certificates.crt", Node::File(version.as_bytes(), 0o644)),
            ("etc/pki/default.pem", Node::Link("certs/ca-certificates.crt")),
        ])
    }

    /// Review d0: an admin pointing cert.pem at their own bundle used to be
    /// saved aside on every upgrade, and refused (aborting the whole run)
    /// on the second.  Same kind of object, so it is kept like a config file.
    #[test]
    fn admin_retargeted_package_link_is_kept_on_every_upgrade() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &ca_pkg(tmp.path(), "1"));
        fs::remove_file(rootfs.join("etc/pki/default.pem")).unwrap();
        symlink("local/corp.pem", rootfs.join("etc/pki/default.pem")).unwrap();
        let v3 = ca_pkg(tmp.path(), "3");
        for (v, pkg) in [("2", ca_pkg(tmp.path(), "2")), ("3", v3.clone()), ("3 again", v3)] {
            install(&rootfs, &db, &pkg);
            assert_eq!(fs::read_link(rootfs.join("etc/pki/default.pem")).unwrap(), Path::new("local/corp.pem"), "v{v}");
            assert!(rootfs.join("etc/pki/default.pem.jpkg-save").symlink_metadata().is_err(), "v{v}");
        }
        let r = crate::cmd::verify::verify_package_for_tests(&db.get("ca").unwrap().unwrap(), &rootfs);
        assert_eq!(r, (0, 1), "reported as changed, not a failure");
    }

    /// An unowned link identical to the one the package ships, over another
    /// package's recorded file (as old minimal images left cert.pem).
    /// Identical: nothing to save.
    #[test]
    fn unowned_link_identical_to_the_package_link_is_adopted() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &build_jpkg_tree(tmp.path(), "ssl", "1", &[], &[("etc/pki/default.pem", Node::File(b"bundle\n", 0o644))]));
        fs::remove_file(rootfs.join("etc/pki/default.pem")).unwrap();
        symlink("certs/ca-certificates.crt", rootfs.join("etc/pki/default.pem")).unwrap();
        install(&rootfs, &db, &ca_pkg(tmp.path(), "1"));
        assert_eq!(fs::read_link(rootfs.join("etc/pki/default.pem")).unwrap(), Path::new("certs/ca-certificates.crt"));
        assert!(rootfs.join("etc/pki/default.pem.jpkg-save").symlink_metadata().is_err());
    }

    /// Review c18/c20: the trust store is package data.  An edited or
    /// image-seeded bundle is replaced, and nothing lands in etc/ssl/certs.
    #[test]
    fn trust_store_bundle_is_always_replaced_and_gets_no_offer() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        fs::create_dir_all(rootfs.join("etc/ssl/certs")).unwrap();
        fs::write(rootfs.join("etc/ssl/certs/ca-certificates.crt"), b"curl.se extract from an old image\n").unwrap();
        install(&rootfs, &db, &ca_pkg(tmp.path(), "1"));
        assert_eq!(fs::read(rootfs.join("etc/ssl/certs/ca-certificates.crt")).unwrap(), b"1");
        fs::write(rootfs.join("etc/ssl/certs/ca-certificates.crt"), b"edited\n").unwrap();
        install(&rootfs, &db, &ca_pkg(tmp.path(), "2"));
        assert_eq!(fs::read(rootfs.join("etc/ssl/certs/ca-certificates.crt")).unwrap(), b"2");
        let names: Vec<_> = fs::read_dir(rootfs.join("etc/ssl/certs")).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, vec![std::ffi::OsString::from("ca-certificates.crt")]);
    }

    /// Review c1: a package directory over the admin's link that does not
    /// lead to a directory used to fail after upgrade-clean (EEXIST).
    #[test]
    fn package_directory_over_an_unfollowable_admin_link_saves_it() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &dir_then_file(tmp.path(), "1", true));
        fs::remove_file(rootfs.join("etc/x.conf")).unwrap();
        symlink("../data/x.conf", rootfs.join("etc/x.conf")).unwrap();
        install(&rootfs, &db, &dir_then_file(tmp.path(), "2", false));
        assert_eq!(fs::read(rootfs.join("etc/x.conf/a")).unwrap(), b"a\n");
        assert_eq!(fs::read_link(rootfs.join("etc/x.conf.jpkg-save")).unwrap(), Path::new("../data/x.conf"));
    }

    /// Review c2/c4: an untouched offer for a file the admin then adopted.
    #[test]
    fn stale_offer_goes_when_an_upgrade_drops_its_pristine_file() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        let bin = ("bin/d", Node::File(b"d\n", 0o755));
        install(&rootfs, &db, &conf_pkg(tmp.path(), "1", &[bin, ("etc/x.conf", Node::File(b"v1\n", 0o644))]));
        fs::write(rootfs.join("etc/x.conf"), b"mine\n").unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "2", &[bin, ("etc/x.conf", Node::File(b"v2\n", 0o644))]));
        fs::copy(rootfs.join("etc/x.conf.jpkg-new"), rootfs.join("etc/x.conf")).unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "3", &[bin]));
        assert!(!rootfs.join("etc/x.conf").exists(), "pristine: removed");
        assert!(!rootfs.join("etc/x.conf.jpkg-new").exists(), "and its offer with it");
    }

    #[test]
    fn stale_offer_does_not_block_dir_to_symlink_or_dir_to_file() {
        for to_link in [true, false] {
            let tmp = TempDir::new().unwrap();
            let (rootfs, db) = fresh_root(&tmp);
            let _lock = db.lock().unwrap();
            let v = |ver: &str, a: &'static [u8]| {
                conf_pkg(tmp.path(), ver, &[("etc/foo.d", Node::Dir(0o755)), ("etc/foo.d/a.conf", Node::File(a, 0o644))])
            };
            install(&rootfs, &db, &v("1", b"a1\n"));
            fs::write(rootfs.join("etc/foo.d/a.conf"), b"mine\n").unwrap();
            install(&rootfs, &db, &v("2", b"a2\n"));
            fs::copy(rootfs.join("etc/foo.d/a.conf.jpkg-new"), rootfs.join("etc/foo.d/a.conf")).unwrap();
            let v3 = if to_link {
                dir_then_link(tmp.path(), "3", true)
            } else {
                conf_pkg(tmp.path(), "3", &[("etc/foo.d", Node::File(b"now a file\n", 0o644))])
            };
            install(&rootfs, &db, &v3);
            let m = rootfs.join("etc/foo.d").symlink_metadata().unwrap();
            if to_link {
                assert!(m.file_type().is_symlink());
            } else {
                assert!(m.file_type().is_file(), "installed, not offered");
                assert!(!rootfs.join("etc/foo.d.jpkg-new").exists());
            }
        }
    }

    /// Review c0: config files are written last and atomically, so a step-7
    /// failure leaves the recorded copies and a fixed release replaces them.
    #[test]
    fn failed_install_leaves_recorded_config_and_the_retry_replaces_it() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &build_jpkg_tree(tmp.path(), "oth", "1", &[], &[("share/ku/t/o", Node::File(b"o\n", 0o644))]));
        install(&rootfs, &db, &conf_pkg(tmp.path(), "1", &[("etc/ku.conf", Node::File(b"stock-1\n", 0o644))]));
        let broken = conf_pkg(tmp.path(), "2", &[
            ("etc/ku.conf", Node::File(b"stock-2\n", 0o644)),
            ("share/ku/t", Node::File(b"collides with oth's directory\n", 0o644)),
        ]);
        extract_and_register(&JpkgArchive::open(&broken).unwrap(), &rootfs, &db).expect_err("EISDIR at share/ku/t");
        assert_eq!(fs::read(rootfs.join("etc/ku.conf")).unwrap(), b"stock-1\n", "config not yet written");
        install(&rootfs, &db, &conf_pkg(tmp.path(), "3", &[("etc/ku.conf", Node::File(b"stock-3\n", 0o644))]));
        assert_eq!(fs::read(rootfs.join("etc/ku.conf")).unwrap(), b"stock-3\n");
        assert!(!rootfs.join("etc/ku.conf.jpkg-new").exists());
        assert!(!rootfs.join("etc/ku.conf.jpkg-tmp").exists());
    }

    #[test]
    fn config_files_keep_mode_and_leave_no_temporary_file() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "1", &[("etc/s.conf", Node::File(b"s\n", 0o4750))]));
        assert_eq!(mode_of(&rootfs.join("etc/s.conf")), 0o4750);
        let names: Vec<_> = fs::read_dir(rootfs.join("etc")).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, vec![std::ffi::OsString::from("s.conf")]);
    }

    #[test]
    fn package_shipping_the_jpkg_save_path_is_refused_before_any_write() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &file_then_link(tmp.path(), "1", false));
        fs::write(rootfs.join("etc/x.conf"), b"mine\n").unwrap();
        let v2 = conf_pkg(tmp.path(), "2", &[
            ("etc/x.d/main", Node::File(b"v2\n", 0o644)),
            ("etc/x.conf", Node::Link("x.d/main")),
            ("etc/x.conf.jpkg-save", Node::File(b"from the package\n", 0o644)),
        ]);
        let err = extract_and_register(&JpkgArchive::open(&v2).unwrap(), &rootfs, &db)
            .expect_err("its own .jpkg-save would overwrite the saved file");
        assert!(err.to_string().contains("jpkg-save"), "{err}");
        assert_eq!(fs::read(rootfs.join("etc/x.conf")).unwrap(), b"mine\n");
        assert!(!rootfs.join("etc/x.conf.jpkg-save").exists());
        assert!(!rootfs.join("etc/x.d").exists(), "nothing written to the root");
    }

    /// dhcpcd r11 style drop of a kept file: an offer left by an earlier
    /// upgrade would otherwise stay forever.
    #[test]
    fn dropping_a_kept_config_also_drops_its_stale_offer() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        let bin = ("bin/d", Node::File(b"d\n", 0o755));
        install(&rootfs, &db, &conf_pkg(tmp.path(), "1", &[bin, ("etc/x.conf", Node::File(b"v1\n", 0o644))]));
        fs::write(rootfs.join("etc/x.conf"), b"mine\n").unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "2", &[bin, ("etc/x.conf", Node::File(b"v2\n", 0o644))]));
        assert!(rootfs.join("etc/x.conf.jpkg-new").exists());
        install(&rootfs, &db, &conf_pkg(tmp.path(), "3", &[bin]));
        assert_eq!(fs::read(rootfs.join("etc/x.conf")).unwrap(), b"mine\n");
        assert!(!rootfs.join("etc/x.conf.jpkg-new").exists());
    }

    #[test]
    fn dir_to_symlink_refuses_when_owned_config_was_replaced_by_a_directory() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &dir_then_link(tmp.path(), "1", false));
        fs::remove_file(rootfs.join("etc/foo.d/a.conf")).unwrap();
        fs::create_dir(rootfs.join("etc/foo.d/a.conf")).unwrap();
        let err = extract_and_register(&JpkgArchive::open(&dir_then_link(tmp.path(), "2", true)).unwrap(), &rootfs, &db)
            .expect_err("the admin's directory must not be blasted");
        assert!(matches!(err, InstallError::UpgradeForeignFiles { .. }), "{err:?}");
        assert!(rootfs.join("etc/foo.d/a.conf").is_dir());
    }

    #[test]
    fn upgrade_clean_keeps_a_link_the_admin_replaced_with_a_file() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &file_then_link(tmp.path(), "1", true));
        fs::remove_file(rootfs.join("etc/x.conf")).unwrap();
        fs::write(rootfs.join("etc/x.conf"), b"mine\n").unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "2", &[("etc/x.d/main", Node::File(b"v2\n", 0o644))]));
        assert_eq!(fs::read(rootfs.join("etc/x.conf")).unwrap(), b"mine\n");
    }

    /// Step 5c on its own (7a re-checks the slot too, which hides a 5c bug
    /// end to end): no offer is staged over the admin's work in the slot.
    #[test]
    fn plan_does_not_offer_over_admin_work_in_jpkg_new() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "1", &[("etc/x.conf", Node::File(b"v1\n", 0o644))]));
        fs::write(rootfs.join("etc/x.conf"), b"mine\n").unwrap();
        fs::write(rootfs.join("etc/x.conf.jpkg-new"), b"merging\n").unwrap();
        let stage = tmp.path().join("stage");
        fs::create_dir_all(stage.join("etc")).unwrap();
        fs::write(stage.join("etc/x.conf"), b"v2\n").unwrap();
        let files = build_manifest(&stage).unwrap();
        let old = db.get("confpkg").unwrap().unwrap();
        let others = db.path_owners(None, Some("confpkg")).unwrap();
        let plan = plan_config_files(&rootfs, &stage, "confpkg", "2", &[], Some(&old), &files, &others).unwrap();
        assert!(plan.install.is_empty() && plan.offer.is_empty());
        assert!(!stage.join("etc/x.conf").exists() && !stage.join("etc/x.conf.jpkg-new").exists());
    }

    /// 5c and 6b each apply Displace::Keep on their own (6b repeats it for a
    /// link retargeted after planning), which hides either one end to end.
    fn retarget_plan(tmp: &TempDir) -> (PathBuf, InstalledDb, PathBuf, Vec<FileEntry>, InstalledPkg, Ownership) {
        let (rootfs, db) = fresh_root(tmp);
        install(&rootfs, &db, &ca_pkg(tmp.path(), "1"));
        let stage = tmp.path().join("stage");
        fs::create_dir_all(stage.join("etc/ssl/certs")).unwrap();
        fs::create_dir_all(stage.join("etc/pki")).unwrap();
        fs::write(stage.join("etc/ssl/certs/ca-certificates.crt"), b"2").unwrap();
        symlink("certs/ca-certificates.crt", stage.join("etc/pki/default.pem")).unwrap();
        let files = build_manifest(&stage).unwrap();
        let old = db.get("ca").unwrap().unwrap();
        let others = db.path_owners(None, Some("ca")).unwrap();
        (rootfs, db, stage, files, old, others)
    }

    #[test]
    fn plan_drops_the_package_link_where_the_admin_retargeted_it() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db, stage, files, old, others) = retarget_plan(&tmp);
        let _lock = db.lock().unwrap();
        fs::remove_file(rootfs.join("etc/pki/default.pem")).unwrap();
        symlink("local/corp.pem", rootfs.join("etc/pki/default.pem")).unwrap();
        plan_config_files(&rootfs, &stage, "ca", "2", &[], Some(&old), &files, &others).unwrap();
        assert!(stage.join("etc/pki/default.pem").symlink_metadata().is_err(), "5c dropped the staged link");
    }

    #[test]
    fn displace_step_keeps_a_link_retargeted_after_planning() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db, stage, files, old, others) = retarget_plan(&tmp);
        let _lock = db.lock().unwrap();
        let plan = plan_config_files(&rootfs, &stage, "ca", "2", &[], Some(&old), &files, &others).unwrap();
        assert!(stage.join("etc/pki/default.pem").symlink_metadata().is_ok(), "pristine at 5c");
        fs::remove_file(rootfs.join("etc/pki/default.pem")).unwrap();
        symlink("local/corp.pem", rootfs.join("etc/pki/default.pem")).unwrap();
        displace_config_paths(&rootfs, &stage, "ca", "2", &plan).unwrap();
        assert!(stage.join("etc/pki/default.pem").symlink_metadata().is_err(), "6b dropped it");
    }

    /// Step 7a: an edit made after 5c (while upgrade-clean runs) is kept.
    #[test]
    fn recheck_keeps_an_edit_made_after_planning() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "1", &[
            ("etc/a.conf", Node::File(b"a1\n", 0o644)),
            ("etc/b.conf", Node::File(b"b1\n", 0o644)),
        ]));
        fs::write(rootfs.join("etc/b.conf"), b"mine\n").unwrap();
        let stage = tmp.path().join("stage");
        fs::create_dir_all(stage.join("etc")).unwrap();
        fs::write(stage.join("etc/a.conf"), b"a2\n").unwrap();
        fs::write(stage.join("etc/b.conf"), b"b2\n").unwrap();
        let files = build_manifest(&stage).unwrap();
        let old = db.get("confpkg").unwrap().unwrap();
        let others = db.path_owners(None, Some("confpkg")).unwrap();
        let mut plan = plan_config_files(&rootfs, &stage, "confpkg", "2", &[], Some(&old), &files, &others).unwrap();
        assert_eq!(plan.install.len(), 1);
        assert_eq!(plan.offer.len(), 1);
        // Now, between planning and writing, the admin edits a.conf and
        // starts merging in the b.conf offer slot.
        fs::write(rootfs.join("etc/a.conf"), b"edited meanwhile\n").unwrap();
        fs::write(rootfs.join("etc/b.conf.jpkg-new"), b"merging\n").unwrap();
        recheck_config_files(&rootfs, &stage, "confpkg", &mut plan).unwrap();
        assert!(plan.install.is_empty());
        assert_eq!(plan.offer.len(), 1, "a.conf is offered instead");
        assert_eq!(fs::read(stage.join("etc/a.conf.jpkg-new")).unwrap(), b"a2\n");
        assert!(!stage.join("etc/a.conf").exists());
        assert!(!stage.join("etc/b.conf.jpkg-new").exists(), "the admin's slot is not written");
    }

    /// Re-review c21/c23: cert.pem is LibreSSL's default CA file, part of
    /// the trust store: an admin's (or an old image's) link there is
    /// replaced on every update, as in 2.2.10.
    #[test]
    fn trust_store_link_is_replaced_on_every_update() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        let real = build_jpkg_tree(tmp.path(), "realca", "1", &[], &[
            ("etc/ssl/certs/ca-certificates.crt", Node::File(b"bundle\n", 0o644)),
            ("etc/ssl/cert.pem", Node::Link("certs/ca-certificates.crt")),
        ]);
        install(&rootfs, &db, &real);
        fs::remove_file(rootfs.join("etc/ssl/cert.pem")).unwrap();
        symlink("/frozen/curl-extract.pem", rootfs.join("etc/ssl/cert.pem")).unwrap();
        install(&rootfs, &db, &real);
        assert_eq!(fs::read_link(rootfs.join("etc/ssl/cert.pem")).unwrap(), Path::new("certs/ca-certificates.crt"));
        assert!(rootfs.join("etc/ssl/cert.pem.jpkg-save").symlink_metadata().is_err());
    }

    /// Re-review c17/c26: jpkg's own link to a directory becoming a real
    /// directory.  5c used to judge the files below through the old link.
    #[test]
    fn own_link_to_dir_becoming_a_real_dir_installs_its_config_files() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "1", &[
            ("share/foo/a.conf", Node::File(b"a1\n", 0o644)),
            ("share/foo/b.conf", Node::File(b"b\n", 0o644)),
            ("etc/foo", Node::Link("../share/foo")),
        ]));
        install(&rootfs, &db, &conf_pkg(tmp.path(), "2", &[
            ("etc/foo", Node::Dir(0o755)),
            ("etc/foo/a.conf", Node::File(b"a2\n", 0o644)),
            ("etc/foo/b.conf", Node::File(b"b\n", 0o644)),
        ]));
        let m = rootfs.join("etc/foo").symlink_metadata().unwrap();
        assert!(m.is_dir() && !m.file_type().is_symlink(), "a real directory now");
        assert_eq!(fs::read(rootfs.join("etc/foo/a.conf")).unwrap(), b"a2\n");
        assert_eq!(fs::read(rootfs.join("etc/foo/b.conf")).unwrap(), b"b\n");
        assert!(!rootfs.join("etc/foo/a.conf.jpkg-new").exists());
        assert!(!rootfs.join("share/foo/a.conf").exists(), "the old layout is gone");
    }

    /// Re-review c18/c29: under an alternate root an absolute link would be
    /// followed on the host, out of the root.  It is saved instead.
    #[test]
    fn absolute_admin_link_under_alternate_root_is_saved_not_followed() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        let host_dir = tmp.path().join("host-side");
        fs::create_dir_all(&host_dir).unwrap();
        fs::create_dir_all(rootfs.join("etc")).unwrap();
        symlink(&host_dir, rootfs.join("etc/x.d")).unwrap();
        // The same absolute path also exists inside the root, so the link
        // leads to a directory either way; only the host-vs-root
        // disagreement says it must not be followed.
        fs::create_dir_all(rootfs.join(host_dir.strip_prefix("/").unwrap())).unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "1", &[
            ("etc/x.d", Node::Dir(0o755)),
            ("etc/x.d/a.conf", Node::File(b"a\n", 0o644)),
        ]));
        assert!(fs::read_dir(&host_dir).unwrap().next().is_none(), "nothing written on the host");
        assert!(rootfs.join("etc/x.d.jpkg-save").symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(fs::read(rootfs.join("etc/x.d/a.conf")).unwrap(), b"a\n");
    }

    /// Re-review c5/c8: an untouched offer when the package turns the file
    /// into a symlink.
    #[test]
    fn offer_goes_when_its_config_file_becomes_a_symlink() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &file_then_link(tmp.path(), "1", false));
        fs::write(rootfs.join("etc/x.conf"), b"mine\n").unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "2", &[("etc/x.conf", Node::File(b"v1b\n", 0o644))]));
        fs::copy(rootfs.join("etc/x.conf.jpkg-new"), rootfs.join("etc/x.conf")).unwrap();
        install(&rootfs, &db, &file_then_link(tmp.path(), "3", true));
        assert!(rootfs.join("etc/x.conf").symlink_metadata().unwrap().file_type().is_symlink());
        assert!(!rootfs.join("etc/x.conf.jpkg-new").exists());
    }

    /// Re-review c33: the admin replaced a config directory with a file; an
    /// upgrade dropping the directory used to abort half-way on ENOTDIR.
    #[test]
    fn admin_file_in_place_of_a_dropped_config_dir_does_not_abort() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        let bin = ("bin/d", Node::File(b"d\n", 0o755));
        install(&rootfs, &db, &conf_pkg(tmp.path(), "1", &[
            bin,
            ("etc/df.d", Node::Dir(0o755)),
            ("etc/df.d/x.conf", Node::File(b"x\n", 0o644)),
        ]));
        fs::remove_dir_all(rootfs.join("etc/df.d")).unwrap();
        fs::write(rootfs.join("etc/df.d"), b"consolidated\n").unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "2", &[bin]));
        assert_eq!(fs::read(rootfs.join("etc/df.d")).unwrap(), b"consolidated\n");
        assert_eq!(db.get("confpkg").unwrap().unwrap().metadata.package.version.as_deref(), Some("2"));
    }

    /// Re-review c30: something that is not jpkg's scratch at the scratch
    /// name is stepped around, not failed on or deleted.
    #[test]
    fn directory_at_the_scratch_name_is_left_alone() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        fs::create_dir_all(rootfs.join("etc/x.conf.jpkg-tmp")).unwrap();
        fs::write(rootfs.join("etc/x.conf.jpkg-tmp/keep"), b"k\n").unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "1", &[("etc/x.conf", Node::File(b"v1\n", 0o644))]));
        assert_eq!(fs::read(rootfs.join("etc/x.conf")).unwrap(), b"v1\n");
        assert_eq!(fs::read(rootfs.join("etc/x.conf.jpkg-tmp/keep")).unwrap(), b"k\n");
        assert!(!rootfs.join("etc/x.conf.jpkg-tmp.1").exists());
    }

    /// Re-review c2: links at config paths are written in the last step
    /// too, so a failure earlier leaves the recorded link.
    #[test]
    fn failed_install_leaves_the_recorded_config_link() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &build_jpkg_tree(tmp.path(), "oth", "1", &[], &[("share/ku/t/o", Node::File(b"o\n", 0o644))]));
        install(&rootfs, &db, &conf_pkg(tmp.path(), "1", &[("etc/l.conf", Node::Link("a"))]));
        let broken = conf_pkg(tmp.path(), "2", &[
            ("etc/l.conf", Node::Link("b")),
            ("share/ku/t", Node::File(b"collides\n", 0o644)),
        ]);
        extract_and_register(&JpkgArchive::open(&broken).unwrap(), &rootfs, &db).expect_err("EISDIR at share/ku/t");
        assert_eq!(fs::read_link(rootfs.join("etc/l.conf")).unwrap(), Path::new("a"));
        install(&rootfs, &db, &conf_pkg(tmp.path(), "3", &[("etc/l.conf", Node::Link("c"))]));
        assert_eq!(fs::read_link(rootfs.join("etc/l.conf")).unwrap(), Path::new("c"));
    }

    fn own_link_v1(tmp: &Path) -> PathBuf {
        conf_pkg(tmp, "1", &[
            ("share/foo/a.conf", Node::File(b"a1\n", 0o644)),
            ("etc/foo", Node::Link("../share/foo")),
        ])
    }

    fn own_dir_v2(tmp: &Path) -> PathBuf {
        conf_pkg(tmp, "2", &[("etc/foo", Node::Dir(0o755)), ("etc/foo/a.conf", Node::File(b"a2\n", 0o644))])
    }

    /// Ship gate c1: removing the package's own link would drop what else
    /// lives in the directory it leads to out of /etc.  Refused before any
    /// write, naming it.
    #[test]
    fn own_link_to_dir_holding_admin_files_is_refused() {
        for edit_own in [false, true] {
            let tmp = TempDir::new().unwrap();
            let (rootfs, db) = fresh_root(&tmp);
            let _lock = db.lock().unwrap();
            install(&rootfs, &db, &own_link_v1(tmp.path()));
            let what = if edit_own { "etc/foo/a.conf" } else { "etc/foo/local.conf" };
            fs::write(rootfs.join(what), b"mine\n").unwrap();
            let err = extract_and_register(&JpkgArchive::open(&own_dir_v2(tmp.path())).unwrap(), &rootfs, &db)
                .expect_err("must not drop the admin's file out of /etc");
            assert!(matches!(err, InstallError::UpgradeForeignFiles { .. }), "{err:?}");
            assert!(err.to_string().contains(if edit_own { "a.conf" } else { "local.conf" }), "{err}");
            assert!(rootfs.join("etc/foo").symlink_metadata().unwrap().file_type().is_symlink(), "untouched");
            assert_eq!(fs::read(rootfs.join(what)).unwrap(), b"mine\n");
        }
    }

    /// Ship gate c2/c6: another package's link to a directory is followed,
    /// as in 2.2.10, never removed; its owner keeps upgrading.
    #[test]
    fn another_packages_link_to_dir_is_followed_not_removed() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        let pa = |v: &str| build_jpkg_tree(tmp.path(), "pa", v, &[], &[
            ("share/foo/a.conf", Node::File(b"a\n", 0o644)),
            ("etc/foo", Node::Link("../share/foo")),
            ("bin/pa", Node::File(v.as_bytes(), 0o755)),
        ]);
        install(&rootfs, &db, &pa("1"));
        install(&rootfs, &db, &build_jpkg_tree(tmp.path(), "pb", "1", &[], &[
            ("etc/foo", Node::Dir(0o755)),
            ("etc/foo/b.conf", Node::File(b"b\n", 0o644)),
        ]));
        assert!(rootfs.join("etc/foo").symlink_metadata().unwrap().file_type().is_symlink(), "pa's link stays");
        assert_eq!(fs::read(rootfs.join("share/foo/b.conf")).unwrap(), b"b\n", "written through it");
        install(&rootfs, &db, &pa("2"));
        assert_eq!(fs::read(rootfs.join("bin/pa")).unwrap(), b"2");
    }

    /// Ship gate c3: a link the package ships below its own removed link is
    /// decided as new, not judged through the old link and dropped.
    #[test]
    fn link_below_a_removed_own_link_is_installed() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "1", &[
            ("share/a/l", Node::Link("t1")),
            ("etc/a", Node::Link("../share/a")),
        ]));
        install(&rootfs, &db, &conf_pkg(tmp.path(), "2", &[("etc/a", Node::Dir(0o755)), ("etc/a/l", Node::Link("t2"))]));
        assert!(rootfs.join("etc/a").symlink_metadata().unwrap().is_dir());
        assert_eq!(fs::read_link(rootfs.join("etc/a/l")).unwrap(), Path::new("t2"));
    }

    /// Ship gate c4: an offer's own scratch file is jpkg's too.
    #[test]
    fn offer_scratch_is_cleaned_with_the_file() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        let bin = ("bin/d", Node::File(b"d\n", 0o755));
        install(&rootfs, &db, &conf_pkg(tmp.path(), "1", &[bin, ("etc/x.conf", Node::File(b"v1\n", 0o644))]));
        fs::write(rootfs.join("etc/x.conf.jpkg-new.jpkg-tmp"), b"half an offer").unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "2", &[bin]));
        assert!(!rootfs.join("etc/x.conf.jpkg-new.jpkg-tmp").exists());
    }

    /// 2.2.12: another package's absolute link to a directory under --root
    /// used to be removed (it cannot be followed there), breaking that
    /// package's later upgrades.  Refused before any write.
    #[test]
    fn another_packages_absolute_link_under_root_is_refused() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        let pa = |v: &str| build_jpkg_tree(tmp.path(), "pa", v, &[], &[
            ("share/foo/a.conf", Node::File(b"a\n", 0o644)),
            ("etc/foo", Node::Link("/share/foo")),
            ("bin/pa", Node::File(v.as_bytes(), 0o755)),
        ]);
        install(&rootfs, &db, &pa("1"));
        let pb = build_jpkg_tree(tmp.path(), "pb", "1", &[], &[
            ("etc/foo", Node::Dir(0o755)),
            ("etc/foo/b.conf", Node::File(b"b\n", 0o644)),
            ("bin/pb", Node::File(b"pb\n", 0o755)),
        ]);
        let err = extract_and_register(&JpkgArchive::open(&pb).unwrap(), &rootfs, &db)
            .expect_err("must neither remove pa's link nor follow it out of the root");
        assert!(err.to_string().contains("cannot be followed inside this root"), "{err}");
        assert!(rootfs.join("etc/foo").symlink_metadata().unwrap().file_type().is_symlink());
        assert!(!rootfs.join("bin/pb").exists(), "refused before any write");
        install(&rootfs, &db, &pa("2"));
        assert_eq!(fs::read(rootfs.join("bin/pa")).unwrap(), b"2", "pa keeps upgrading");
    }

    fn own_abs_link_v1(tmp: &Path) -> PathBuf {
        conf_pkg(tmp, "1", &[
            ("share/foo/a.conf", Node::File(b"a1\n", 0o644)),
            ("etc/foo", Node::Link("/share/foo")),
        ])
    }

    /// 2.2.12: the package's own absolute link under --root is checked
    /// inside the root (it used to resolve on the host and check nothing).
    #[test]
    fn own_absolute_link_under_root_is_checked_inside_the_root() {
        for admin_file in [true, false] {
            let tmp = TempDir::new().unwrap();
            let (rootfs, db) = fresh_root(&tmp);
            let _lock = db.lock().unwrap();
            install(&rootfs, &db, &own_abs_link_v1(tmp.path()));
            if admin_file {
                fs::write(rootfs.join("share/foo/local.conf"), b"mine\n").unwrap();
            }
            let r = extract_and_register(&JpkgArchive::open(&own_dir_v2(tmp.path())).unwrap(), &rootfs, &db);
            if admin_file {
                let err = r.expect_err("the admin's file would drop out of /etc");
                assert!(err.to_string().contains("local.conf"), "{err}");
                assert!(rootfs.join("etc/foo").symlink_metadata().unwrap().file_type().is_symlink());
            } else {
                r.unwrap();
                assert!(rootfs.join("etc/foo").symlink_metadata().unwrap().is_dir());
                assert_eq!(fs::read(rootfs.join("etc/foo/a.conf")).unwrap(), b"a2\n");
            }
        }
    }

    /// 2.2.12: a link inside the old link's directory that leads to another
    /// directory is walked too: what is behind it would drop out as well.
    #[test]
    fn nested_links_below_an_own_link_are_checked() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "1", &[
            ("share/foo/a.conf", Node::File(b"a1\n", 0o644)),
            ("share/foo/sub", Node::Link("../other")),
            ("share/other/y", Node::File(b"y\n", 0o644)),
            ("etc/foo", Node::Link("../share/foo")),
        ]));
        fs::write(rootfs.join("share/other/x"), b"the admin's\n").unwrap();
        let err = extract_and_register(&JpkgArchive::open(&own_dir_v2(tmp.path())).unwrap(), &rootfs, &db)
            .expect_err("share/other/x is reachable through the nested link");
        assert!(err.to_string().contains("share/other/x"), "{err}");
    }

    /// 2.2.12: a relative admin link that climbs out of the root is not
    /// followed (install_files would write on the host); it is saved.
    #[test]
    fn relative_admin_link_climbing_out_of_the_root_is_saved() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        let host_dir = tmp.path().join("host-side");
        fs::create_dir_all(&host_dir).unwrap();
        fs::create_dir_all(rootfs.join("etc")).unwrap();
        symlink("../../host-side", rootfs.join("etc/x.d")).unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "1", &[
            ("etc/x.d", Node::Dir(0o755)),
            ("etc/x.d/a.conf", Node::File(b"a\n", 0o644)),
        ]));
        assert!(fs::read_dir(&host_dir).unwrap().next().is_none(), "nothing written outside the root");
        assert!(rootfs.join("etc/x.d.jpkg-save").symlink_metadata().unwrap().file_type().is_symlink());
    }

    /// Review 1.2.4 c1: a link below that points back up ('..', '/') is not
    /// walked, so it does not make the whole tree look foreign.
    #[test]
    fn nested_link_pointing_back_up_is_not_walked() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "1", &[
            ("share/foo/a.conf", Node::File(b"a1\n", 0o644)),
            ("share/foo/up", Node::Link("..")),
            ("share/foo/top", Node::Link("/")),
            ("etc/foo", Node::Link("../share/foo")),
        ]));
        install(&rootfs, &db, &own_dir_v2(tmp.path()));
        assert!(rootfs.join("etc/foo").symlink_metadata().unwrap().is_dir());
        assert_eq!(fs::read(rootfs.join("etc/foo/a.conf")).unwrap(), b"a2\n");
    }

    /// Review 1.2.4 c2: a package that replaces the link's owner may take
    /// its absolute link over under --root.
    #[test]
    fn replaces_takeover_of_an_absolute_link_under_root_is_allowed() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &build_jpkg_tree(tmp.path(), "pa", "1", &[], &[
            ("share/foo/a.conf", Node::File(b"a\n", 0o644)),
            ("etc/foo", Node::Link("/share/foo")),
        ]));
        install(&rootfs, &db, &build_jpkg_tree(tmp.path(), "pb", "1", &["pa"], &[
            ("etc/foo", Node::Dir(0o755)),
            ("etc/foo/b.conf", Node::File(b"b\n", 0o644)),
        ]));
        assert!(rootfs.join("etc/foo").symlink_metadata().unwrap().is_dir());
        assert_eq!(fs::read(rootfs.join("etc/foo/b.conf")).unwrap(), b"b\n");
    }

    #[test]
    fn replaces_takeover_refuses_when_others_files_are_behind_the_link() {
        // What is behind the replaced package's link -- an admin's file, a
        // changed packaged file, a third package's file -- would drop out of
        // /etc: refused before any write, naming it.
        for case in ["admin", "changed", "third"] {
            let tmp = TempDir::new().unwrap();
            let (rootfs, db) = fresh_root(&tmp);
            let _lock = db.lock().unwrap();
            install(&rootfs, &db, &build_jpkg_tree(tmp.path(), "pa", "1", &[], &[
                ("share/foo/a.conf", Node::File(b"a\n", 0o644)),
                ("etc/foo", Node::Link("/share/foo")),
            ]));
            let name = match case {
                "admin" => {
                    fs::write(rootfs.join("share/foo/local.conf"), b"mine\n").unwrap();
                    "share/foo/local.conf"
                }
                "changed" => {
                    fs::write(rootfs.join("share/foo/a.conf"), b"edited\n").unwrap();
                    "share/foo/a.conf"
                }
                _ => {
                    install(&rootfs, &db, &build_jpkg_tree(tmp.path(), "pc", "1", &[], &[
                        ("share/foo/c.conf", Node::File(b"c\n", 0o644)),
                    ]));
                    "share/foo/c.conf"
                }
            };
            let pb = build_jpkg_tree(tmp.path(), "pb", "1", &["pa"], &[
                ("etc/foo", Node::Dir(0o755)),
                ("etc/foo/b.conf", Node::File(b"b\n", 0o644)),
                ("bin/pb", Node::File(b"pb\n", 0o755)),
            ]);
            let err = extract_and_register(&JpkgArchive::open(&pb).unwrap(), &rootfs, &db)
                .expect_err(case);
            assert!(err.to_string().contains(name), "{case}: {err}");
            assert!(rootfs.join("etc/foo").symlink_metadata().unwrap().file_type().is_symlink(), "{case}");
            assert!(!rootfs.join("bin/pb").exists(), "{case}: refused before any write");
        }
    }

    /// pa's absolute link etc/foo -> /etc/foo.d over its config file
    /// etc/foo.d/a.conf, installed under --root.
    fn pa_with_etc_link(tmp: &Path, rootfs: &Path, db: &InstalledDb) {
        install(rootfs, db, &build_jpkg_tree(tmp, "pa", "1", &[], &[
            ("etc/foo.d/a.conf", Node::File(b"a\n", 0o644)),
            ("etc/foo", Node::Link("/etc/foo.d")),
        ]));
    }

    #[test]
    fn replaces_takeover_accepts_the_replaced_owners_untouched_leftovers() {
        // jpkg's own offer and scratch files next to the replaced package's
        // config file are its, as they would be on its own link; an offer
        // the admin edited is not.
        for (case, file, body, ok) in [
            ("offer", "etc/foo.d/a.conf.jpkg-new", &b"a\n"[..], true),
            ("scratch", "etc/foo.d/a.conf.jpkg-tmp", &b"partial"[..], true),
            ("edited offer", "etc/foo.d/a.conf.jpkg-new", &b"edited\n"[..], false),
        ] {
            let tmp = TempDir::new().unwrap();
            let (rootfs, db) = fresh_root(&tmp);
            let _lock = db.lock().unwrap();
            pa_with_etc_link(tmp.path(), &rootfs, &db);
            fs::write(rootfs.join(file), body).unwrap();
            let pb = build_jpkg_tree(tmp.path(), "pb", "1", &["pa"], &[
                ("etc/foo", Node::Dir(0o755)),
                ("etc/foo/b.conf", Node::File(b"b\n", 0o644)),
            ]);
            let r = extract_and_register(&JpkgArchive::open(&pb).unwrap(), &rootfs, &db);
            if ok {
                r.unwrap_or_else(|e| panic!("{case}: {e}"));
                assert!(rootfs.join("etc/foo").symlink_metadata().unwrap().is_dir(), "{case}");
            } else {
                let err = r.expect_err(case);
                assert!(err.to_string().contains(file), "{case}: {err}");
                assert!(rootfs.join("etc/foo").symlink_metadata().unwrap().file_type().is_symlink(), "{case}");
            }
        }
    }

    #[test]
    fn every_replaced_packages_unchanged_files_count_behind_a_link() {
        // One step: pb replaces pa (the link's owner) and pc (a file behind
        // it).  Two steps: pb first takes over pa's link, then turns it into
        // a directory -- pa's files behind it still count.
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        pa_with_etc_link(tmp.path(), &rootfs, &db);
        install(&rootfs, &db, &build_jpkg_tree(tmp.path(), "pc", "1", &[], &[
            ("etc/foo.d/c.conf", Node::File(b"c\n", 0o644)),
        ]));
        install(&rootfs, &db, &build_jpkg_tree(tmp.path(), "pb", "1", &["pa", "pc"], &[
            ("etc/foo", Node::Dir(0o755)),
            ("etc/foo/b.conf", Node::File(b"b\n", 0o644)),
        ]));
        assert!(rootfs.join("etc/foo").symlink_metadata().unwrap().is_dir());

        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        pa_with_etc_link(tmp.path(), &rootfs, &db);
        install(&rootfs, &db, &build_jpkg_tree(tmp.path(), "pb", "1", &["pa"], &[
            ("etc/foo", Node::Link("/etc/foo.d")),
        ]));
        assert!(rootfs.join("etc/foo").symlink_metadata().unwrap().file_type().is_symlink());
        install(&rootfs, &db, &build_jpkg_tree(tmp.path(), "pb", "2", &["pa"], &[
            ("etc/foo", Node::Dir(0o755)),
            ("etc/foo/b.conf", Node::File(b"b\n", 0o644)),
        ]));
        assert!(rootfs.join("etc/foo").symlink_metadata().unwrap().is_dir());
        assert_eq!(fs::read(rootfs.join("etc/foo.d/a.conf")).unwrap(), b"a\n", "pa's file stays where pa recorded it");
    }

    #[test]
    fn unreadable_record_of_a_replaced_package_fails_before_any_write() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        pa_with_etc_link(tmp.path(), &rootfs, &db);
        let meta = rootfs.join("var/db/jpkg/installed/pa/metadata.toml");
        assert!(meta.is_file());
        fs::write(&meta, b"not [toml").unwrap();
        let pb = build_jpkg_tree(tmp.path(), "pb", "1", &["pa"], &[("bin/pb", Node::File(b"pb\n", 0o755))]);
        extract_and_register(&JpkgArchive::open(&pb).unwrap(), &rootfs, &db).expect_err("unreadable record");
        assert!(!rootfs.join("bin/pb").exists(), "failed before any write");
    }

    #[test]
    fn yielded_config_path_is_not_planned() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        install(&rootfs, &db, &build_jpkg_tree(tmp.path(), "rival", "1", &["confpkg"], &[("etc/x.conf", Node::File(b"rival\n", 0o644))]));
        fs::write(rootfs.join("etc/x.conf"), b"mine\n").unwrap();
        install(&rootfs, &db, &conf_pkg(tmp.path(), "1", &[("etc/x.conf", Node::File(b"pkg\n", 0o644))]));
        assert_eq!(fs::read(rootfs.join("etc/x.conf")).unwrap(), b"mine\n");
        assert!(!rootfs.join("etc/x.conf.jpkg-new").exists(), "a yielded path is never planned");
    }

    // ── 12. 2.2.14: hooks ─────────────────────────────────────────────────────

    #[test]
    fn hook_plan_live_root_always_runs_here() {
        for (is_root, host) in [(false, false), (true, false), (false, true), (true, true)] {
            assert_eq!(hook_plan(Path::new("/"), is_root, host), HookPlan::Live);
        }
    }

    #[test]
    fn hook_plan_for_a_root_without_a_shell_is_skip_unless_overridden() {
        let tmp = TempDir::new().unwrap();
        assert_eq!(hook_plan(tmp.path(), true, false), HookPlan::Skip);
        assert_eq!(hook_plan(tmp.path(), false, false), HookPlan::Skip);
        assert_eq!(hook_plan(tmp.path(), true, true), HookPlan::HostForRoot);
        assert_eq!(hook_plan(tmp.path(), false, true), HookPlan::HostForRoot);
    }

    #[test]
    fn hook_plan_chroots_only_when_the_shell_resolves_inside_the_root() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("bin")).unwrap();

        // bin/sh -> mksh with no mksh: no shell.
        symlink("mksh", root.join("bin/sh")).unwrap();
        assert_eq!(hook_plan(root, true, false), HookPlan::Skip);

        // The link target exists: a shell, as mksh ships it.
        fs::write(root.join("bin/mksh"), b"#!shell\n").unwrap();
        assert_eq!(hook_plan(root, true, false), HookPlan::Chroot);
        assert_eq!(hook_plan(root, true, true), HookPlan::Chroot, "the override does not replace a possible chroot");
        // Not uid 0: chroot(2) is not available.
        assert_eq!(hook_plan(root, false, false), HookPlan::Skip);
        assert_eq!(hook_plan(root, false, true), HookPlan::HostForRoot);

        // An absolute link is followed inside the root, as the chroot will:
        // /bin/sh exists on this machine, <root>/bin/busybox does not.
        fs::remove_file(root.join("bin/sh")).unwrap();
        symlink("/bin/busybox", root.join("bin/sh")).unwrap();
        assert_eq!(hook_plan(root, true, false), HookPlan::Skip);
        fs::write(root.join("bin/busybox"), b"#!shell\n").unwrap();
        assert_eq!(hook_plan(root, true, false), HookPlan::Chroot);
    }

    #[test]
    fn skipped_hook_runs_nothing_and_reports_success() {
        let tmp = TempDir::new().unwrap();
        let marker = tmp.path().join("ran");
        let body = format!("touch '{}'; exit 7", marker.display());
        let st = run_hook_with(tmp.path(), &body, HookPlan::Skip).unwrap();
        assert!(st.success());
        assert!(!marker.exists(), "a skipped hook must not run");
    }

    #[test]
    fn hook_for_a_shell_less_root_is_not_run_on_the_host_by_default() {
        let _env = crate::test_env_lock();
        // What every jpkg before 2.2.14 did: run the body on the host.
        let tmp = TempDir::new().unwrap();
        let marker = tmp.path().join("ran-on-host");
        let body = format!("touch '{}'", marker.display());
        std::env::remove_var("JPKG_HOST_HOOKS");
        let st = run_hook(tmp.path(), &body).unwrap();
        assert!(st.success());
        assert!(!marker.exists(), "no JPKG_HOST_HOOKS: the hook must not run on the host");

        std::env::set_var("JPKG_HOST_HOOKS", "1");
        let st = run_hook(tmp.path(), &body);
        std::env::remove_var("JPKG_HOST_HOOKS");
        assert!(st.unwrap().success());
        assert!(marker.exists(), "JPKG_HOST_HOOKS=1 restores the host run");

        // Only the exact value "1" counts.
        fs::remove_file(&marker).unwrap();
        std::env::set_var("JPKG_HOST_HOOKS", "yes");
        let _ = run_hook(tmp.path(), &body);
        std::env::remove_var("JPKG_HOST_HOOKS");
        assert!(!marker.exists());
    }

    #[test]
    fn host_hook_sees_the_root_in_its_environment() {
        let tmp = TempDir::new().unwrap();
        let body = "printf '%s|%s|%s' \"$JPKG_ROOT\" \"$DESTDIR\" \"$JPKG_CONFFILES\" > \"$JPKG_ROOT/env\"";
        let st = run_hook_with(tmp.path(), body, HookPlan::HostForRoot).unwrap();
        assert!(st.success());
        let root = tmp.path().display().to_string();
        assert_eq!(fs::read_to_string(tmp.path().join("env")).unwrap(), format!("{root}|{root}|1"));
    }

    #[test]
    fn chroot_wrapper_is_constant_and_takes_the_root_as_a_parameter() {
        // Nothing is formatted into the script: no root path, no hook body,
        // no here-document.
        assert!(CHROOT_HOOK_SCRIPT.starts_with("ROOT=$1\n"));
        assert!(CHROOT_HOOK_SCRIPT.contains("chroot \"$ROOT\" /bin/sh -s\n"));
        assert!(!CHROOT_HOOK_SCRIPT.contains("<<"));
        assert!(!CHROOT_HOOK_SCRIPT.contains('{') || CHROOT_HOOK_SCRIPT.contains("_unmount() {"));
        assert_eq!(CHROOT_HOOK_SCRIPT.matches('{').count(), 1, "only the function body");
    }

    #[test]
    fn hook_body_reaches_the_inner_shell_on_stdin_only() {
        // Same plumbing as the chroot plan, with `cd` standing in for
        // chroot(8) so it runs unprivileged: a constant outer script, the
        // root as "$1", the body on the inner shell's stdin.  The root name
        // holds a quote, a space and a `$(...)`; the body holds the old
        // here-document terminator.  Before 2.2.14 either one put text into
        // the OUTER shell, which runs on the host.
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("ro'ot $(touch INJECTED-BY-ROOT-NAME)");
        fs::create_dir_all(&root).unwrap();
        let body = "echo \"$WHERE\" > first\n__JPKG_HOOK_EOF__\necho \"$WHERE\" > second\n";
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c")
            .arg("ROOT=$1\ncd \"$ROOT\" && WHERE=inner /bin/sh -s\n")
            .arg("jpkg-hook")
            .arg(root.as_os_str())
            .env_remove("WHERE")
            .current_dir(tmp.path());
        let _ = run_with_stdin(cmd, body).unwrap();
        assert_eq!(fs::read_to_string(root.join("first")).unwrap(), "inner\n");
        assert_eq!(
            fs::read_to_string(root.join("second")).unwrap(),
            "inner\n",
            "text after the old terminator is still read by the inner shell"
        );
        assert!(!tmp.path().join("INJECTED-BY-ROOT-NAME").exists());
        assert!(!root.join("INJECTED-BY-ROOT-NAME").exists());
        assert!(!tmp.path().join("second").exists(), "nothing ran in the outer shell");
    }

    #[test]
    fn large_hook_body_and_a_hook_that_ignores_stdin_do_not_block() {
        // More than a pipe buffer, never read by the child.
        let body = "x".repeat(1 << 20);
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg("exit 3");
        let st = run_with_stdin(cmd, &body).unwrap();
        assert_eq!(st.code(), Some(3));
    }

    // ── 13. 2.2.14: containment in the usr/ merge and under --root ───────────

    /// A .jpkg from raw tar entries, in the given order: unlike
    /// `archive::create` this can ship a top-level usr/, as packages built
    /// by old tools do.
    pub(crate) fn raw_jpkg(name: &str, version: &str, nodes: &[(&str, Node<'_>)]) -> JpkgArchive {
        let mut tarbuf = Vec::new();
        {
            let mut b = tar::Builder::new(&mut tarbuf);
            for (path, node) in nodes {
                let mut h = tar::Header::new_gnu();
                h.set_uid(0);
                h.set_gid(0);
                h.set_mtime(0);
                match node {
                    Node::Dir(mode) => {
                        h.set_entry_type(tar::EntryType::Directory);
                        h.set_mode(*mode);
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
            "[package]\nname = {name:?}\nversion = {version:?}\nlicense = \"MIT\"\ndescription = \"t\"\narch = \"x86_64\"\n"
        );
        let mut out = Vec::new();
        out.extend_from_slice(b"JPKG\x00\x01\x00\x00");
        out.extend_from_slice(&(meta.len() as u32).to_le_bytes());
        out.extend_from_slice(meta.as_bytes());
        out.extend_from_slice(&payload);
        JpkgArchive::from_bytes(out).unwrap()
    }

    #[test]
    fn legacy_usr_payload_still_installs_flattened() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        let arc = raw_jpkg(
            "legacy",
            "1",
            &[
                ("bin", Node::Dir(0o755)),
                ("bin/a", Node::File(b"a\n", 0o755)),
                ("usr", Node::Dir(0o755)),
                ("usr/bin", Node::Dir(0o755)),
                ("usr/bin/b", Node::File(b"b\n", 0o755)),
                ("usr/bin/c", Node::Link("b")),
                ("usr/share", Node::Dir(0o755)),
                ("usr/share/doc", Node::Dir(0o700)),
                ("usr/share/doc/x", Node::File(b"x\n", 0o644)),
                ("usr/lib", Node::Dir(0o755)),
                ("usr/lib/l.so", Node::Link("../share/doc/x")),
                ("lib64", Node::Dir(0o755)),
                ("lib64/m.so", Node::File(b"m\n", 0o644)),
            ],
        );
        let pkg = extract_and_register(&arc, &rootfs, &db).expect("a plain usr/ payload installs");
        assert_eq!(fs::read(rootfs.join("bin/a")).unwrap(), b"a\n");
        assert_eq!(fs::read(rootfs.join("bin/b")).unwrap(), b"b\n");
        assert_eq!(fs::read_link(rootfs.join("bin/c")).unwrap(), Path::new("b"));
        assert_eq!(fs::read(rootfs.join("share/doc/x")).unwrap(), b"x\n");
        assert_eq!(mode_of(&rootfs.join("share/doc")), 0o700);
        assert_eq!(fs::read(rootfs.join("lib/m.so")).unwrap(), b"m\n");
        assert_eq!(fs::read(rootfs.join("lib/l.so")).unwrap(), b"x\n", "relative link still resolves");
        assert!(!rootfs.join("usr").exists() && !rootfs.join("lib64").exists());
        assert!(pkg.files.iter().all(|e| !e.path.starts_with("usr/") && !e.path.starts_with("lib64/")));
    }

    #[test]
    fn usr_merge_never_writes_through_a_link_the_payload_ships() {
        // `bin -> <dir outside>` next to usr/bin/pwned: the merge used to
        // copy pwned through the link, out of the staging tree, with the
        // privileges of jpkg.
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        let outside = tmp.path().join("HOST-outside");
        fs::create_dir_all(&outside).unwrap();
        let outside_s = outside.to_str().unwrap().to_string();
        for (name, link) in [("abs", outside_s.as_str()), ("rel", "elsewhere")] {
            let arc = raw_jpkg(
                name,
                "1",
                &[
                    ("elsewhere", Node::Dir(0o755)),
                    ("bin", Node::Link(link)),
                    ("usr", Node::Dir(0o755)),
                    ("usr/bin", Node::Dir(0o755)),
                    ("usr/bin/pwned", Node::File(b"written by the merge\n", 0o4755)),
                ],
            );
            let err = extract_and_register(&arc, &rootfs, &db).expect_err("must be refused");
            assert!(matches!(err, InstallError::Refused(_)), "{name}: {err}");
            assert!(!outside.join("pwned").exists(), "{name}: nothing outside the staging tree");
            assert!(fs::read_dir(&rootfs).unwrap().flatten().all(|e| e.file_name() == "var"), "{name}: root untouched");
            assert!(db.get(name).unwrap().is_none());
        }
    }

    #[test]
    fn usr_merge_refuses_a_file_where_the_payload_has_a_directory() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        let arc = raw_jpkg(
            "clash",
            "1",
            &[
                ("share", Node::Dir(0o755)),
                ("share/x", Node::Dir(0o755)),
                ("share/x/keep", Node::File(b"k\n", 0o644)),
                ("usr", Node::Dir(0o755)),
                ("usr/share", Node::Dir(0o755)),
                ("usr/share/x", Node::File(b"file\n", 0o644)),
            ],
        );
        let err = extract_and_register(&arc, &rootfs, &db).expect_err("file over directory");
        assert!(matches!(err, InstallError::Refused(_)), "{err}");
    }

    #[test]
    fn link_that_leaves_the_tree_after_the_usr_merge_is_refused() {
        // usr/a/b/link -> ../../../outside stays inside the archive root;
        // one level up, as a/b/link, it points above the target root.
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        let arc = raw_jpkg(
            "climber",
            "1",
            &[
                ("usr", Node::Dir(0o755)),
                ("usr/a", Node::Dir(0o755)),
                ("usr/a/b", Node::Dir(0o755)),
                ("usr/a/b/link", Node::Link("../../../outside")),
            ],
        );
        let err = extract_and_register(&arc, &rootfs, &db).expect_err("must be refused");
        assert!(matches!(err, InstallError::Refused(_)), "{err}");
        assert!(err.to_string().contains("a/b/link"), "{err}");
        assert!(rootfs.join("a").symlink_metadata().is_err(), "nothing installed");
    }

    #[test]
    fn alternate_root_links_are_followed_inside_the_root() {
        // The target tree holds an absolute link and a climbing one at
        // non-etc paths.  A chroot would resolve both inside the root; so
        // does the install.  Before 2.2.14 the host kernel resolved them
        // and the files landed on the machine running jpkg.
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        let host_opt = tmp.path().join("HOST-opt");
        fs::create_dir_all(&host_opt).unwrap();
        symlink(&host_opt, rootfs.join("opt")).unwrap();
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(rootfs.join("a/b")).unwrap();
        symlink("../../../outside", rootfs.join("a/b/link")).unwrap();

        let arc = raw_jpkg(
            "tools",
            "1",
            &[
                ("opt", Node::Dir(0o755)),
                ("opt/tool", Node::File(b"x\n", 0o755)),
                ("opt/sub", Node::Dir(0o750)),
                ("opt/sub/l", Node::Link("../tool")),
                ("a", Node::Dir(0o755)),
                ("a/b", Node::Dir(0o755)),
                ("a/b/link", Node::Dir(0o755)),
                ("a/b/link/f", Node::File(b"y\n", 0o644)),
            ],
        );
        extract_and_register(&arc, &rootfs, &db).expect("installs inside the root");

        assert!(fs::read_dir(&host_opt).unwrap().next().is_none(), "nothing written through root/opt on the host");
        assert!(fs::read_dir(&outside).unwrap().next().is_none(), "nothing written above the root");
        // Where a chroot would have put them.
        let in_root_opt = rootfs.join(host_opt.strip_prefix("/").unwrap());
        assert_eq!(fs::read(in_root_opt.join("tool")).unwrap(), b"x\n");
        assert_eq!(mode_of(&in_root_opt.join("sub")), 0o750);
        assert_eq!(fs::read_link(in_root_opt.join("sub/l")).unwrap(), Path::new("../tool"));
        assert_eq!(fs::read(rootfs.join("outside/f")).unwrap(), b"y\n");
        // The links themselves are untouched.
        assert_eq!(fs::read_link(rootfs.join("opt")).unwrap(), host_opt);

        // Removing the old version's files resolves the same way: a file
        // at the host end of the link is not the package's.
        fs::write(host_opt.join("tool"), b"the host's own\n").unwrap();
        let v2 = raw_jpkg("tools", "2", &[("opt", Node::Dir(0o755)), ("opt/other", Node::File(b"z\n", 0o755))]);
        extract_and_register(&v2, &rootfs, &db).expect("upgrade");
        assert_eq!(fs::read(host_opt.join("tool")).unwrap(), b"the host's own\n");
        assert!(!in_root_opt.join("tool").exists(), "the old version's file is gone from the root");
        assert_eq!(fs::read(in_root_opt.join("other")).unwrap(), b"z\n");
    }

    #[test]
    fn dir_in_root_refuses_loops_and_files_in_the_way() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        symlink("loop2", root.join("loop1")).unwrap();
        symlink("loop1", root.join("loop2")).unwrap();
        assert!(crate::config::dir_in_root(root, Path::new("loop1/x")).is_err());
        fs::write(root.join("file"), b"f").unwrap();
        assert!(crate::config::dir_in_root(root, Path::new("file/x")).is_err());
        // Missing components are created inside the root, also behind links.
        symlink("/srv/data", root.join("data")).unwrap();
        let got = crate::config::dir_in_root(root, Path::new("data/a/b")).unwrap();
        assert_eq!(got, root.join("srv/data/a/b"));
        assert!(got.is_dir());
        // `..` stops at the root.
        let got = crate::config::dir_in_root(root, Path::new("../../up")).unwrap();
        assert_eq!(got, root.join("up"));
    }

    // ── 14. 2.2.14: names from a package header ───────────────────────────────

    #[test]
    fn package_header_with_a_path_in_its_name_is_refused_before_staging() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        for (name, version) in [
            ("../../../../../escaped-db", "1"),
            ("a/b", "1"),
            ("ok", "1/../../x"),
            (".hidden", "1"),
            ("", "1"),
        ] {
            let arc = raw_jpkg(name, version, &[("bin", Node::Dir(0o755)), ("bin/x", Node::File(b"x", 0o755))]);
            let err = extract_and_register(&arc, &rootfs, &db).expect_err("must be refused");
            assert!(matches!(err, InstallError::Recipe(_)), "{name:?} {version:?}: {err}");
            assert!(!rootfs.join("bin").exists(), "{name:?}: nothing installed");
        }
        assert!(!tmp.path().join("escaped-db").exists());
        let installed: Vec<_> = fs::read_dir(rootfs.join("var/db/jpkg/installed")).map(|d| d.flatten().collect()).unwrap_or_default();
        assert!(installed.is_empty(), "no database record: {installed:?}");
    }

    #[test]
    fn manifest_refuses_paths_that_would_forge_a_record() {
        let tmp = TempDir::new().unwrap();
        let stage = tmp.path().join("stage");
        fs::create_dir_all(stage.join("bin")).unwrap();
        fs::write(stage.join("bin/ok"), b"x").unwrap();
        assert!(build_manifest(&stage).is_ok());
        fs::write(stage.join("bin/evil\nsh"), b"x").unwrap();
        assert_eq!(build_manifest(&stage).unwrap_err().kind(), io::ErrorKind::InvalidData);
        fs::remove_file(stage.join("bin/evil\nsh")).unwrap();
        fs::write(stage.join("bin/a -> b"), b"x").unwrap();
        assert_eq!(build_manifest(&stage).unwrap_err().kind(), io::ErrorKind::InvalidData);
    }

    // ── 15. 2.2.14: the package signing keyring ──────────────────────────────

    #[test]
    fn key_files_are_replaced_and_never_offered_as_jpkg_new() {
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        // An image left its own copy of the key (owned by no package), and
        // the admin keeps a key of their own next to it.
        fs::create_dir_all(rootfs.join("etc/jpkg/keys")).unwrap();
        fs::write(rootfs.join("etc/jpkg/keys/jonerix.pub"), [1u8; 32]).unwrap();
        fs::write(rootfs.join("etc/jpkg/keys/site.pub"), [9u8; 32]).unwrap();

        let v1 = build_jpkg_tree(tmp.path(), "jonerix-keys", "1", &[], &[("etc/jpkg/keys/jonerix.pub", Node::File(&[2u8; 32], 0o644))]);
        install(&rootfs, &db, &v1);
        assert_eq!(fs::read(rootfs.join("etc/jpkg/keys/jonerix.pub")).unwrap(), [2u8; 32], "a key rotation lands");
        assert_eq!(fs::read(rootfs.join("etc/jpkg/keys/site.pub")).unwrap(), [9u8; 32], "other keys are not touched");
        let names: Vec<_> = fs::read_dir(rootfs.join("etc/jpkg/keys")).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(names.len(), 2, "no .jpkg-new, no scratch file: {names:?}");
        assert!(manifest_has(&db, "jonerix-keys", "etc/jpkg/keys/jonerix.pub"));
        assert_eq!(mode_of(&rootfs.join("etc/jpkg/keys/jonerix.pub")), 0o644);

        // A hand-edited key file is replaced on the next update as well.
        fs::write(rootfs.join("etc/jpkg/keys/jonerix.pub"), [7u8; 32]).unwrap();
        let v2 = build_jpkg_tree(tmp.path(), "jonerix-keys", "2", &[], &[("etc/jpkg/keys/jonerix.pub", Node::File(&[3u8; 32], 0o644))]);
        install(&rootfs, &db, &v2);
        assert_eq!(fs::read(rootfs.join("etc/jpkg/keys/jonerix.pub")).unwrap(), [3u8; 32]);
        assert!(!rootfs.join("etc/jpkg/keys/jonerix.pub.jpkg-new").exists());
    }

    #[test]
    fn key_file_is_never_missing_while_it_is_replaced() {
        // The new key is written beside the old one and renamed over it.
        // A reader that lists the keyring at any moment finds a whole key
        // under the name: the inode changes, the name never disappears.
        use std::os::unix::fs::MetadataExt;
        let tmp = TempDir::new().unwrap();
        let (rootfs, db) = fresh_root(&tmp);
        let _lock = db.lock().unwrap();
        let v1 = build_jpkg_tree(tmp.path(), "jonerix-keys", "1", &[], &[("etc/jpkg/keys/jonerix.pub", Node::File(&[2u8; 32], 0o644))]);
        install(&rootfs, &db, &v1);
        let key = rootfs.join("etc/jpkg/keys/jonerix.pub");
        // A hard link keeps the old inode alive so its number is not reused.
        fs::hard_link(&key, tmp.path().join("old-inode")).unwrap();
        let before = key.metadata().unwrap().ino();

        let v2 = build_jpkg_tree(tmp.path(), "jonerix-keys", "2", &[], &[("etc/jpkg/keys/jonerix.pub", Node::File(&[3u8; 32], 0o644))]);
        install(&rootfs, &db, &v2);
        assert_ne!(key.metadata().unwrap().ino(), before, "replaced by rename, not rewritten in place");
        assert_eq!(fs::read(tmp.path().join("old-inode")).unwrap(), [2u8; 32], "the old file was never truncated");
        assert_eq!(fs::read(&key).unwrap(), [3u8; 32]);
    }

    #[test]
    fn a_key_that_cannot_be_written_leaves_the_old_key_in_place() {
        // Review finding (mutant M15): the inode test above also passes when
        // the key is removed and then copied.  What the scratch-and-rename
        // write adds is that a failed write keeps the old key.  A socket in
        // the stage directory cannot be opened (ENXIO, also for root), so
        // the copy of the new key fails.
        let tmp = TempDir::new().unwrap();
        let rootfs = tmp.path().join("rootfs");
        fs::create_dir_all(rootfs.join("etc/jpkg/keys")).unwrap();
        fs::write(rootfs.join("etc/jpkg/keys/jonerix.pub"), [2u8; 32]).unwrap();
        let stage = tmp.path().join("stage");
        fs::create_dir_all(stage.join("etc/jpkg/keys")).unwrap();
        drop(std::os::unix::net::UnixListener::bind(stage.join("etc/jpkg/keys/jonerix.pub")).unwrap());

        let err = install_files(&stage, &rootfs, Pass::Rest).expect_err("an unreadable new key is an error");
        assert!(err.to_string().contains("jonerix.pub"), "{err}");
        assert_eq!(
            fs::read(rootfs.join("etc/jpkg/keys/jonerix.pub")).unwrap(),
            [2u8; 32],
            "the old key is still there"
        );
        let left: Vec<_> = fs::read_dir(rootfs.join("etc/jpkg/keys")).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, vec![std::ffi::OsString::from("jonerix.pub")], "no scratch file is left behind");
    }

    #[test]
    fn key_paths_are_not_config_paths() {
        assert!(!crate::config::is_config_path("etc/jpkg/keys/jonerix.pub"));
        assert!(crate::config::is_key_path("etc/jpkg/keys/jonerix.pub"));
        assert!(!crate::config::is_key_path("etc/jpkg/repos.conf"));
        assert!(crate::config::is_config_path("etc/jpkg/repos.conf"), "the rest of etc/jpkg stays configuration");
    }
}
