//! nsenter — run a program in the namespaces of another process.
//! Clean-room implementation using open(2) on /proc/PID/ns/* files
//! followed by setns(2). No util-linux source consulted.
//!
//! Reference:
//!   - nsenter(1) man page (behavioural spec)
//!   - setns(2), namespaces(7), user_namespaces(7), pid_namespaces(7)
//!   - linux/sched.h CLONE_NEW* UAPI constants
//!
//! The rule this file is built around: a namespace that was asked for
//! is entered, or the command is not run. There is no path on which a
//! requested namespace is skipped and the program started anyway in
//! the caller's namespaces.
//!
//! Supported:
//!   -t, --target PID          process to take namespaces (and -r/-w) from
//!   -a, --all                 every namespace of the target
//!   -m, --mount[=FILE]        mount namespace
//!   -u, --uts[=FILE]          UTS namespace
//!   -i, --ipc[=FILE]          IPC namespace
//!   -n, --net[=FILE]          network namespace
//!   -p, --pid[=FILE]          PID namespace (the program is a forked child)
//!   -U, --user[=FILE]         user namespace
//!   -C, --cgroup[=FILE]       cgroup namespace
//!   -T, --time[=FILE]         time namespace
//!   -S, --setuid UID|follow   user ID to run the program with
//!   -G, --setgid GID|follow   group ID to run the program with
//!       --preserve-credentials  leave UID, GID and groups alone
//!   -r, --root[=DIR]          root directory
//!   -w, --wd[=DIR]            working directory
//!   -F, --no-fork             do not fork before exec
//!
//! Recognised and refused (exit 1, nothing is run): -N/--net-socket,
//! --user-parent, --keep-caps, -W/--wdns, -e/--env, -Z/--follow-context,
//! -c/--join-cgroup.

#![deny(unsafe_op_in_unsafe_fn)]

use jxutil::opts::{spec, Arg, Scanner, Spec};
use jxutil::syscall::*;
use jxutil::ValidFd;
use std::ffi::CString;
use std::os::raw::c_char;
use std::os::unix::fs::MetadataExt;
use std::process::ExitCode;

const VERSION: &str = concat!("nsenter from jonerix-util ", env!("CARGO_PKG_VERSION"));

/// The namespace kinds, in the order they are entered (see `enter_all`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    User,
    Cgroup,
    Ipc,
    Uts,
    Net,
    Pid,
    Mount,
    Time,
}

const KINDS: [Kind; 8] = [
    Kind::User,
    Kind::Cgroup,
    Kind::Ipc,
    Kind::Uts,
    Kind::Net,
    Kind::Pid,
    Kind::Mount,
    Kind::Time,
];

impl Kind {
    /// Name of the file under /proc/PID/ns.
    fn file(self) -> &'static str {
        match self {
            Kind::User => "user",
            Kind::Cgroup => "cgroup",
            Kind::Ipc => "ipc",
            Kind::Uts => "uts",
            Kind::Net => "net",
            Kind::Pid => "pid",
            Kind::Mount => "mnt",
            Kind::Time => "time",
        }
    }

    fn flag(self) -> i32 {
        match self {
            Kind::User => CLONE_NEWUSER,
            Kind::Cgroup => CLONE_NEWCGROUP,
            Kind::Ipc => CLONE_NEWIPC,
            Kind::Uts => CLONE_NEWUTS,
            Kind::Net => CLONE_NEWNET,
            Kind::Pid => CLONE_NEWPID,
            Kind::Mount => CLONE_NEWNS,
            Kind::Time => CLONE_NEWTIME,
        }
    }

    fn index(self) -> usize {
        KINDS.iter().position(|k| *k == self).expect("listed")
    }
}

/// A user or group ID given with -S / -G.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Id {
    Num(u32),
    /// "follow": the ID of the target process.
    Follow,
}

