//! nsenter: a requested namespace is entered or the program is not run.
//!
//! The first half needs no privileges and runs everywhere. The second
//! half creates private namespaces and needs root with CAP_SYS_ADMIN;
//! where that is missing those tests report themselves as skipped, or
//! fail when JXUTIL_REQUIRE_NS=1 is set (used where they must run).
//! JXUTIL_SKIP_NS=1 skips them without trying.

mod common;
use common::{is_root, run, Run};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};

const NSENTER: &str = env!("CARGO_BIN_EXE_nsenter");

const CLONE_NEWNS: i32 = 0x0002_0000;
const CLONE_NEWUTS: i32 = 0x0400_0000;
const CLONE_NEWIPC: i32 = 0x0800_0000;
const CLONE_NEWUSER: i32 = 0x1000_0000;
const CLONE_NEWPID: i32 = 0x2000_0000;
const CLONE_NEWNET: i32 = 0x4000_0000;

extern "C" {
    fn unshare(flags: i32) -> i32;
}

/// The marker the test program prints. If it shows up, nsenter ran the
/// program.
const RAN: &str = "PROGRAM-RAN";

fn must_refuse(args: &[&str]) -> Run {
    let mut full: Vec<&str> = args.to_vec();
    full.extend_from_slice(&["sh", "-c", "echo PROGRAM-RAN"]);
    let r = run(NSENTER, &full);
    assert!(!r.out.contains(RAN), "nsenter {:?} ran the program\n{}", args, r.describe());
    assert_eq!(r.code, Some(1), "nsenter {:?}\n{}", args, r.describe());
    assert!(r.err.starts_with("nsenter: "), "nsenter {:?}\n{}", args, r.describe());
    r
}

// ── No privileges needed ────────────────────────────────────────────────

#[test]
fn namespace_without_target_or_file_is_refused() {
    for args in [
        &["-n"][..],
        &["--net"],
        &["-m", "-u", "-i", "-n", "-p"],
        &["-a"],
        &["--all"],
        &["-U"],
        &["-T"],
        &["-C"],
        &["-t", "0", "-n"],
        &["--net=/proc/self/ns/net", "-u"],
    ] {
        let r = must_refuse(args);
        assert!(r.err.contains("no target PID specified"), "{:?}: {}", args, r.err);
    }
}

#[test]
fn empty_or_malformed_target_is_refused() {
    // `nsenter --target=$PID --net cmd` with PID unset must not run cmd
    // in the caller's namespaces.
    for args in [
        &["--target=", "--net"][..],
        &["-t", "", "-n"],
        &["--target=abc", "-a"],
        &["-t", "abc", "-n"],
        &["-t", "-5", "-n"],
        &["-t", "12x", "-n"],
        &["-t", "1 ", "-n"],
        &["-t", "1:2", "-n"],
        &["-t", "99999999999999999999", "-n"],
    ] {
        let r = must_refuse(args);
        assert!(r.err.contains("failed to parse pid"), "{:?}: {}", args, r.err);
    }
}

#[test]
fn missing_target_process_is_refused() {
    // Above any pid_max the kernel allows (2^22).
    let r = must_refuse(&["-t", "2147483647", "-n"]);
    assert!(r.err.contains("cannot open /proc/2147483647/ns/net"), "{}", r.err);
    let r = must_refuse(&["-t", "2147483647", "-a"]);
    assert!(r.err.contains("/proc/2147483647/ns/"), "{}", r.err);
}

#[test]
fn unusable_namespace_file_is_refused() {
    let r = must_refuse(&["--net=/nonexistent/ns"]);
    assert!(r.err.contains("cannot open /nonexistent/ns"), "{}", r.err);
    let r = must_refuse(&["--net="]);
    assert!(r.err.contains("cannot open"), "{}", r.err);
    // A file that is not a namespace: setns(2) refuses it.
    let r = must_refuse(&["--net=/proc/self/status"]);
    assert!(r.err.contains("reassociate to namespace 'ns/net'"), "{}", r.err);
    // The right kind of file for the wrong option.
    let r = must_refuse(&["--net=/proc/self/ns/uts"]);
    assert!(r.err.contains("reassociate to namespace 'ns/net'"), "{}", r.err);
}

#[test]
fn no_namespace_at_all_is_refused() {
    for args in [&[][..], &["-t", "1"], &["-t", "1", "-S", "0"], &["-t", "1", "-r", "-w"], &["-F"]] {
        let r = must_refuse(args);
        assert!(r.err.contains("no namespace specified"), "{:?}: {}", args, r.err);
    }
}

