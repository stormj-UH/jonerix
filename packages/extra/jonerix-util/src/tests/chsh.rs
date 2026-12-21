//! chsh: the passwd file is changed under a record lock every chsh takes
//! and the lock the shadow tools take, atomically; concurrent writers all
//! keep their changes; only listed login shells are accepted; and the
//! file overrides are test hooks that a privileged caller acting for
//! somebody else cannot use.
//!
//! The write path runs only for root, so those tests need root; they
//! work on a scratch copy and never touch the real /etc/passwd.

mod common;
use common::{is_root, run_env, Run, Scratch};
use std::os::unix::fs::{MetadataExt, PermissionsExt};

const CHSH: &str = env!("CARGO_BIN_EXE_chsh");

const PASSWD: &str = "root:x:0:0:root:/root:/bin/mksh\n\
# kept verbatim\n\
alice:x:1000:1000:Alice,,,:/home/alice:/bin/false\n\
bob:x:1001:1001::/home/bob:/bin/false\n\
carol:x:1002:1002::/home/carol:/bin/false\n\
dave:x:1003:1003::/home/dave:/bin/false\n\
erin:x:1004:1004::/home/erin:/bin/false\n\
frank:x:1005:1005::/home/frank:/bin/false\n";

struct Fixture {
    dir: Scratch,
}

impl Fixture {
    fn new(tag: &str) -> Fixture {
        let dir = Scratch::new(tag);
        std::fs::write(dir.path("passwd"), PASSWD).unwrap();
        std::fs::write(dir.path("shells"), "# shells\n/bin/sh\n").unwrap();
        Fixture { dir }
    }
    fn passwd(&self) -> String {
        self.dir.path("passwd")
    }
    fn chsh_env(&self, args: &[&str], extra: &[(&str, &str)]) -> Run {
        let (p, s) = (self.dir.path("passwd"), self.dir.path("shells"));
        let mut env = vec![("JONERIX_PASSWD_FILE", p.as_str()), ("JONERIX_SHELLS_FILE", s.as_str())];
        env.extend_from_slice(extra);
        run_env(CHSH, args, &env)
    }
    fn chsh(&self, args: &[&str]) -> Run {
        self.chsh_env(args, &[])
    }
    fn read(&self) -> String {
        std::fs::read_to_string(self.passwd()).unwrap()
    }
    fn names(&self) -> Vec<String> {
        let mut v: Vec<String> =
            std::fs::read_dir(&self.dir.0).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }
}

fn need_root(what: &str) -> bool {
    if is_root() {
        return true;
    }
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "SKIPPED (chsh {}): needs root", what);
    false
}

#[test]
fn lists_shells_and_reports_usage_errors() {
    let f = Fixture::new("chsh-list");
    for flag in ["-l", "--list", "--list-shells"] {
        let r = f.chsh(&[flag]);
        assert_eq!(r.code, Some(0), "{}", r.describe());
        assert!(r.out.lines().any(|l| l == "/bin/sh"), "{}: {}", flag, r.out);
        assert!(r.out.lines().all(|l| l.starts_with("/bin/")), "{}", r.out);
    }
    let r = f.chsh(&["-V"]);
    assert_eq!(r.out.trim(), concat!("chsh from jonerix-util ", env!("CARGO_PKG_VERSION")));
    let r = f.chsh(&["--bogus"]);
    assert_eq!(r.code, Some(1));
    assert!(r.err.contains("unrecognized option '--bogus'"), "{}", r.err);
    let r = f.chsh(&["-s"]);
    assert_eq!(r.code, Some(1));
    assert!(r.err.contains("option requires an argument -- 's'"), "{}", r.err);
    let r = f.chsh(&["--help"]);
    assert_eq!(r.code, Some(0));
    assert!(r.out.contains("chsh -s SHELL [USER]"), "{}", r.out);
    assert!(r.out.contains("Login shells are the ones chsh -l lists"), "{}", r.out);
}

/// A program in /bin that is not a shell, and that `-l` therefore does
/// not list.
fn non_shell() -> &'static str {
    ["/bin/rm", "/bin/cat", "/bin/ls"].into_iter().find(|p| std::path::Path::new(p).is_file()).expect("a program in /bin")
}