/// What the command line asked for. `Some(None)` means "requested,
/// take it from the target process"; `Some(Some(path))` names a file.
#[derive(Default, PartialEq, Eq, Debug)]
struct Plan {
    target: Option<u32>,
    all: bool,
    ns: [Option<Option<String>>; 8],
    setuid: Option<Id>,
    setgid: Option<Id>,
    preserve: bool,
    root: Option<Option<String>>,
    wd: Option<Option<String>>,
    no_fork: bool,
    cmd: Vec<String>,
}

/// How parsing ended when it did not produce a plan.
#[derive(PartialEq, Eq, Debug)]
enum Stop {
    Help,
    Version,
    /// Malformed option: message, then the "Try --help" hint.
    Usage(String),
    /// Any other refusal: message only.
    Fail(String),
}

const O_TARGET: u32 = 1;
const O_ALL: u32 = 2;
const O_NOFORK: u32 = 3;
const O_SETUID: u32 = 4;
const O_SETGID: u32 = 5;
const O_PRESERVE: u32 = 6;
const O_ROOT: u32 = 7;
const O_WD: u32 = 8;
const O_HELP: u32 = 9;
const O_VERSION: u32 = 10;
const O_UNSUPPORTED: u32 = 11;
/// Namespace options are O_NS + Kind::index().
const O_NS: u32 = 100;

const SPECS: &[Spec] = &[
    spec(O_ALL, Some('a'), Some("all"), Arg::None),
    spec(O_TARGET, Some('t'), Some("target"), Arg::Required),
    spec(O_NS + 6, Some('m'), Some("mount"), Arg::Optional),
    spec(O_NS + 3, Some('u'), Some("uts"), Arg::Optional),
    spec(O_NS + 2, Some('i'), Some("ipc"), Arg::Optional),
    spec(O_NS + 4, Some('n'), Some("net"), Arg::Optional),
    spec(O_NS + 5, Some('p'), Some("pid"), Arg::Optional),
    spec(O_NS + 1, Some('C'), Some("cgroup"), Arg::Optional),
    spec(O_NS, Some('U'), Some("user"), Arg::Optional),
    spec(O_NS + 7, Some('T'), Some("time"), Arg::Optional),
    spec(O_SETUID, Some('S'), Some("setuid"), Arg::Required),
    spec(O_SETGID, Some('G'), Some("setgid"), Arg::Required),
    spec(O_PRESERVE, None, Some("preserve-credentials"), Arg::None),
    spec(O_ROOT, Some('r'), Some("root"), Arg::Optional),
    spec(O_WD, Some('w'), Some("wd"), Arg::Optional),
    spec(O_NOFORK, Some('F'), Some("no-fork"), Arg::None),
    spec(O_HELP, Some('h'), Some("help"), Arg::None),
    spec(O_VERSION, Some('V'), Some("version"), Arg::None),
    // Documented for the original, not implemented here. They are in the
    // table so that they are refused by name instead of being mistaken
    // for something else.
    spec(O_UNSUPPORTED, Some('N'), Some("net-socket"), Arg::Required),
    spec(O_UNSUPPORTED, None, Some("user-parent"), Arg::None),
    spec(O_UNSUPPORTED, None, Some("keep-caps"), Arg::None),
    spec(O_UNSUPPORTED, Some('W'), Some("wdns"), Arg::Optional),
    spec(O_UNSUPPORTED, Some('e'), Some("env"), Arg::None),
    spec(O_UNSUPPORTED, Some('Z'), Some("follow-context"), Arg::None),
    spec(O_UNSUPPORTED, Some('c'), Some("join-cgroup"), Arg::None),
];

/// Parse a PID the way the manual's examples allow: decimal digits,
/// optionally preceded by blanks or a plus sign. Anything else is an
/// error; in particular an empty string (an unset shell variable) is.
fn parse_pid(s: &str) -> Result<u32, Stop> {
    let bad = || Stop::Fail(format!("failed to parse pid: '{}'", s));
    let t = s.trim_start_matches([' ', '\t']);
    let t = t.strip_prefix('+').unwrap_or(t);
    if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    match t.parse::<u32>() {
        Ok(n) if n <= i32::MAX as u32 => Ok(n),
        _ => Err(bad()),
    }
}

