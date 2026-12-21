//! Safe updates of /etc/passwd-style files.
//!
//! Two locks keep writers of `/etc/passwd` apart, and chsh takes both:
//!
//! - An exclusive record lock (fcntl(2)) on `.pwd.lock` in the file's
//!   directory: `/etc/.pwd.lock`, the file lckpwdf(3) locks. The kernel
//!   enforces it and drops it when its holder exits, however it exits, so
//!   it cannot go stale and needs no takeover. It keeps every chsh apart
//!   from every other one.
//! - `/etc/passwd.lock`, the lock the shadow tools (useradd, usermod,
//!   passwd, vipw ...) take: a file holding the owner's PID, created by
//!   hard-linking a private file `/etc/passwd.<pid>` to that name. link(2)
//!   fails if the name exists, so only one writer can hold it. A lock whose
//!   owner no longer exists is stale. It is taken over by swapping our own
//!   file in with one atomic renameat2(RENAME_EXCHANGE), so the name is
//!   never free for a moment, and then checking that the file swapped out
//!   is the stale one that was examined. If the lock changed hands in
//!   between, the new holder's file is swapped back.
//!
//! The new contents go to a file whose name is private to this process.
//! Right before that file is renamed over the old one, the lock is checked
//! again: if `/etc/passwd.lock` is no longer our file, nothing is renamed.
//! Readers see the old file or the new one, never a partial one, and the
//! previous contents stay available as `/etc/passwd-`.

use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{fchown, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// O_NOFOLLOW (asm-generic/fcntl.h differs by architecture).
#[cfg(target_arch = "aarch64")]
const O_NOFOLLOW: i32 = 0o100000;
#[cfg(not(target_arch = "aarch64"))]
const O_NOFOLLOW: i32 = 0o400000;

const ENOSYS: i32 = 38;
const EINVAL: i32 = 22;

/// How long to wait for the locks in all: fifteen seconds, the patience
/// the other passwd writers have.
pub const LOCK_PATIENCE: Duration = Duration::from_secs(15);
/// How often a busy lock is tried again.
const POLL: Duration = Duration::from_millis(10);

/// Device and inode: which file a name refers to. An inode number can be
/// given to a new file once the old one is gone, so an `Id` is only
/// compared while a descriptor keeps its file in existence.
type Id = (u64, u64);

fn identity(m: &fs::Metadata) -> Id {
    (m.dev(), m.ino())
}

/// A held lock. Dropping it releases the lock.
#[derive(Debug)]
pub struct Lock {
    path: String,
    id: Id,
    // Our lock file, kept open so that its inode number cannot pass to a
    // file somebody else puts in its place.
    _file: File,
    // Declared last: closed after `drop` has removed the lock file, which
    // releases the record lock last.
    _guard: File,
}

impl Lock {
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Ok while the lock file is still the file this lock created.
    pub fn verify(&self) -> io::Result<()> {
        match fs::symlink_metadata(&self.path) {
            Ok(m) if identity(&m) == self.id => Ok(()),
            Ok(_) => Err(io::Error::other(format!("{} was replaced by another writer", self.path))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                Err(io::Error::other(format!("{} was removed by another writer", self.path)))
            }
            Err(e) => Err(e),
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        // A lock file that is no longer ours belongs to somebody else.
        if self.verify().is_ok() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Create a new file that must not exist yet and must not be a symlink.
fn create_private(path: &str) -> io::Result<File> {
    OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags(O_NOFOLLOW).open(path)
}

fn c_path(path: &str) -> io::Result<CString> {
    CString::new(path).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains a NUL byte"))
}

/// The file whose record lock guards `db`: `.pwd.lock` in its directory.
pub fn guard_path(db: &str) -> PathBuf {
    let dir = Path::new(db).parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    dir.join(".pwd.lock")
}

/// Take the record lock for `db`, waiting until `deadline`.
fn take_guard(db: &str, deadline: Instant) -> io::Result<File> {
    let path = guard_path(db);
    let f = OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).custom_flags(O_NOFOLLOW).open(&path)?;
    loop {
        if crate::syscall::try_write_lock(f.as_raw_fd())? {
            return Ok(f);
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                format!("{} is locked by another writer", path.display()),
            ));
        }
        std::thread::sleep(POLL);
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Attempt {
    Held(Id),
    /// Held by this process, or 0 when the lock changed hands meanwhile.
    Busy(i32),
}

/// An existing lock file, open, with its identity and owner, both read
/// through that descriptor so that they belong to the same file.
fn read_lock(lock: &str) -> io::Result<(File, Id, i32)> {
    let mut f = OpenOptions::new().read(true).custom_flags(O_NOFOLLOW).open(lock)?;
    let id = identity(&f.metadata()?);
    let mut raw = Vec::new();
    (&mut f).take(64).read_to_end(&mut raw)?;
    let text = String::from_utf8_lossy(&raw);
    let owner: i32 = text.trim_end_matches('\0').trim().parse().map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidData, format!("existing lock file {} without a valid PID", lock))
    })?;
    Ok((f, id, owner))
}