#[test]
fn unknown_and_unimplemented_options_are_refused() {
    let r = must_refuse(&["--bogus"]);
    assert!(r.err.contains("unrecognized option '--bogus'") && r.err.contains("Try 'nsenter --help'"), "{}", r.err);
    let r = must_refuse(&["-t", "1", "-x"]);
    assert!(r.err.contains("invalid option -- 'x'"), "{}", r.err);
    let r = run(NSENTER, &["-t"]);
    assert_eq!(r.code, Some(1));
    assert!(r.err.contains("option requires an argument -- 't'"), "{}", r.err);
    for opt in ["-e", "--env", "-c", "--join-cgroup", "-Z", "--follow-context", "--keep-caps", "--user-parent", "-N3", "-W"] {
        let r = must_refuse(&["-t", "1", "-n", opt]);
        assert!(r.err.contains("is not supported by this implementation"), "{}: {}", opt, r.err);
    }
    // 2.42 syntax (PID:inode) is not accepted as a bare PID.
    must_refuse(&["-t", "1:4026531840", "-n"]);
}

#[test]
fn help_and_version() {
    let r = run(NSENTER, &["--help"]);
    assert_eq!(r.code, Some(0));
    for needle in ["-t, --target <pid>", "-a, --all", "-T, --time[=<file>]", "--preserve-credentials", "-F, --no-fork", "Not implemented"] {
        assert!(r.out.contains(needle), "help lacks {:?}:\n{}", needle, r.out);
    }
    let r = run(NSENTER, &["-V"]);
    assert_eq!(r.code, Some(0));
    assert_eq!(r.out.trim(), concat!("nsenter from jonerix-util ", env!("CARGO_PKG_VERSION")));
}

// ── Private namespaces (root + CAP_SYS_ADMIN) ───────────────────────────

/// A process parked in namespaces of its own. Killed on drop.
struct Target(Child);

impl Target {
    fn pid(&self) -> u32 {
        self.0.id()
    }
    fn ns(&self, kind: &str) -> String {
        link(&format!("/proc/{}/ns/{}", self.pid(), kind))
    }
}