fn parse_id(s: &str, what: &str) -> Result<Id, Stop> {
    if s == "follow" {
        return Ok(Id::Follow);
    }
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(n) = s.parse::<u32>() {
            // (uid_t)-1 means "leave unchanged" to the kernel; refuse it.
            if n != u32::MAX {
                return Ok(Id::Num(n));
            }
        }
    }
    Err(Stop::Fail(format!("failed to parse {}: '{}'", what, s)))
}

fn parse(args: &[String]) -> Result<Plan, Stop> {
    let mut plan = Plan::default();
    let mut sc = Scanner::new(args, SPECS);
    loop {
        let found = match sc.next() {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => return Err(Stop::Usage(e.to_string())),
        };
        match found.id {
            O_HELP => return Err(Stop::Help),
            O_VERSION => return Err(Stop::Version),
            O_ALL => plan.all = true,
            O_NOFORK => plan.no_fork = true,
            O_PRESERVE => plan.preserve = true,
            // The last -t wins, like any repeated option.
            O_TARGET => plan.target = Some(parse_pid(found.value.as_deref().unwrap_or(""))?),
            O_SETUID => plan.setuid = Some(parse_id(found.value.as_deref().unwrap_or(""), "uid")?),
            O_SETGID => plan.setgid = Some(parse_id(found.value.as_deref().unwrap_or(""), "gid")?),
            O_ROOT => plan.root = Some(found.value),
            O_WD => plan.wd = Some(found.value),
            O_UNSUPPORTED => {
                return Err(Stop::Fail(format!(
                    "option {} is not supported by this implementation",
                    found.spelled
                )))
            }
            id if (O_NS..O_NS + 8).contains(&id) => plan.ns[(id - O_NS) as usize] = Some(found.value),
            _ => unreachable!("option id without a handler"),
        }
    }
    plan.cmd = sc.rest().to_vec();
    check(&plan)?;
    Ok(plan)
}

/// Refuse every request that cannot be carried out in full.
fn check(plan: &Plan) -> Result<(), Stop> {
    if !plan.all && plan.ns.iter().all(Option::is_none) {
        return Err(Stop::Fail("no namespace specified".to_string()));
    }
    // A PID of 0 names no process.
    let has_target = plan.target.is_some_and(|p| p != 0);
    let needs_target = plan.all
        || plan.ns.iter().any(|n| matches!(n, Some(None)))
        || matches!(plan.root, Some(None))
        || matches!(plan.wd, Some(None))
        || plan.setuid == Some(Id::Follow)
        || plan.setgid == Some(Id::Follow);
    if needs_target && !has_target {
        return Err(Stop::Fail("no target PID specified".to_string()));
    }
    if plan.preserve && (plan.setuid.is_some() || plan.setgid.is_some()) {
        return Err(Stop::Fail(
            "--preserve-credentials cannot be combined with --setuid or --setgid".to_string(),
        ));
    }
    Ok(())
}

fn print_help() {
    println!("Usage:");
    println!(" nsenter [options] [<program> [<argument>...]]");
    println!();
    println!("Run a program with namespaces of other processes.");
    println!();
    println!("Options:");
    println!(" -a, --all              enter all namespaces of the target");
    println!(" -t, --target <pid>     target process to get namespaces from");
    println!(" -m, --mount[=<file>]   enter mount namespace");
    println!(" -u, --uts[=<file>]     enter UTS namespace (hostname etc)");
    println!(" -i, --ipc[=<file>]     enter System V IPC namespace");
    println!(" -n, --net[=<file>]     enter network namespace");
    println!(" -p, --pid[=<file>]     enter pid namespace");
    println!(" -C, --cgroup[=<file>]  enter cgroup namespace");
    println!(" -U, --user[=<file>]    enter user namespace");
    println!(" -T, --time[=<file>]    enter time namespace");
    println!(" -S, --setuid <uid>     set uid in entered namespace (or \"follow\")");
    println!(" -G, --setgid <gid>     set gid in entered namespace (or \"follow\")");
    println!("     --preserve-credentials do not touch uids or gids");
    println!(" -r, --root[=<dir>]     set the root directory");
    println!(" -w, --wd[=<dir>]       set the working directory");
    println!(" -F, --no-fork          do not fork before exec'ing <program>");
    println!();
    println!(" -h, --help             display this help");
    println!(" -V, --version          display version");
    println!();
    println!("An optional <file> or <dir> must be attached: -n<file>, --net=<file>.");
    println!("Every namespace asked for is entered, or <program> is not run.");
    println!("With --all, the user namespace is left alone when it is the caller's own.");
    println!("Not implemented (refused): -N/--net-socket, --user-parent, --keep-caps,");
    println!("-W/--wdns, -e/--env, -Z/--follow-context, -c/--join-cgroup.");
}