#[test]
fn programs_that_are_not_shells_are_not_listed() {
    let f = Fixture::new("chsh-notshell");
    let r = f.chsh(&["-l"]);
    assert_eq!(r.code, Some(0), "{}", r.describe());
    assert!(!r.out.lines().any(|l| l == non_shell()), "{}", r.out);
}

#[test]
fn root_changes_one_entry_atomically_and_keeps_a_backup() {
    if !need_root("write path") {
        return;
    }
    let f = Fixture::new("chsh-write");
    std::fs::set_permissions(f.passwd(), std::fs::Permissions::from_mode(0o640)).unwrap();
    std::os::unix::fs::chown(f.passwd(), Some(4242), Some(4343)).unwrap();

    let r = f.chsh(&["-s", "/bin/sh", "alice"]);
    assert_eq!(r.code, Some(0), "{}", r.describe());
    assert_eq!(r.out.trim(), "alice: /bin/false -> /bin/sh");
    assert!(r.err.is_empty(), "{}", r.err);
    assert_eq!(f.read(), PASSWD.replace("/home/alice:/bin/false", "/home/alice:/bin/sh"));
    // Owner and mode survive the replacement.
    let m = std::fs::metadata(f.passwd()).unwrap();
    assert_eq!((m.uid(), m.gid(), m.mode() & 0o7777), (4242, 4343, 0o640));
    // The previous contents are kept; no lock or temporary file is left.
    assert_eq!(std::fs::read_to_string(f.dir.path("passwd-")).unwrap(), PASSWD);
    assert_eq!(f.names(), [".pwd.lock", "passwd", "passwd-", "shells"]);

    // Short name, attached and long forms; "already" is a success.
    assert_eq!(f.chsh(&["-ssh", "bob"]).code, Some(0));
    assert_eq!(f.chsh(&["--shell=sh", "carol"]).code, Some(0));
    assert_eq!(f.chsh(&["sh", "dave"]).code, Some(0));
    let r = f.chsh(&["-s", "sh", "dave"]);
    assert_eq!(r.code, Some(0));
    assert!(r.out.contains("already uses"), "{}", r.out);
    let now = f.read();
    for user in ["alice", "bob", "carol", "dave"] {
        assert!(now.contains(&format!("/home/{}:/bin/sh\n", user)), "{}:\n{}", user, now);
    }
    assert!(now.contains("erin:x:1004:1004::/home/erin:/bin/false\n"));
    assert!(now.contains("# kept verbatim\n"));
}

#[test]
fn root_refuses_bad_requests_without_touching_the_file() {
    if !need_root("refusals") {
        return;
    }
    let f = Fixture::new("chsh-refuse");
    for args in [
        &["-s", "/usr/bin/env", "alice"][..],
        &["-s", "/bin/no-such-shell", "alice"],
        &["-s", "/bin/sh", "nobody-here"],
        &["-s", "sh:x", "alice"],
        &["-n", "0", "alice"],
        &["-n", "99", "alice"],
        &["-s", "sh", "alice", "extra"],
        &["-s", non_shell(), "alice"],
    ] {
        let r = f.chsh(args);
        assert_eq!(r.code, Some(1), "{:?}: {}", args, r.describe());
        assert_eq!(f.read(), PASSWD, "{:?} changed the file", args);
        assert_eq!(std::fs::read_to_string(f.dir.path("shells")).unwrap(), "# shells\n/bin/sh\n", "{:?}", args);
        assert_eq!(f.names(), ["passwd", "shells"], "{:?} left files behind", args);
    }
}