impl Drop for Target {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn link(path: &str) -> String {
    std::fs::read_link(path).unwrap_or_else(|e| panic!("readlink {}: {}", path, e)).to_string_lossy().into_owned()
}

/// Start `sleep` after unshare(flags) in `dir`. None when namespaces
/// cannot be created here.
fn target(flags: i32, dir: &str) -> Option<Target> {
    let mut c = Command::new("sleep");
    c.arg("120").current_dir(dir).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // SAFETY: the closure runs in the forked child before exec and only
    // makes one async-signal-safe system call.
    unsafe {
        c.pre_exec(move || {
            if unshare(flags) < 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    c.spawn().ok().map(Target)
}

/// Gate for the privileged tests. JXUTIL_SKIP_NS=1 skips them without
/// creating a namespace at all (the jonerix package build sets it: it may
/// run in a host's own network namespace).
fn can_make_namespaces() -> bool {
    if std::env::var("JXUTIL_SKIP_NS").as_deref() == Ok("1") {
        note_skip("JXUTIL_SKIP_NS=1");
        return false;
    }
    let ok = is_root() && target(CLONE_NEWNET | CLONE_NEWUTS | CLONE_NEWIPC, "/").is_some();
    if !ok {
        let msg = "cannot create namespaces here (needs root and CAP_SYS_ADMIN)";
        if std::env::var("JXUTIL_REQUIRE_NS").as_deref() == Ok("1") {
            panic!("{} but JXUTIL_REQUIRE_NS=1", msg);
        }
        note_skip(msg);
    }
    ok
}

/// Say on the real stderr (the test harness captures eprintln!) that a
/// test did not run, so a build log never shows a silent pass.
fn note_skip(msg: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "SKIPPED (nsenter namespace test): {}", msg);
}

fn enter(args: &[&str]) -> Run {
    run(NSENTER, args)
}

fn ok(args: &[&str]) -> String {
    let r = enter(args);
    assert_eq!(r.code, Some(0), "nsenter {:?}\n{}", args, r.describe());
    r.out.trim().to_string()
}

#[test]
fn enters_the_requested_namespaces_of_the_target() {
    if !can_make_namespaces() {
        return;
    }
    let t = target(CLONE_NEWNET | CLONE_NEWUTS | CLONE_NEWIPC, "/").unwrap();
    let pid = t.pid().to_string();
    let own_net = link("/proc/self/ns/net");
    let own_uts = link("/proc/self/ns/uts");
    assert_ne!(t.ns("net"), own_net);

    // One namespace: only that one changes.
    let out = ok(&["-t", &pid, "-n", "readlink", "/proc/self/ns/net", "/proc/self/ns/uts"]);
    assert_eq!(out, format!("{}\n{}", t.ns("net"), own_uts));
    // Attached forms.
    assert_eq!(ok(&[&format!("-t{}", pid), "-n", "readlink", "/proc/self/ns/net"]), t.ns("net"));
    assert_eq!(ok(&[&format!("--target={}", pid), "--net", "readlink", "/proc/self/ns/net"]), t.ns("net"));
    // Several.
    let out = ok(&["-t", &pid, "-n", "-u", "-i", "readlink", "/proc/self/ns/net", "/proc/self/ns/uts", "/proc/self/ns/ipc"]);
    assert_eq!(out, format!("{}\n{}\n{}", t.ns("net"), t.ns("uts"), t.ns("ipc")));
    // By file, without a target.
    let file = format!("/proc/{}/ns/net", pid);
    assert_eq!(ok(&[&format!("--net={}", file), "readlink", "/proc/self/ns/net"]), t.ns("net"));
    assert_eq!(ok(&[&format!("-n{}", file), "readlink", "/proc/self/ns/net"]), t.ns("net"));
    // The last --target wins.
    assert_eq!(ok(&["-t", "1", "-n", "-t", &pid, "readlink", "/proc/self/ns/net"]), t.ns("net"));
    // The hostname set inside stays inside.
    ok(&["-t", &pid, "-u", "hostname", "jxutil-inside"]);
    assert_eq!(ok(&["-t", &pid, "-u", "hostname"]), "jxutil-inside");
    let host = Command::new("hostname").output().unwrap();
    assert_ne!(String::from_utf8_lossy(&host.stdout).trim(), "jxutil-inside");
}

#[test]
fn all_enters_every_namespace_and_leaves_a_shared_user_namespace_alone() {
    if !can_make_namespaces() {
        return;
    }
    let t = target(CLONE_NEWNET | CLONE_NEWUTS | CLONE_NEWIPC | CLONE_NEWNS, "/").unwrap();
    let pid = t.pid().to_string();
    assert_eq!(t.ns("user"), link("/proc/self/ns/user"), "target shares our user namespace");
    let out = ok(&[
        "-a", "-t", &pid, "readlink",
        "/proc/self/ns/net", "/proc/self/ns/uts", "/proc/self/ns/ipc", "/proc/self/ns/mnt", "/proc/self/ns/user",
    ]);
    assert_eq!(
        out,
        format!("{}\n{}\n{}\n{}\n{}", t.ns("net"), t.ns("uts"), t.ns("ipc"), t.ns("mnt"), link("/proc/self/ns/user"))
    );
    // A target that shares everything with us: still a success.
    let me = std::process::id().to_string();
    ok(&["-a", "-t", &me, "true"]);
    // --all with one namespace taken from elsewhere.
    let other = target(CLONE_NEWNET, "/").unwrap();
    let out = ok(&[
        "-a", "-t", &pid, &format!("--net=/proc/{}/ns/net", other.pid()),
        "readlink", "/proc/self/ns/net", "/proc/self/ns/uts",
    ]);
    assert_eq!(out, format!("{}\n{}", other.ns("net"), t.ns("uts")));
    // An explicit --user for our own user namespace is an error, not a skip.
    let r = enter(&["-t", &pid, "-U", "sh", "-c", "echo PROGRAM-RAN"]);
    assert_eq!(r.code, Some(1), "{}", r.describe());
    assert!(!r.out.contains(RAN) && r.err.contains("ns/user"), "{}", r.describe());
}

#[test]
fn a_namespace_that_cannot_be_entered_stops_everything() {
    if !can_make_namespaces() {
        return;
    }
    let t = target(CLONE_NEWNET, "/").unwrap();
    let pid = t.pid().to_string();
    // Second namespace is bad: the program must not run half-entered.
    for bad in ["--uts=/proc/self/status", "--uts=/nonexistent", "--ipc=/proc/self/ns/net"] {
        let r = enter(&["-t", &pid, "-n", bad, "sh", "-c", "echo PROGRAM-RAN"]);
        assert_eq!(r.code, Some(1), "{}: {}", bad, r.describe());
        assert!(!r.out.contains(RAN), "{}: {}", bad, r.describe());
    }
    // The target goes away between the command being written and run.
    let gone = {
        let g = target(CLONE_NEWNET, "/").unwrap();
        g.pid().to_string()
    };
    let r = enter(&["-t", &gone, "-n", "sh", "-c", "echo PROGRAM-RAN"]);
    assert_eq!(r.code, Some(1), "{}", r.describe());
    assert!(!r.out.contains(RAN), "{}", r.describe());
}

/// PID of the first child of `parent` (reads /proc/*/stat).
fn child_of(parent: u32) -> Option<u32> {
    for _ in 0..200 {
        for e in std::fs::read_dir("/proc").ok()?.flatten() {
            let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else { continue };
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{}/stat", pid)) else { continue };
            // Fields after the command name, which may contain spaces.
            let Some(rest) = stat.rsplit_once(") ").map(|x| x.1) else { continue };
            if rest.split(' ').nth(1).and_then(|s| s.parse::<u32>().ok()) == Some(parent) {
                return Some(pid);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    None
}

#[test]
fn pid_namespace_program_is_a_child_and_its_status_is_passed_on() {
    if !can_make_namespaces() {
        return;
    }
    // The shell stays in our PID namespace; its child is PID 1 of a new one.
    let mut c = Command::new("sh");
    c.args(["-c", "sleep 120 & wait"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // SAFETY: one async-signal-safe system call between fork and exec.
    unsafe {
        c.pre_exec(|| if unshare(CLONE_NEWPID) < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) });
    }
    let shell = Target(c.spawn().expect("spawn shell"));
    let inner = child_of(shell.pid()).expect("the shell's child");
    // The inner sleep outlives the shell unless it is killed as well.
    struct Reap(u32);
    impl Drop for Reap {
        fn drop(&mut self) {
            let _ = Command::new("kill").args(["-9", &self.0.to_string()]).status();
        }
    }
    let _reap = Reap(inner);
    let inner_ns = link(&format!("/proc/{}/ns/pid", inner));
    assert_ne!(inner_ns, link("/proc/self/ns/pid"));
    let pid = inner.to_string();

    assert_eq!(ok(&["-t", &pid, "-p", "readlink", "/proc/self/ns/pid"]), inner_ns);
    assert_eq!(ok(&["-t", &pid, "--pid", "--no-fork", "readlink", "/proc/self/ns/pid_for_children"]), inner_ns);
    let r = enter(&["-t", &pid, "-p", "sh", "-c", "exit 7"]);
    assert_eq!(r.code, Some(7), "{}", r.describe());
    let r = enter(&["-t", &pid, "-p", "-F", "sh", "-c", "exit 9"]);
    assert_eq!(r.code, Some(9), "{}", r.describe());
    // Killed by a signal: nsenter ends the same way. (SIGKILL, because
    // a shell may catch SIGTERM and exit normally.)
    let r = enter(&["-t", &pid, "-p", "sh", "-c", "kill -KILL $$"]);
    assert_eq!(r.signal, Some(9), "{}", r.describe());
}

/// "UID GID" of the program nsenter runs, read from its own
/// /proc/self/status (independent of the passwd file), plus the
/// supplementary groups line.
fn ids(args: &[&str]) -> (String, String) {
    let mut full: Vec<&str> = args.to_vec();
    full.extend_from_slice(&["grep", "-E", "^(Uid|Gid|Groups):", "/proc/self/status"]);
    let out = ok(&full);
    let field = |name: &str| -> Vec<String> {
        out.lines()
            .find(|l| l.starts_with(name))
            .unwrap_or_else(|| panic!("no {} in {}", name, out))
            .split_whitespace()
            .skip(1)
            .map(str::to_string)
            .collect()
    };
    let (uid, gid) = (field("Uid:"), field("Gid:"));
    // Real, effective, saved and filesystem IDs must all agree.
    assert!(uid.iter().all(|u| *u == uid[0]) && gid.iter().all(|g| *g == gid[0]), "{}", out);
    (format!("{} {}", uid[0], gid[0]), field("Groups:").join(" "))
}

#[test]
fn user_namespace_and_credentials() {
    if !can_make_namespaces() {
        return;
    }
    let Some(t) = target(CLONE_NEWUSER | CLONE_NEWNET, "/") else {
        note_skip("user namespaces are not available here");
        return;
    };
    let pid = t.pid().to_string();
    // Map root and one more ID into the new namespace.
    std::fs::write(format!("/proc/{}/uid_map", pid), "0 0 1\n7 7 1\n").expect("uid_map");
    std::fs::write(format!("/proc/{}/gid_map", pid), "0 0 1\n8 8 1\n").expect("gid_map");
    assert_ne!(t.ns("user"), link("/proc/self/ns/user"));

    // -U: in the namespace, as its root.
    assert_eq!(ok(&["-t", &pid, "-U", "readlink", "/proc/self/ns/user"]), t.ns("user"));
    assert_eq!(ids(&["-t", &pid, "-U"]).0, "0 0");
    // --all enters it too (it is not ours), together with the rest.
    let out = ok(&["-a", "-t", &pid, "readlink", "/proc/self/ns/user", "/proc/self/ns/net"]);
    assert_eq!(out, format!("{}\n{}", t.ns("user"), t.ns("net")));
    // Explicit IDs.
    assert_eq!(ids(&["-t", &pid, "-U", "-S", "7", "-G", "8"]).0, "7 8");
    assert_eq!(ids(&["-t", &pid, "-U", "-n", "--setuid=follow", "--setgid", "follow"]).0, "0 0");
    // An ID with no mapping cannot be set: the program is not run.
    let r = enter(&["-t", &pid, "-U", "-S", "5", "sh", "-c", "echo PROGRAM-RAN"]);
    assert_eq!(r.code, Some(1), "{}", r.describe());
    assert!(!r.out.contains(RAN) && r.err.contains("setuid() failed"), "{}", r.describe());
    // -S/-G without -U; supplementary groups are dropped.
    assert_eq!(ids(&["-t", &pid, "-n", "-S", "12", "-G", "34"]), ("12 34".to_string(), String::new()));
    // --preserve-credentials leaves the IDs alone.
    assert_eq!(ids(&["-t", &pid, "-n", "--preserve-credentials"]).0, "0 0");
}

#[test]
fn root_and_working_directory_follow_the_target() {
    if !can_make_namespaces() {
        return;
    }
    let scratch = common::Scratch::new("nsenter-wd");
    let dir = std::fs::canonicalize(&scratch.0).unwrap().to_string_lossy().into_owned();
    let t = target(CLONE_NEWNET, &dir).unwrap();
    let pid = t.pid().to_string();
    assert_eq!(ok(&["-t", &pid, "-n", "-w", "pwd"]), dir);
    assert_eq!(ok(&["-t", &pid, "-n", "-r", "-w", "pwd"]), dir);
    assert_eq!(ok(&["-t", &pid, "-n", "-r", "pwd"]), "/");
    assert_eq!(ok(&["-t", &pid, "-n", &format!("--wd={}", dir), "pwd"]), dir);
    // The directory becomes the root: its own path is gone inside.
    std::fs::create_dir_all(format!("{}/bin", dir)).unwrap();
    let r = enter(&["-t", &pid, "-n", &format!("--root={}", dir), "/nonexistent-inside-root"]);
    assert_eq!(r.code, Some(127), "{}", r.describe());
    let r = enter(&["-t", &pid, "-n", "--root=/nonexistent", "sh", "-c", "echo PROGRAM-RAN"]);
    assert_eq!(r.code, Some(1), "{}", r.describe());
    assert!(!r.out.contains(RAN), "{}", r.describe());
}

#[test]
fn no_namespace_or_directory_descriptor_reaches_the_program() {
    if !can_make_namespaces() {
        return;
    }
    let t = target(CLONE_NEWNET | CLONE_NEWUTS | CLONE_NEWIPC | CLONE_NEWNS, "/").unwrap();
    let pid = t.pid().to_string();
    // The program lists its own descriptors: only stdin, stdout, stderr
    // (and the one the shell uses to read the directory) may be there.
    let out = ok(&["-a", "-t", &pid, "-r", "-w", "sh", "-c", "for f in /proc/$$/fd/*; do readlink $f; done; true"]);
    for line in out.lines() {
        assert!(!line.contains(":[40") || line.starts_with("pipe:"), "inherited namespace descriptor: {}\n{}", line, out);
        assert!(!line.contains("/ns/"), "inherited descriptor: {}\n{}", line, out);
    }
    assert!(out.lines().count() <= 4, "unexpected descriptors:\n{}", out);
}

#[test]
fn command_not_found_and_not_executable() {
    if !can_make_namespaces() {
        return;
    }
    let t = target(CLONE_NEWNET, "/").unwrap();
    let pid = t.pid().to_string();
    let r = enter(&["-t", &pid, "-n", "/nonexistent/program"]);
    assert_eq!(r.code, Some(127), "{}", r.describe());
    assert!(r.err.contains("failed to execute /nonexistent/program"), "{}", r.err);
    let r = enter(&["-t", &pid, "-n", "/proc/self/status"]);
    assert_eq!(r.code, Some(126), "{}", r.describe());
    // No program: $SHELL.
    let r = common::run_env(NSENTER, &["-t", &pid, "-n"], &[("SHELL", "/bin/true")]);
    assert_eq!(r.code, Some(0), "{}", r.describe());
    // "--" ends the options.
    assert_eq!(ok(&["-t", &pid, "-n", "--", "sh", "-c", "echo after-dashes"]), "after-dashes");
}