fn die(msg: &str) -> ExitCode {
    eprintln!("nsenter: {}", msg);
    ExitCode::FAILURE
}

/// Open a namespace file or directory. `open_rdonly` sets O_CLOEXEC, so
/// the descriptor never reaches the program that is exec'd later (an
/// inherited namespace or directory descriptor would hand it a way back
/// out), and `ValidFd` closes it when dropped.
fn open_path(p: &str) -> std::io::Result<ValidFd> {
    jxutil::open_rdonly(p)
}

/// (device, inode) of the namespace a /proc/PID/ns/* path refers to.
fn ns_identity(path: &str) -> std::io::Result<(u64, u64)> {
    let m = std::fs::metadata(path)?;
    Ok((m.dev(), m.ino()))
}

/// One namespace to enter: where it was found and the open descriptor.
struct Entry {
    kind: Kind,
    path: String,
    fd: ValidFd,
}

/// Work out the list of namespaces to enter and open every one of them.
/// All files are opened before the first setns(2): once the mount or PID
/// namespace has changed, /proc/PID no longer names the same process.
fn open_namespaces(plan: &Plan) -> Result<Vec<Entry>, String> {
    let pid = plan.target.unwrap_or(0);
    let mut out = Vec::new();
    for kind in KINDS {
        let path = match &plan.ns[kind.index()] {
            Some(Some(file)) => file.clone(),
            Some(None) => format!("/proc/{}/ns/{}", pid, kind.file()),
            None if plan.all => {
                let path = format!("/proc/{}/ns/{}", pid, kind.file());
                let own = format!("/proc/self/ns/{}", kind.file());
                if kind == Kind::User {
                    // nsenter(1): with --all the user namespace is ignored
                    // if it is the caller's own (setns(2) refuses to
                    // re-enter it). Being unable to tell is an error.
                    let theirs = ns_identity(&path).map_err(|e| format!("cannot stat {}: {}", path, e))?;
                    let ours = ns_identity(&own).map_err(|e| format!("cannot stat {}: {}", own, e))?;
                    if theirs == ours {
                        continue;
                    }
                } else if !std::path::Path::new(&own).exists() && !std::path::Path::new(&path).exists() {
                    // This kernel has no namespace of this kind at all
                    // (neither process has the file), so there is nothing
                    // to enter. A target that merely cannot be read falls
                    // through to the open below and fails there.
                    if std::path::Path::new(&format!("/proc/{}/ns", pid)).is_dir() {
                        continue;
                    }
                }
                path
            }
            None => continue,
        };
        let fd = open_path(&path).map_err(|e| format!("cannot open {}: {}", path, e))?;
        out.push(Entry { kind, path, fd });
    }
    Ok(out)
}