#[test]
fn waits_for_the_passwd_lock_and_takes_over_a_stale_one() {
    if !need_root("locking") {
        return;
    }
    let f = Fixture::new("chsh-lock");
    let lock = f.dir.path("passwd.lock");

    // Held by a live process (this test): chsh must wait, not write.
    std::fs::write(&lock, format!("{}\0", std::process::id())).unwrap();
    let release = {
        let lock = lock.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(1500));
            std::fs::remove_file(lock).unwrap();
        })
    };
    let started = std::time::Instant::now();
    let r = f.chsh(&["-s", "sh", "alice"]);
    let waited = started.elapsed();
    release.join().unwrap();
    assert_eq!(r.code, Some(0), "{}", r.describe());
    assert!(waited >= std::time::Duration::from_millis(1400), "did not wait for the lock: {:?}", waited);
    assert!(f.read().contains("/home/alice:/bin/sh\n"));
    assert!(!std::path::Path::new(&lock).exists(), "lock left behind");

    // Held by a process that no longer exists: stale, taken over.
    let dead = {
        let mut c = std::process::Command::new("true").spawn().unwrap();
        let pid = c.id();
        c.wait().unwrap();
        pid
    };
    std::fs::write(&lock, format!("{}\0", dead)).unwrap();
    let r = f.chsh(&["-s", "sh", "bob"]);
    assert_eq!(r.code, Some(0), "{}", r.describe());
    assert!(f.read().contains("/home/bob:/bin/sh\n"));
    assert!(!std::path::Path::new(&lock).exists(), "lock left behind");

    // A lock file that names no process is not ours to remove.
    std::fs::write(&lock, "").unwrap();
    let before = f.read();
    let r = f.chsh(&["-s", "sh", "carol"]);
    assert_eq!(r.code, Some(1), "{}", r.describe());
    assert!(r.err.contains("cannot lock"), "{}", r.err);
    assert_eq!(f.read(), before);
    assert!(std::path::Path::new(&lock).exists());
}

/// Forty users, all /bin/false.
fn forty() -> String {
    let mut text = String::from("root:x:0:0:root:/root:/bin/mksh\n");
    for i in 1..=40 {
        text.push_str(&format!("u{0}:x:{1}:{1}::/home/u{0}:/bin/false\n", i, 1000 + i));
    }
    text
}

/// `rounds` rounds of forty root chsh runs at once, each changing another
/// user. Every run must succeed, every change must be in the final file,
/// and a reader must never see anything but a complete file. With
/// `stale`, each round starts with a passwd.lock left by a process that
/// no longer exists.
fn forty_writers(tag: &str, rounds: usize, stale: bool) {
    let f = Fixture::new(tag);
    let lock = f.dir.path("passwd.lock");
    let start = forty();
    let lines = start.lines().count();
    for round in 0..rounds {
        std::fs::write(f.passwd(), &start).unwrap();
        if stale {
            std::fs::write(&lock, "2147483000\0").unwrap();
        }
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let reader = {
            let (stop, path) = (stop.clone(), f.passwd());
            std::thread::spawn(move || {
                let mut bad = Vec::new();
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let text = std::fs::read_to_string(&path).unwrap_or_default();
                    if text.lines().count() != lines || !text.ends_with('\n') {
                        bad.push(text.len());
                    }
                }
                bad
            })
        };
        let (p, s) = (f.dir.path("passwd"), f.dir.path("shells"));
        let children: Vec<_> = (1..=40)
            .map(|i| {
                let child = std::process::Command::new(CHSH)
                    .args(["-s", "/bin/sh", &format!("u{}", i)])
                    .env_clear()
                    .env("JONERIX_PASSWD_FILE", &p)
                    .env("JONERIX_SHELLS_FILE", &s)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .unwrap();
                (i, child)
            })
            .collect();
        let mut failed = Vec::new();
        for (i, c) in children {
            let out = c.wait_with_output().unwrap();
            if !out.status.success() {
                failed.push(format!("u{}: {}", i, String::from_utf8_lossy(&out.stderr).trim()));
            }
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let partial = reader.join().unwrap();
        let now = f.read();
        let lost: Vec<String> =
            (1..=40).map(|i| format!("u{}", i)).filter(|u| !now.contains(&format!("/home/{}:/bin/sh\n", u))).collect();
        assert!(failed.is_empty(), "round {}: runs failed: {:?}", round, failed);
        assert!(lost.is_empty(), "round {}: changes reported done but lost: {:?}", round, lost);
        assert_eq!(now.lines().count(), lines, "round {}", round);
        assert!(partial.is_empty(), "round {}: a reader saw partial files of {:?} bytes", round, partial);
        assert_eq!(f.names(), [".pwd.lock", "passwd", "passwd-", "shells"], "round {}: files left behind", round);
    }
}

#[test]
fn forty_concurrent_writers_keep_every_change() {
    if need_root("concurrency") {
        forty_writers("chsh-race", 25, false);
    }
}

#[test]
fn forty_concurrent_writers_behind_a_stale_lock_keep_every_change() {
    if need_root("concurrency with a stale lock") {
        forty_writers("chsh-race-stale", 25, true);
    }
}