/// One attempt at `<db>.lock`. The caller holds the record lock, so no
/// other chsh is doing the same; the shadow tools may be. Returns our lock
/// file, open, with the outcome.
fn try_link_lock(db: &str) -> io::Result<(Attempt, File)> {
    let me = std::process::id();
    let mine = format!("{}.{}", db, me);
    let lock = format!("{}.lock", db);
    // A leftover from an earlier process that had our PID.
    let _ = fs::remove_file(&mine);
    let result = create_private(&mine).and_then(|mut f| {
        // The PID in decimal followed by a NUL byte, as the other writers
        // store it.
        f.write_all(format!("{}\0", me).as_bytes())?;
        f.sync_data()?;
        let ours = identity(&f.metadata()?);
        Ok((link_lock(&mine, &lock, ours)?, f))
    });
    // Our private name, or the stale lock file swapped out to it.
    let _ = fs::remove_file(&mine);
    result
}

/// Make `lock` a second name of our file `mine` (identity `ours`), taking
/// over a stale lock. `mine` stays open in the caller meanwhile.
fn link_lock(mine: &str, lock: &str, ours: Id) -> io::Result<Attempt> {
    match fs::hard_link(mine, lock) {
        Ok(()) => {
            // Our private file must now have exactly two names.
            return if fs::metadata(mine)?.nlink() == 2 {
                Ok(Attempt::Held(ours))
            } else {
                Err(io::Error::other("lock file already used"))
            };
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    // The lock exists. Whose is it? The file stays open until the
    // takeover has compared identities.
    let (_examined_file, examined, owner) = match read_lock(lock) {
        Ok(v) => v,
        // Released meanwhile: try again.
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Attempt::Busy(0)),
        Err(e) => return Err(e),
    };
    if crate::syscall::process_exists(owner) {
        return Ok(Attempt::Busy(owner));
    }
    take_over(mine, lock, ours, examined)
}

/// Replace the stale lock file `stale` at `lock` with our file `mine`.
/// Afterwards `mine` names whatever is not in use; the caller removes it.
fn take_over(mine: &str, lock: &str, ours: Id, stale: Id) -> io::Result<Attempt> {
    let (m, l) = (c_path(mine)?, c_path(lock)?);
    match crate::syscall::exchange(&m, &l) {
        Ok(()) => {}
        Err(e) if matches!(e.raw_os_error(), Some(EINVAL) | Some(ENOSYS)) => {
            return take_over_by_rename(mine, lock, ours, stale)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Attempt::Busy(0)),
        Err(e) => return Err(e),
    }
    // `mine` now names the file that was the lock.
    if identity(&fs::symlink_metadata(mine)?) == stale {
        return held_if_ours(lock, ours);
    }
    // The lock changed hands after it was examined: give the new holder's
    // file its name back.
    match crate::syscall::exchange(&m, &l) {
        Ok(()) => Ok(Attempt::Busy(0)),
        // Its holder has released it, removing our file in its place: the
        // lock is free, and `mine` is the holder's old file.
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Attempt::Busy(0)),
        Err(e) => Err(e),
    }
}