fn setns_one(e: &Entry) -> std::io::Result<()> {
    // SAFETY:
    //   - `e.fd` is an open descriptor.
    //   - The flag is one of the CLONE_NEW* constants; the kernel checks it
    //     against the kind of namespace the descriptor refers to and answers
    //     EINVAL on a mismatch (for example a regular file).
    let rc = unsafe { setns(e.fd.as_raw(), e.kind.flag()) };
    if rc < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Enter every namespace in `list`, or report the first one that cannot
/// be entered. Returns whether a user namespace was entered.
///
/// Order (user_namespaces(7), setns(2)): joining a namespace needs
/// CAP_SYS_ADMIN in the caller's own user namespace and in the one that
/// owns the target namespace. A privileged caller must therefore join the
/// other namespaces before it moves into a less privileged user namespace;
/// an unprivileged caller gains the capability only by joining the user
/// namespace first. So: try the others, join the user namespace, then
/// retry those that were refused with EPERM. Whatever is still refused is
/// fatal.
fn enter_all(list: &[Entry]) -> Result<bool, String> {
    let fail = |e: &Entry, err: std::io::Error| {
        format!("reassociate to namespace 'ns/{}' ({}) failed: {}", e.kind.file(), e.path, err)
    };
    let user = list.iter().find(|e| e.kind == Kind::User);
    let mut deferred: Vec<&Entry> = Vec::new();
    for e in list.iter().filter(|e| e.kind != Kind::User) {
        match setns_one(e) {
            Ok(()) => {}
            Err(err) if user.is_some() && err.raw_os_error() == Some(1) => deferred.push(e),
            Err(err) => return Err(fail(e, err)),
        }
    }
    if let Some(u) = user {
        setns_one(u).map_err(|err| fail(u, err))?;
    }
    for e in deferred {
        setns_one(e).map_err(|err| fail(e, err))?;
    }
    Ok(user.is_some())
}

/// Owner of the target process (for -S follow / -G follow).
fn target_ids(pid: u32) -> Result<(u32, u32), String> {
    let path = format!("/proc/{}", pid);
    let m = std::fs::metadata(&path).map_err(|e| format!("cannot stat {}: {}", path, e))?;
    Ok((m.uid(), m.gid()))
}

fn errno_msg(what: &str) -> String {
    format!("{} failed: {}", what, std::io::Error::last_os_error())
}

/// Set the group and user IDs the program runs with.
fn set_credentials(uid: Option<u32>, gid: Option<u32>, in_userns: bool) -> Result<(), String> {
    if let Some(gid) = gid {
        // SAFETY: size 0 with a null list drops all supplementary groups.
        if unsafe { setgroups(0, std::ptr::null()) } < 0 {
            // In a user namespace whose /proc/PID/setgroups is "deny" the
            // kernel refuses with EPERM and the groups cannot be changed at
            // all (user_namespaces(7)); everywhere else failure is fatal.
            let err = std::io::Error::last_os_error();
            if !(in_userns && err.raw_os_error() == Some(1)) {
                return Err(format!("setgroups failed: {}", err));
            }
        }
        // SAFETY: plain integer argument.
        if unsafe { setgid(gid) } < 0 {
            return Err(errno_msg("setgid()"));
        }
    }
    if let Some(uid) = uid {
        // SAFETY: plain integer argument.
        if unsafe { setuid(uid) } < 0 {
            return Err(errno_msg("setuid()"));
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let plan = match parse(&args) {
        Ok(p) => p,
        Err(Stop::Help) => {
            print_help();
            return ExitCode::SUCCESS;
        }
        Err(Stop::Version) => {
            println!("{}", VERSION);
            return ExitCode::SUCCESS;
        }
        Err(Stop::Usage(m)) => return ExitCode::from(jxutil::opts::usage_error("nsenter", &m)),
        Err(Stop::Fail(m)) => return die(&m),
    };
    let pid = plan.target.unwrap_or(0);

    // Everything that is looked up through /proc/PID or by path is
    // resolved and opened now, in the caller's namespaces.
    let namespaces = match open_namespaces(&plan) {
        Ok(v) => v,
        Err(m) => return die(&m),
    };
    if namespaces.is_empty() {
        // Only --all can end up here, on a kernel that offers no
        // namespace kind other than the caller's own user namespace.
        return die("no namespace to enter");
    }
    let open_dir = |req: &Option<Option<String>>, link: &str| -> Result<Option<ValidFd>, String> {
        match req {
            None => Ok(None),
            Some(dir) => {
                let path = dir.clone().unwrap_or_else(|| format!("/proc/{}/{}", pid, link));
                open_path(&path).map(Some).map_err(|e| format!("cannot open {}: {}", path, e))
            }
        }
    };
    let root_fd = match open_dir(&plan.root, "root") {
        Ok(v) => v,
        Err(m) => return die(&m),
    };
    let wd_fd = match open_dir(&plan.wd, "cwd") {
        Ok(v) => v,
        Err(m) => return die(&m),
    };
    let follow = if plan.setuid == Some(Id::Follow) || plan.setgid == Some(Id::Follow) {
        match target_ids(pid) {
            Ok(v) => Some(v),
            Err(m) => return die(&m),
        }
    } else {
        None
    };

    let in_userns = match enter_all(&namespaces) {
        Ok(v) => v,
        Err(m) => return die(&m),
    };
    let forks = namespaces.iter().any(|e| e.kind == Kind::Pid) && !plan.no_fork;
    drop(namespaces);

    if let Some(fd) = &root_fd {
        // SAFETY: `fd` is an open descriptor.
        if unsafe { fchdir(fd.as_raw()) } < 0 {
            return die(&errno_msg("change directory by root file descriptor"));
        }
        // SAFETY: "." is a NUL-terminated literal.
        if unsafe { chroot(c".".as_ptr()) } < 0 {
            return die(&errno_msg("chroot"));
        }
        // SAFETY: "/" is a NUL-terminated literal.
        if unsafe { chdir(c"/".as_ptr()) } < 0 {
            return die(&errno_msg("change directory to the new root"));
        }
    }
    if let Some(fd) = &wd_fd {
        // SAFETY: `fd` is an open descriptor.
        if unsafe { fchdir(fd.as_raw()) } < 0 {
            return die(&errno_msg("change directory by working directory file descriptor"));
        }
    }
    drop(root_fd);
    drop(wd_fd);

    // The PID namespace only applies to children, so the program has to
    // be one (pid_namespaces(7)).
    if forks {
        // SAFETY: fork() takes no arguments. This process has a single
        // thread, so the child may keep using the allocator.
        let child = unsafe { fork() };
        if child < 0 {
            return die(&errno_msg("fork"));
        }
        if child > 0 {
            return wait_for(child);
        }
    }

    // Credentials: entering a user namespace means running as its root
    // unless told otherwise; -S/-G apply with or without -U.
    if !plan.preserve {
        let pick = |want: Option<Id>, followed: Option<u32>| match want {
            Some(Id::Num(n)) => Some(n),
            Some(Id::Follow) => followed,
            None if in_userns => Some(0),
            None => None,
        };
        let uid = pick(plan.setuid, follow.map(|f| f.0));
        let gid = pick(plan.setgid, follow.map(|f| f.1));
        if let Err(m) = set_credentials(uid, gid, in_userns) {
            return die(&m);
        }
    }

    exec_command(&plan.cmd)
}

/// Wait for the forked program and pass its fate on.
fn wait_for(child: i32) -> ExitCode {
    let mut status: i32 = 0;
    loop {
        // SAFETY: `child` is the PID fork() just returned; `&mut status`
        // is a valid, writable i32; options 0 blocks until it ends.
        let r = unsafe { waitpid(child, &mut status, 0) };
        if r >= 0 {
            break;
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(4) {
            eprintln!("nsenter: waitpid failed: {}", err);
            return ExitCode::FAILURE;
        }
    }
    if (status & 0x7f) == 0 {
        // Exited: same status.
        return ExitCode::from(((status >> 8) & 0xff) as u8);
    }
    // Killed by a signal: die the same way so the caller's shell sees it,
    // and fall back to the 128+N convention if the signal does not end us.
    let sig = status & 0x7f;
    // SAFETY: plain integers; getpid() cannot fail.
    unsafe {
        kill(getpid(), sig);
    }
    ExitCode::from(128u8.saturating_add(sig as u8))
}

fn exec_command(cmd: &[String]) -> ExitCode {
    let argv: Vec<String> = if cmd.is_empty() {
        vec![std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/sh".to_string())]
    } else {
        cmd.to_vec()
    };
    let cargs: Vec<CString> = match argv.iter().map(|s| CString::new(s.as_str())).collect() {
        Ok(v) => v,
        Err(_) => {
            eprintln!("nsenter: NUL byte in command");
            return ExitCode::FAILURE;
        }
    };
    let mut ptrs: Vec<*const c_char> = cargs.iter().map(|c| c.as_ptr()).collect();
    ptrs.push(std::ptr::null());
    // SAFETY:
    //   - `ptrs` is a NULL-terminated array of pointers to NUL-terminated
    //     strings owned by `cargs`, which outlives the call.
    //   - On success execvp does not return.
    unsafe {
        execvp(ptrs[0], ptrs.as_ptr());
    }
    let err = std::io::Error::last_os_error();
    eprintln!("nsenter: failed to execute {}: {}", argv[0], err);
    // 127: not found, 126: found but cannot be run (shell convention).
    ExitCode::from(if err.raw_os_error() == Some(2) { 127 } else { 126 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(words: &[&str]) -> Result<Plan, Stop> {
        let v: Vec<String> = words.iter().map(|s| s.to_string()).collect();
        parse(&v)
    }

    fn fail(words: &[&str]) -> String {
        match p(words) {
            Err(Stop::Fail(m)) | Err(Stop::Usage(m)) => m,
            other => panic!("{:?} was accepted: {:?}", words, other),
        }
    }

    #[test]
    fn a_namespace_without_a_source_is_refused() {
        assert_eq!(fail(&["-n", "id"]), "no target PID specified");
        assert_eq!(fail(&["--net", "id"]), "no target PID specified");
        assert_eq!(fail(&["-a", "id"]), "no target PID specified");
        assert_eq!(fail(&["-t", "0", "-n", "id"]), "no target PID specified");
        assert_eq!(fail(&["-m", "-u", "-i", "-n", "-p", "true"]), "no target PID specified");
        // One namespace by file, one that needs a target that is missing.
        assert_eq!(fail(&["--net=/run/netns/x", "-u", "id"]), "no target PID specified");
        // A separate word is never the optional file.
        assert_eq!(fail(&["--net", "/proc/1/ns/net", "id"]), "no target PID specified");
    }

    #[test]
    fn a_bad_pid_is_refused() {
        assert_eq!(fail(&["--target=", "--net", "id"]), "failed to parse pid: ''");
        assert_eq!(fail(&["--target=abc", "-a", "id"]), "failed to parse pid: 'abc'");
        assert_eq!(fail(&["-t", "-5", "-n", "id"]), "failed to parse pid: '-5'");
        assert_eq!(fail(&["-t", "8x", "-n", "id"]), "failed to parse pid: '8x'");
        assert_eq!(fail(&["-t", "8 ", "-n", "id"]), "failed to parse pid: '8 '");
        assert_eq!(fail(&["-t", "99999999999999999999", "-n", "id"]), "failed to parse pid: '99999999999999999999'");
        assert_eq!(fail(&["-t", "1:2", "-n", "id"]), "failed to parse pid: '1:2'");
    }

    #[test]
    fn nothing_requested_is_refused() {
        assert_eq!(fail(&["true"]), "no namespace specified");
        assert_eq!(fail(&["-t", "1", "id"]), "no namespace specified");
        assert_eq!(fail(&["-t", "1", "-S", "12", "id"]), "no namespace specified");
        assert_eq!(fail(&["-t", "1", "-r", "-w", "pwd"]), "no namespace specified");
    }

    #[test]
    fn unknown_and_unsupported_options_are_refused() {
        assert_eq!(fail(&["--bogus", "true"]), "unrecognized option '--bogus'");
        assert_eq!(fail(&["-t", "1", "-x", "true"]), "invalid option -- 'x'");
        assert_eq!(fail(&["-t"]), "option requires an argument -- 't'");
        for o in ["-e", "--env", "-c", "--join-cgroup", "-Z", "--keep-caps", "--user-parent", "-N3", "-W"] {
            let m = fail(&["-t", "1", "-n", o, "true"]);
            assert!(m.contains("is not supported"), "{}: {}", o, m);
        }
        assert!(fail(&["-t", "1", "-U", "--preserve-credentials", "-S", "0", "true"]).contains("cannot be combined"));
    }

    #[test]
    fn accepted_forms() {
        let plan = p(&["-t", "7", "-n", "-u", "ip", "link"]).unwrap();
        assert_eq!(plan.target, Some(7));
        assert_eq!(plan.ns[Kind::Net.index()], Some(None));
        assert_eq!(plan.ns[Kind::Uts.index()], Some(None));
        assert_eq!(plan.ns[Kind::Mount.index()], None);
        assert_eq!(plan.cmd, vec!["ip", "link"]);

        let plan = p(&["-t7", "-Fp", "--", "sh", "-c", "x"]).unwrap();
        assert!(plan.no_fork);
        assert_eq!(plan.ns[Kind::Pid.index()], Some(None));
        assert_eq!(plan.cmd, vec!["sh", "-c", "x"]);

        // File forms need no target.
        let plan = p(&["-n/run/netns/a", "true"]).unwrap();
        assert_eq!(plan.ns[Kind::Net.index()], Some(Some("/run/netns/a".into())));
        let plan = p(&["--net=/run/netns/a", "--time=/t", "true"]).unwrap();
        assert_eq!(plan.ns[Kind::Time.index()], Some(Some("/t".into())));

        // The last target wins; + and leading blanks are accepted.
        assert_eq!(p(&["-t", "1", "-n", "-t", " +8", "true"]).unwrap().target, Some(8));
        // Unique long prefixes.
        let plan = p(&["--tar", "1", "--mou", "--all", "true"]).unwrap();
        assert!(plan.all);
        assert_eq!(plan.ns[Kind::Mount.index()], Some(None));
        // -a with one namespace taken from a file.
        let plan = p(&["-a", "-t", "1", "--net=/x", "true"]).unwrap();
        assert_eq!(plan.ns[Kind::Net.index()], Some(Some("/x".into())));

        let plan = p(&["-t", "1", "-U", "-S", "5", "-G", "follow", "-r", "-w/tmp", "id"]).unwrap();
        assert_eq!(plan.setuid, Some(Id::Num(5)));
        assert_eq!(plan.setgid, Some(Id::Follow));
        assert_eq!(plan.root, Some(None));
        assert_eq!(plan.wd, Some(Some("/tmp".into())));
    }

    #[test]
    fn help_and_version() {
        assert_eq!(p(&["--help"]), Err(Stop::Help));
        assert_eq!(p(&["-V"]), Err(Stop::Version));
    }

    #[test]
    fn kinds_match_their_tables() {
        for (i, k) in KINDS.iter().enumerate() {
            assert_eq!(k.index(), i);
        }
        // Every namespace option id maps to the kind its letter names.
        let by_long = |name: &str| SPECS.iter().find(|s| s.long == Some(name)).unwrap().id - O_NS;
        assert_eq!(by_long("user") as usize, Kind::User.index());
        assert_eq!(by_long("cgroup") as usize, Kind::Cgroup.index());
        assert_eq!(by_long("ipc") as usize, Kind::Ipc.index());
        assert_eq!(by_long("uts") as usize, Kind::Uts.index());
        assert_eq!(by_long("net") as usize, Kind::Net.index());
        assert_eq!(by_long("pid") as usize, Kind::Pid.index());
        assert_eq!(by_long("mount") as usize, Kind::Mount.index());
        assert_eq!(by_long("time") as usize, Kind::Time.index());
    }
}