/// A writer that knows only the shadow tools' protocol: it hard-links a
/// file holding its PID to passwd.lock, adds a user through passwd+ and a
/// rename, and removes the lock. chsh and this writer must not lose each
/// other's changes.
#[test]
fn chsh_and_a_shadow_style_writer_keep_each_others_changes() {
    if !need_root("interplay with the shadow lock") {
        return;
    }
    let f = Fixture::new("chsh-shadow");
    let start = forty();
    std::fs::write(f.passwd(), &start).unwrap();
    let (p, s) = (f.dir.path("passwd"), f.dir.path("shells"));
    let adder = {
        let p = p.clone();
        std::thread::spawn(move || {
            let mine = format!("{}.{}", p, std::process::id());
            let lock = format!("{}.lock", p);
            for n in 0..40 {
                std::fs::write(&mine, format!("{}\0", std::process::id())).unwrap();
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
                while std::fs::hard_link(&mine, &lock).is_err() {
                    assert!(std::time::Instant::now() < deadline, "the shadow-style writer never got the lock");
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                std::fs::remove_file(&mine).unwrap();
                let mut text = std::fs::read_to_string(&p).unwrap();
                text.push_str(&format!("svc{0}:x:{1}:{1}::/:/bin/false\n", n, 2000 + n));
                std::fs::write(format!("{}+", p), text).unwrap();
                std::fs::rename(format!("{}+", p), &p).unwrap();
                std::fs::remove_file(&lock).unwrap();
            }
        })
    };
    let children: Vec<_> = (1..=40)
        .map(|i| {
            std::process::Command::new(CHSH)
                .args(["-s", "/bin/sh", &format!("u{}", i)])
                .env_clear()
                .env("JONERIX_PASSWD_FILE", &p)
                .env("JONERIX_SHELLS_FILE", &s)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    for mut c in children {
        assert!(c.wait().unwrap().success());
    }
    adder.join().unwrap();
    let now = f.read();
    for i in 1..=40 {
        assert!(now.contains(&format!("/home/u{}:/bin/sh\n", i)), "lost the change for u{}", i);
        assert!(now.contains(&format!("\nsvc{}:x:", i - 1)), "lost svc{}", i - 1);
    }
    assert_eq!(now.lines().count(), start.lines().count() + 40);
}

#[test]
fn file_overrides_are_ignored_when_root_acts_for_someone_else() {
    if !need_root("override gating") {
        return;
    }
    // Read-only probe: a shells file that lists a program the real
    // /etc/shells does not. It shows up only if the override is honoured.
    let f = Fixture::new("chsh-hooks");
    let probe = ["/bin/toybox", "/bin/ls", "/bin/cat"]
        .into_iter()
        .find(|p| std::path::Path::new(p).is_file())
        .expect("a program in /bin");
    let real = std::fs::read_to_string("/etc/shells").unwrap_or_default();
    assert!(!real.lines().any(|l| l.trim() == probe), "{} is a registered shell here", probe);
    std::fs::write(f.dir.path("shells"), format!("{}\n", probe)).unwrap();

    let honoured = |r: &Run| r.out.lines().any(|l| l == probe);
    for env in [&[][..], &[("USER", "root"), ("LOGNAME", "root")]] {
        let r = f.chsh_env(&["-l"], env);
        assert!(honoured(&r), "plain root {:?}: {}", env, r.describe());
        assert!(r.err.is_empty(), "{}", r.err);
    }
    for env in [
        &[("SUDO_UID", "1000")][..],
        &[("SUDO_USER", "alice")],
        &[("SUDO_COMMAND", "/bin/chsh -l")],
        &[("DOAS_USER", "alice")],
        &[("USER", "alice")],
        &[("LOGNAME", "alice"), ("USER", "root")],
    ] {
        let r = f.chsh_env(&["-l"], env);
        assert_eq!(r.code, Some(0), "{:?}: {}", env, r.describe());
        assert!(!honoured(&r), "override honoured with {:?}: {}", env, r.describe());
        assert!(r.err.contains("ignoring JONERIX_SHELLS_FILE"), "{:?}: {}", env, r.err);
        assert!(r.err.contains("ignoring JONERIX_PASSWD_FILE"), "{:?}: {}", env, r.err);
    }
}