/// `take_over` for file systems without RENAME_EXCHANGE: move the lock
/// aside, and put it back unless it is the stale file.
fn take_over_by_rename(mine: &str, lock: &str, ours: Id, stale: Id) -> io::Result<Attempt> {
    let aside = format!("{}.stale", mine);
    let _ = fs::remove_file(&aside);
    match fs::rename(lock, &aside) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Attempt::Busy(0)),
        Err(e) => return Err(e),
    }
    let moved = fs::symlink_metadata(&aside).map(|m| identity(&m));
    if moved.as_ref().ok() != Some(&stale) {
        let back = fs::hard_link(&aside, lock);
        let _ = fs::remove_file(&aside);
        moved?;
        return match back {
            Ok(()) => Ok(Attempt::Busy(0)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(Attempt::Busy(0)),
            Err(e) => Err(e),
        };
    }
    let _ = fs::remove_file(&aside);
    match fs::hard_link(mine, lock) {
        Ok(()) => held_if_ours(lock, ours),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(Attempt::Busy(0)),
        Err(e) => Err(e),
    }
}

fn held_if_ours(lock: &str, ours: Id) -> io::Result<Attempt> {
    if identity(&fs::symlink_metadata(lock)?) == ours {
        Ok(Attempt::Held(ours))
    } else {
        Ok(Attempt::Busy(0))
    }
}

/// Take the locks for `db` (for example "/etc/passwd"), waiting up to
/// `patience` for other writers to finish.
pub fn lock(db: &str, patience: Duration) -> io::Result<Lock> {
    let deadline = Instant::now() + patience;
    let guard = take_guard(db, deadline)?;
    let mut owner = 0;
    loop {
        match try_link_lock(db)? {
            (Attempt::Held(id), file) => {
                return Ok(Lock { path: format!("{}.lock", db), id, _file: file, _guard: guard })
            }
            (Attempt::Busy(pid), _) if pid > 0 => owner = pid,
            (Attempt::Busy(_), _) => {}
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(POLL);
    }
    let by = if owner > 0 { format!("process {}", owner) } else { "another writer".to_string() };
    Err(io::Error::new(io::ErrorKind::WouldBlock, format!("{}.lock is held by {}", db, by)))
}

/// Replace `path` with `data` atomically, keeping its owner and mode.
/// With `backup`, the previous file stays reachable as `<path>-`.
/// With `held`, the lock is checked again right before each rename, and
/// nothing is renamed once it is no longer ours.
pub fn replace(path: &str, data: &[u8], backup: bool, held: Option<&Lock>) -> io::Result<()> {
    let old = fs::metadata(path).ok();
    let me = std::process::id();
    // Names private to this process: a temporary file of another writer
    // (shadow's `<path>+`, say) is never touched.
    let tmp = format!("{}+{}", path, me);
    let bak_tmp = format!("{}-+{}", path, me);
    // Leftovers from an earlier process that had our PID.
    let _ = fs::remove_file(&tmp);
    let _ = fs::remove_file(&bak_tmp);
    let still_ours = || held.map_or(Ok(()), |l| l.verify());
    let result = (|| {
        let mut f = create_private(&tmp)?;
        f.write_all(data)?;
        match &old {
            Some(m) => {
                fchown(&f, Some(m.uid()), Some(m.gid()))?;
                f.set_permissions(fs::Permissions::from_mode(m.mode() & 0o7777))?;
            }
            None => f.set_permissions(fs::Permissions::from_mode(0o644))?,
        }
        f.sync_all()?;
        drop(f);
        if backup && old.is_some() {
            // A second name for the old file; it survives the rename below.
            if fs::hard_link(path, &bak_tmp).is_err() {
                fs::copy(path, &bak_tmp)?;
            }
            still_ours()?;
            fs::rename(&bak_tmp, format!("{}-", path))?;
        }
        still_ours()?;
        fs::rename(&tmp, path)?;
        // Make the rename itself durable.
        if let Some(dir) = Path::new(path).parent() {
            let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
            if let Ok(d) = File::open(dir) {
                let _ = d.sync_all();
            }
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
        let _ = fs::remove_file(&bak_tmp);
    }
    result
}

/// One line of a passwd file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub raw: String,
    pub name: String,
    pub uid: Option<u32>,
    pub shell: String,
}

/// Split passwd text into entries. Lines that are not entries (comments,
/// NIS markers, malformed lines) are kept verbatim so that a rewrite
/// never drops anything.
pub fn parse(text: &str) -> Vec<Entry> {
    text.lines()
        .map(|line| {
            let f: Vec<&str> = line.split(':').collect();
            Entry {
                raw: line.to_string(),
                name: f.first().copied().unwrap_or("").to_string(),
                uid: f.get(2).and_then(|s| s.parse().ok()),
                shell: f.get(6).copied().unwrap_or("").to_string(),
            }
        })
        .collect()
}

/// The text of a passwd file in which `user`'s shell is `shell` and
/// every other line is unchanged.
pub fn with_shell(text: &str, user: &str, shell: &str) -> io::Result<String> {
    if user.is_empty() || shell.contains([':', '\n', '\r', '\0']) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid user or shell"));
    }
    let mut out = String::with_capacity(text.len() + shell.len());
    let mut changed = false;
    for line in text.lines() {
        let mut f: Vec<&str> = line.split(':').collect();
        // Only the first entry for a name counts, as for every lookup.
        if !changed && f[0] == user && !line.starts_with('#') {
            if f.len() != 7 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, format!("malformed passwd entry for {}", user)));
            }
            f[6] = shell;
            out.push_str(&f.join(":"));
            changed = true;
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    if !changed {
        return Err(io::Error::new(io::ErrorKind::NotFound, format!("user '{}' not found", user)));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASSWD: &str = "root:x:0:0:root:/root:/bin/mksh\n# a comment\nalice:x:1000:1000:Alice,,,:/home/alice:/bin/sh\n+::::::\nbob:x:1001:1001::/home/bob:/bin/sh\n";

    #[test]
    fn only_the_named_entry_changes() {
        let out = with_shell(PASSWD, "alice", "/bin/zsh").unwrap();
        assert_eq!(out, PASSWD.replace("/home/alice:/bin/sh", "/home/alice:/bin/zsh"));
        // Every other line, including the comment and the NIS marker, is byte-identical.
        assert_eq!(out.lines().count(), PASSWD.lines().count());
    }

    #[test]
    fn refuses_what_it_cannot_do_exactly() {
        assert_eq!(with_shell(PASSWD, "carol", "/bin/sh").unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(with_shell(PASSWD, "alice", "/bin/sh:evil").unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(with_shell(PASSWD, "alice", "/bin/sh\nroot2::0:0::/:/bin/sh").unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(with_shell("alice:x:1000\n", "alice", "/bin/sh").unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(with_shell(PASSWD, "", "/bin/sh").unwrap_err().kind(), io::ErrorKind::InvalidInput);
    }

    fn scratch(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("jxutil-pwfile-{}-{}", tag, std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn names(d: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(d).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    const QUICK: Duration = Duration::from_millis(30);

    #[test]
    fn lock_excludes_a_second_holder_until_released() {
        let d = scratch("lock");
        let db = d.join("passwd").to_string_lossy().into_owned();
        fs::write(&db, PASSWD).unwrap();
        let held = lock(&db, QUICK).unwrap();
        assert_eq!(held.path(), format!("{}.lock", db));
        // The lock file holds our PID and a NUL, as the other writers write it.
        assert_eq!(fs::read(held.path()).unwrap(), format!("{}\0", std::process::id()).into_bytes());
        // The private file is gone once the lock is held; the record-lock
        // file is `.pwd.lock` beside the database.
        assert_eq!(names(&d), [".pwd.lock", "passwd", "passwd.lock"]);
        assert_eq!(guard_path(&db), d.join(".pwd.lock"));
        assert_eq!(guard_path("passwd"), Path::new("./.pwd.lock"));
        held.verify().unwrap();
        let err = lock(&db, QUICK).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        assert!(err.to_string().contains(".pwd.lock is locked"), "{}", err);
        assert!(Path::new(held.path()).exists(), "a failed attempt removed the holder's lock");
        drop(held);
        assert!(!Path::new(&format!("{}.lock", db)).exists());
        drop(lock(&db, QUICK).unwrap());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn a_passwd_lock_held_by_a_live_process_is_waited_for() {
        let d = scratch("live");
        let db = d.join("passwd").to_string_lossy().into_owned();
        let lockfile = format!("{}.lock", db);
        // A shadow tool (this process stands in for it) holds passwd.lock.
        fs::write(&lockfile, format!("{}\0", std::process::id())).unwrap();
        let err = lock(&db, QUICK).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        assert!(err.to_string().contains(&format!("held by process {}", std::process::id())), "{}", err);
        assert_eq!(fs::read(&lockfile).unwrap(), format!("{}\0", std::process::id()).into_bytes());
        // The record lock was released with the failed attempt.
        fs::remove_file(&lockfile).unwrap();
        drop(lock(&db, QUICK).unwrap());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn stale_and_malformed_locks() {
        let d = scratch("stale");
        let db = d.join("passwd").to_string_lossy().into_owned();
        let lockfile = format!("{}.lock", db);
        // Owner gone: taken over. (PID above any pid_max.)
        fs::write(&lockfile, "2147483646\0").unwrap();
        let held = lock(&db, QUICK).unwrap();
        assert_eq!(fs::read(&lockfile).unwrap(), format!("{}\0", std::process::id()).into_bytes());
        // The stale file is gone, and so is our private name.
        assert_eq!(names(&d), [".pwd.lock", "passwd.lock"]);
        drop(held);
        assert!(!Path::new(&lockfile).exists());
        // No PID inside: refuse rather than guess.
        for junk in ["", "abc", "12 34"] {
            fs::write(&lockfile, junk).unwrap();
            assert_eq!(lock(&db, QUICK).unwrap_err().kind(), io::ErrorKind::InvalidData, "{:?}", junk);
            assert!(Path::new(&lockfile).exists());
        }
        let _ = fs::remove_dir_all(&d);
    }

    /// The race the takeover must survive: between reading a stale lock
    /// and replacing it, another writer removed it and took the lock. Its
    /// lock must come out of the takeover as it went in.
    #[test]
    fn a_takeover_gives_back_a_lock_that_changed_hands() {
        let d = scratch("handback");
        let db = d.join("passwd").to_string_lossy().into_owned();
        let lockfile = format!("{}.lock", db);
        let mine = format!("{}.{}", db, std::process::id());
        let theirs = format!("{}\0", std::process::id()).into_bytes();
        let paths: [(&str, fn(&str, &str, Id, Id) -> io::Result<Attempt>); 2] =
            [("exchange", take_over), ("rename", take_over_by_rename)];
        for (how, f) in paths {
            fs::write(&lockfile, &theirs).unwrap();
            let live = identity(&fs::metadata(&lockfile).unwrap());
            fs::write(&mine, b"1\0").unwrap();
            let ours = identity(&fs::metadata(&mine).unwrap());
            // What was examined: a file that no longer exists.
            let examined = (live.0, live.1.wrapping_add(1_000_003));
            assert_eq!(f(&mine, &lockfile, ours, examined).unwrap(), Attempt::Busy(0), "{}", how);
            assert_eq!(identity(&fs::symlink_metadata(&lockfile).unwrap()), live, "{}: the holder lost its lock file", how);
            assert_eq!(fs::read(&lockfile).unwrap(), theirs, "{}", how);
            let _ = fs::remove_file(&mine);
            assert_eq!(names(&d), ["passwd.lock"], "{}", how);

            // The stale file itself is replaced, and only it.
            fs::write(&mine, b"1\0").unwrap();
            let ours = identity(&fs::metadata(&mine).unwrap());
            assert_eq!(f(&mine, &lockfile, ours, live).unwrap(), Attempt::Held(ours), "{}", how);
            assert_eq!(fs::read(&lockfile).unwrap(), b"1\0", "{}", how);
            let _ = fs::remove_file(&mine);
            fs::remove_file(&lockfile).unwrap();
        }
        let _ = fs::remove_dir_all(&d);
    }

    /// Repeated, because the file system may give the new lock file the
    /// inode number our removed one had; an open descriptor on ours must
    /// keep that from fooling the check.
    #[test]
    fn nothing_is_renamed_once_the_lock_is_lost() {
        let d = scratch("lost");
        let db = d.join("passwd").to_string_lossy().into_owned();
        let lockfile = format!("{}.lock", db);
        for round in 0..50 {
            fs::write(&db, "old\n").unwrap();
            let held = lock(&db, QUICK).unwrap();
            // Somebody else's file takes the place of ours.
            fs::remove_file(held.path()).unwrap();
            fs::write(held.path(), "1\0").unwrap();
            let err = replace(&db, b"new\n", true, Some(&held)).unwrap_err();
            assert!(err.to_string().contains("replaced by another writer"), "round {}: {}", round, err);
            assert_eq!(fs::read_to_string(&db).unwrap(), "old\n", "round {}", round);
            // No backup was rotated and no temporary file is left.
            assert_eq!(names(&d), [".pwd.lock", "passwd", "passwd.lock"], "round {}", round);
            // Releasing leaves the other writer's lock file alone.
            drop(held);
            assert_eq!(fs::read(&lockfile).unwrap(), b"1\0", "round {}", round);
            fs::remove_file(&lockfile).unwrap();
        }
        let _ = fs::remove_dir_all(&d);
    }

    /// The record lock belongs to an open file description, so it keeps
    /// threads of one process apart as well as processes.
    #[test]
    fn writers_in_threads_take_turns() {
        let d = scratch("threads");
        let db = d.join("passwd").to_string_lossy().into_owned();
        fs::write(&db, "0\n").unwrap();
        let workers: Vec<_> = (0..8)
            .map(|_| {
                let db = db.clone();
                std::thread::spawn(move || {
                    for _ in 0..25 {
                        let held = lock(&db, Duration::from_secs(60)).unwrap();
                        let n: u32 = fs::read_to_string(&db).unwrap().trim().parse().unwrap();
                        replace(&db, format!("{}\n", n + 1).as_bytes(), true, Some(&held)).unwrap();
                    }
                })
            })
            .collect();
        for w in workers {
            w.join().unwrap();
        }
        assert_eq!(fs::read_to_string(&db).unwrap(), "200\n");
        assert_eq!(fs::read_to_string(format!("{}-", db)).unwrap(), "199\n");
        assert_eq!(names(&d), [".pwd.lock", "passwd", "passwd-"]);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn replace_is_complete_or_not_at_all() {
        let d = scratch("replace");
        let path = d.join("passwd").to_string_lossy().into_owned();
        fs::write(&path, "old\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        // Our own leftover (an earlier process with our PID) is replaced;
        // `passwd+`, which a shadow tool may be writing, is not touched.
        fs::write(format!("{}+{}", path, std::process::id()), "junk").unwrap();
        fs::write(format!("{}+", path), "theirs").unwrap();
        replace(&path, b"new\n", true, None).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "new\n");
        assert_eq!(fs::read_to_string(format!("{}-", path)).unwrap(), "old\n");
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o7777, 0o600);
        assert_eq!(fs::read_to_string(format!("{}+", path)).unwrap(), "theirs");
        assert_eq!(names(&d), ["passwd", "passwd+", "passwd-"]);
        // A file that did not exist is created world-readable, without a backup.
        let fresh = d.join("shells").to_string_lossy().into_owned();
        replace(&fresh, b"/bin/sh\n", false, None).unwrap();
        assert_eq!(fs::metadata(&fresh).unwrap().mode() & 0o7777, 0o644);
        assert!(!Path::new(&format!("{}-", fresh)).exists());
        // A directory that cannot take the new file leaves the old one alone.
        assert!(replace("/nonexistent-dir/passwd", b"x", true, None).is_err());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn parse_keeps_every_line() {
        let e = parse(PASSWD);
        assert_eq!(e.len(), 5);
        assert_eq!(e[2].name, "alice");
        assert_eq!(e[2].uid, Some(1000));
        assert_eq!(e[2].shell, "/bin/sh");
        assert_eq!(e[1].uid, None);
    }
}
