//! chsh — change a user's login shell.
//! Clean-room implementation for jonerix:
//!   - run with no args: prints a numbered list of /bin shells and prompts
//!   - `-l`, `--list`, `--list-shells`: just list the shells
//!   - `-n N`, `--select-number N`: pick the Nth shell from the list
//!   - `-s SHELL` or bare SHELL: pick by path or short name
//!   - only the shells `-l` lists are accepted: files in /bin, also once
//!     symlinks are followed, that /etc/shells names or that are known
//!     shells
//!   - root (real and effective) rewrites /etc/passwd itself, holding the
//!     record lock on /etc/.pwd.lock and the shadow tools' lock
//!     /etc/passwd.lock (see jxutil::pwfile), through a new file renamed
//!     into place, keeping the old one as /etc/passwd-
//!   - anyone else is handed to /bin/shadow-chsh, the set-user-ID
//!     program that authenticates the caller (we are not setuid)
//! No util-linux source consulted.

use jxutil::opts::{spec, Arg, Scanner, Spec};
use jxutil::pwfile::{self, Entry};
use jxutil::syscall::{geteuid, getuid, runs_with_raised_privileges};
use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::io::{self, BufRead, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const SHADOW_CHSH: &str = "/bin/shadow-chsh";
const BIN: &str = "/bin";
const PASSWD: &str = "/etc/passwd";
const SHELLS: &str = "/etc/shells";
const VERSION: &str = concat!("chsh from jonerix-util ", env!("CARGO_PKG_VERSION"));

/// Environment variables that point chsh at other files. They exist for
/// the test suite.
const PASSWD_HOOK: &str = "JONERIX_PASSWD_FILE";
const SHELLS_HOOK: &str = "JONERIX_SHELLS_FILE";

/// Whether the file overrides may be honoured.
///
/// A caller who controls the environment of a privileged chsh could use
/// them to make root rewrite or append to a file of the caller's choice.
/// So they are dropped whenever chsh has privileges its invoker lacks
/// (set-user-ID execution) and whenever root acts for somebody else: under
/// sudo or doas, which leave SUDO_UID / DOAS_USER behind, or after `su -p`
/// and similar, where USER or LOGNAME still name the original user.
fn hooks_allowed(uid: u32, euid: u32, var: &dyn Fn(&str) -> Option<String>) -> bool {
    if runs_with_raised_privileges() || uid != euid {
        return false;
    }
    if euid != 0 {
        // No privileges: the files are opened with the caller's own rights.
        return true;
    }
    if ["SUDO_UID", "SUDO_USER", "SUDO_COMMAND", "DOAS_USER"].iter().any(|v| var(v).is_some()) {
        return false;
    }
    ["USER", "LOGNAME"].iter().all(|v| var(v).is_none_or(|name| name == "root"))
}

const O_HELP: u32 = 1;
const O_LIST: u32 = 2;
const O_SHELL: u32 = 3;
const O_NUMBER: u32 = 4;
const O_VERSION: u32 = 5;

const SPECS: &[Spec] = &[
    spec(O_HELP, Some('h'), Some("help"), Arg::None),
    spec(O_LIST, Some('l'), Some("list"), Arg::None),
    spec(O_LIST, None, Some("list-shells"), Arg::None),
    spec(O_SHELL, Some('s'), Some("shell"), Arg::Required),
    spec(O_NUMBER, Some('n'), Some("select-number"), Arg::Required),
    spec(O_VERSION, Some('V'), Some("version"), Arg::None),
];

fn main() -> ExitCode {
    // SAFETY: getuid() and geteuid() take no arguments and cannot fail.
    let (uid, euid) = unsafe { (getuid(), geteuid()) };
    let hooks = hooks_allowed(uid, euid, &|v| env::var(v).ok());
    let pick_path = |var: &str, default: &str| match env::var(var) {
        Ok(p) if hooks => p,
        Ok(_) => {
            eprintln!("chsh: ignoring {} (not honoured when chsh runs with privileges for another user)", var);
            default.to_string()
        }
        Err(_) => default.to_string(),
    };
    let passwd_path = pick_path(PASSWD_HOOK, PASSWD);
    let shells_path = pick_path(SHELLS_HOOK, SHELLS);

    let mut list_only = false;
    let mut shell_arg: Option<String> = None;
    let mut user_arg: Option<String> = None;
    let mut number: Option<usize> = None;

    // Options and operands may be mixed; "--" ends the options.
    let all: Vec<String> = env::args().skip(1).collect();
    let mut args: &[String] = &all;
    let mut operands: Vec<String> = Vec::new();
    loop {
        let mut sc = Scanner::new(args, SPECS);
        loop {
            let found = match sc.next() {
                Ok(Some(f)) => f,
                Ok(None) => break,
                Err(e) => return ExitCode::from(jxutil::opts::usage_error("chsh", &e)),
            };
            let value = found.value.unwrap_or_default();
            match found.id {
                O_HELP => {
                    print_usage();
                    return ExitCode::SUCCESS;
                }
                O_VERSION => {
                    println!("{}", VERSION);
                    return ExitCode::SUCCESS;
                }
                O_LIST => list_only = true,
                O_SHELL => shell_arg = Some(value),
                O_NUMBER => match value.parse::<usize>() {
                    Ok(n) if n >= 1 => number = Some(n),
                    _ => {
                        eprintln!("chsh: --select-number wants a positive integer, got {}", value);
                        return ExitCode::FAILURE;
                    }
                },
                _ => unreachable!("option id without a handler"),
            }
        }
        let rest = sc.rest();
        if sc.ended_by_dashes() {
            operands.extend_from_slice(rest);
            break;
        }
        match rest.split_first() {
            Some((first, more)) => {
                operands.push(first.clone());
                args = more;
            }
            None => break,
        }
    }
    for arg in operands {
        if shell_arg.is_none() && number.is_none() {
            shell_arg = Some(arg);
        } else if user_arg.is_none() {
            user_arg = Some(arg);
        } else {
            eprintln!("chsh: unexpected argument '{}'", arg);
            return ExitCode::FAILURE;
        }
    }

    let shells = list_shells(&shells_path, Path::new(BIN));

    if list_only {
        for shell in &shells {
            println!("{}", shell.display());
        }
        return ExitCode::SUCCESS;
    }

    let entries = match fs::read_to_string(&passwd_path) {
        Ok(text) => pwfile::parse(&text),
        Err(err) => {
            eprintln!("chsh: cannot read {}: {}", passwd_path, err);
            return ExitCode::FAILURE;
        }
    };

    let Some(current) = current_user(&entries, uid) else {
        eprintln!("chsh: current uid {} not found in {}", uid, passwd_path);
        return ExitCode::FAILURE;
    };

    // Only a caller who really is root may act on other users or write the
    // file. A set-user-ID chsh run by somebody else is that somebody.
    let is_root = uid == 0 && euid == 0;
    let target_user = user_arg.clone().unwrap_or_else(|| current.name.clone());
    if !is_root && target_user != current.name {
        eprintln!("chsh: only root can change another user's shell");
        return ExitCode::FAILURE;
    }

    let Some(target_entry) = entries.iter().find(|entry| entry.name == target_user) else {
        eprintln!("chsh: user '{}' not found", target_user);
        return ExitCode::FAILURE;
    };

    // Resolve the requested shell. Three paths:
    //   --select-number N -> shells[N-1]
    //   shell_arg / bare positional -> resolve_shell()
    //   nothing -> interactive prompt with the numbered list
    let shell_token = if let Some(n) = number {
        let Some(picked) = shells.get(n - 1) else {
            eprintln!(
                "chsh: --select-number {} is out of range (have {} shell(s)); run `chsh -l` to see them",
                n,
                shells.len()
            );
            return ExitCode::FAILURE;
        };
        picked.to_string_lossy().into_owned()
    } else if let Some(s) = shell_arg.clone() {
        s
    } else {
        match interactive_pick(&shells, &target_entry.shell) {
            Ok(Some(token)) => token,
            Ok(None) => return ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("chsh: {}", err);
                return ExitCode::FAILURE;
            }
        }
    };

    let shell_path = match resolve_shell(&shell_token, Path::new(BIN), &shells, &shells_path) {
        Ok(path) => path,
        Err(err) => {
            eprintln!("chsh: {}", err);
            return ExitCode::FAILURE;
        }
    };

    if target_entry.shell == shell_path {
        println!("{} already uses {}", target_user, shell_path);
        return ExitCode::SUCCESS;
    }

    // Root writes directly. Everybody else is handed to shadow-chsh for
    // the privileged write: it is the set-user-ID program, and it
    // authenticates the caller.
    if is_root {
        match change_shell(&passwd_path, &shells_path, &target_user, &shell_path) {
            Ok(old) => {
                println!("{}: {} -> {}", target_user, old, shell_path);
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("chsh: {}", err);
                ExitCode::FAILURE
            }
        }
    } else {
        delegate_to_shadow_chsh(&shell_path, &target_user, &current.name)
    }
}

/// Record `shell` for `user` in the passwd file. Returns the old shell.
///
/// The file is read again after the lock is held: whatever another
/// writer changed while we were prompting is kept.
fn change_shell(passwd_path: &str, shells_path: &str, user: &str, shell: &str) -> Result<String, String> {
    let lock = pwfile::lock(passwd_path, pwfile::LOCK_PATIENCE)
        .map_err(|e| format!("cannot lock {}: {}; try again later", passwd_path, e))?;
    let text = fs::read_to_string(passwd_path).map_err(|e| format!("cannot read {}: {}", passwd_path, e))?;
    let old = pwfile::parse(&text)
        .into_iter()
        .find(|e| e.name == user)
        .map(|e| e.shell)
        .ok_or_else(|| format!("user '{}' not found", user))?;
    let new = pwfile::with_shell(&text, user, shell).map_err(|e| format!("cannot update {}: {}", passwd_path, e))?;
    ensure_shells_contains(shells_path, shell, &lock).map_err(|e| format!("cannot update {}: {}", shells_path, e))?;
    pwfile::replace(passwd_path, new.as_bytes(), true, Some(&lock))
        .map_err(|e| format!("cannot update {}: {}", passwd_path, e))?;
    Ok(old)
}

/// Show the numbered list of shells, mark the user's current shell, and prompt.
/// Returns Ok(None) if the user cancels.
fn interactive_pick(shells: &[PathBuf], current_shell: &str) -> io::Result<Option<String>> {
    if shells.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no login shells available under /bin",
        ));
    }

    let stdout = io::stdout();
    let mut out = stdout.lock();
    writeln!(out, "Available login shells (jonerix accepts only /bin):")?;
    writeln!(out)?;
    for (idx, shell) in shells.iter().enumerate() {
        let path = shell.to_string_lossy();
        let suffix = symlink_target_note(shell);
        let marker = if path == current_shell { " *" } else { "" };
        writeln!(out, "  {:>2}) {}{}{}", idx + 1, path, suffix, marker)?;
    }
    writeln!(out)?;
    writeln!(out, "* = your current shell")?;
    writeln!(out)?;
    write!(
        out,
        "Pick by number (1-{}), name (e.g. brash), or absolute path. Press Enter or 'q' to cancel: ",
        shells.len()
    )?;
    out.flush()?;
    drop(out);

    let stdin = io::stdin();
    let mut line = String::new();
    stdin.lock().read_line(&mut line)?;
    let answer = line.trim();
    if answer.is_empty() || answer.eq_ignore_ascii_case("q") {
        return Ok(None);
    }
    if let Ok(n) = answer.parse::<usize>() {
        let Some(picked) = shells.get(n.saturating_sub(1)) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("'{}' is out of range; have {} shell(s)", n, shells.len()),
            ));
        };
        return Ok(Some(picked.to_string_lossy().into_owned()));
    }
    Ok(Some(answer.to_string()))
}

/// Best-effort " -> target" annotation when the entry is a symlink (e.g. /bin/bash -> brash).
fn symlink_target_note(path: &Path) -> String {
    match fs::read_link(path) {
        Ok(target) => format!(" -> {}", target.display()),
        Err(_) => String::new(),
    }
}

/// We are not setuid, so a non-root caller cannot rewrite /etc/passwd directly.
/// Hand off to shadow-chsh, the set-user-ID program that does.
fn delegate_to_shadow_chsh(shell_path: &str, target_user: &str, caller: &str) -> ExitCode {
    if !is_executable(Path::new(SHADOW_CHSH)) {
        eprintln!(
            "chsh: cannot rewrite /etc/passwd as a non-root user, and {} is not installed.\n\
             Run `sudo chsh -s {}` (or rerun this command as root).",
            SHADOW_CHSH, shell_path
        );
        return ExitCode::FAILURE;
    }

    let mut cmd = Command::new(SHADOW_CHSH);
    cmd.arg("-s").arg(shell_path);
    if target_user != caller {
        cmd.arg(target_user);
    }
    let err = cmd.exec();
    eprintln!("chsh: failed to exec {}: {}", SHADOW_CHSH, err);
    ExitCode::FAILURE
}

fn print_usage() {
    println!("Usage: chsh                          # interactive: list shells, prompt to pick");
    println!("       chsh -l | --list              # list available login shells");
    println!("       chsh -n N | --select-number N # pick the Nth shell from the list");
    println!("       chsh -s SHELL [USER]          # set USER's shell (default: caller)");
    println!("       chsh SHELL [USER]             # same as -s");
    println!("       chsh -V | --version           # print the version");
    println!();
    println!("Login shells are the ones chsh -l lists: files in /bin, also after symlinks");
    println!("are followed, that /etc/shells names or that are known shells (sh, mksh,");
    println!("brash, bash, zsh and others). Root adds a chosen shell to /etc/shells if it");
    println!("is not listed there yet.");
    println!("Run as root (or via sudo) to change other users' shells.");
    println!("--list-shells is accepted as another name for --list.");
}

fn current_user(entries: &[Entry], uid: u32) -> Option<Entry> {
    entries.iter().find(|entry| entry.uid == Some(uid)).cloned()
}

/// The path `token` names, if it is one of `shells` (what `chsh -l`
/// lists); otherwise why it is not.
fn resolve_shell(token: &str, bin: &Path, shells: &[PathBuf], shells_path: &str) -> Result<String, String> {
    let candidate = if token.contains('/') { PathBuf::from(token) } else { bin.join(token) };

    if candidate.parent() != Some(bin) {
        return Err(format!(
            "{} is outside {}; jonerix login shells must live in {}",
            candidate.display(),
            bin.display(),
            bin.display()
        ));
    }
    if shells.contains(&candidate) {
        return Ok(candidate.to_string_lossy().into_owned());
    }
    if !is_executable(&candidate) {
        return Err(format!("{} is not an executable shell", candidate.display()));
    }
    if !is_login_shell(&candidate, bin) {
        let real = fs::canonicalize(&candidate).map(|p| p.display().to_string()).unwrap_or_default();
        return Err(format!("{} leads to {}, outside {}", candidate.display(), real, bin.display()));
    }
    Err(format!(
        "{} is not a login shell: {} does not name it and it is not a known shell (see chsh -l)",
        candidate.display(),
        shells_path
    ))
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    meta.is_file() && (meta.permissions().mode() & 0o111) != 0
}

/// Directly in `bin` by name and, once symlinks are followed, an
/// executable regular file directly in `bin` as well.
fn is_login_shell(path: &Path, bin: &Path) -> bool {
    if path.parent() != Some(bin) || path.file_name().is_none() {
        return false;
    }
    let (Ok(real), Ok(real_bin)) = (fs::canonicalize(path), fs::canonicalize(bin)) else {
        return false;
    };
    real.parent() == Some(real_bin.as_path()) && is_executable(&real)
}

/// The shells chsh accepts: those the shells file names and those in
/// `bin` with the name of a known shell, if they are login shells by
/// `is_login_shell`.
fn list_shells(shells_path: &str, bin: &Path) -> Vec<PathBuf> {
    let mut shells = BTreeSet::new();

    if let Ok(data) = fs::read_to_string(shells_path) {
        for line in data.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            shells.insert(PathBuf::from(line));
        }
    }

    if let Ok(entries) = fs::read_dir(bin) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.file_name().and_then(|s| s.to_str()).is_some_and(looks_like_shell) {
                shells.insert(path);
            }
        }
    }

    shells.into_iter().filter(|p| is_login_shell(p, bin)).collect()
}

fn looks_like_shell(name: &str) -> bool {
    matches!(
        name,
        "sh" | "ash"
            | "dash"
            | "bash"
            | "brash"
            | "rash"
            | "mksh"
            | "lksh"
            | "ksh"
            | "oksh"
            | "zsh"
            | "fish"
            | "yash"
            | "xonsh"
            | "nu"
    )
}

fn ensure_shells_contains(shells_path: &str, shell_path: &str, lock: &pwfile::Lock) -> io::Result<()> {
    let mut lines = if let Ok(data) = fs::read_to_string(shells_path) {
        data.lines()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
    } else {
        vec![
            "# /etc/shells — valid login shells".to_string(),
            "/bin/sh".to_string(),
            "/bin/mksh".to_string(),
        ]
    };

    if lines.iter().any(|line| line.trim() == shell_path) {
        return Ok(());
    }

    lines.push(shell_path.to_string());
    pwfile::replace(shells_path, format!("{}\n", lines.join("\n")).as_bytes(), false, Some(lock))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allowed(uid: u32, euid: u32, env: &[(&str, &str)]) -> bool {
        hooks_allowed(uid, euid, &|v| env.iter().find(|(k, _)| *k == v).map(|(_, val)| val.to_string()))
    }

    #[test]
    fn hooks_are_for_callers_who_gain_nothing() {
        // An ordinary user, also one who came through sudo -u.
        assert!(allowed(1000, 1000, &[]));
        assert!(allowed(1000, 1000, &[("SUDO_UID", "0"), ("USER", "alice")]));
        // Plain root.
        assert!(allowed(0, 0, &[]));
        assert!(allowed(0, 0, &[("USER", "root"), ("LOGNAME", "root")]));
    }

    #[test]
    fn hooks_are_dropped_for_root_acting_for_someone_else() {
        for marker in ["SUDO_UID", "SUDO_USER", "SUDO_COMMAND", "DOAS_USER"] {
            assert!(!allowed(0, 0, &[(marker, "1000")]), "{}", marker);
        }
        assert!(!allowed(0, 0, &[("USER", "alice")]));
        assert!(!allowed(0, 0, &[("USER", "root"), ("LOGNAME", "alice")]));
        // Set-user-ID execution: real and effective IDs differ.
        assert!(!allowed(1000, 0, &[]));
        assert!(!allowed(0, 1000, &[]));
    }

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("jxutil-chsh-{}-{}", tag, std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn program(path: &Path, mode: u32) {
        fs::write(path, "#!/bin/sh\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn shells_outside_bin_are_refused() {
        let shells = list_shells("/nonexistent/shells", Path::new(BIN));
        let r = |t: &str| resolve_shell(t, Path::new(BIN), &shells, "/etc/shells");
        assert!(r("/usr/bin/env").unwrap_err().contains("outside /bin"));
        assert!(r("../etc/passwd").unwrap_err().contains("outside /bin"));
        assert!(r("/bin/no-such-shell-here").unwrap_err().contains("not an executable shell"));
        assert_eq!(r("sh").unwrap(), "/bin/sh");
    }

    /// Only what `chsh -l` lists is accepted: not any program in bin, and
    /// not a shell's name that leads out of bin.
    #[test]
    fn only_listed_login_shells_are_accepted() {
        let d = scratch("rules");
        let bin = d.join("bin");
        let out = d.join("tmp");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(&out).unwrap();
        program(&bin.join("mksh"), 0o755);
        program(&bin.join("rm"), 0o755);
        program(&bin.join("cat"), 0o755);
        program(&bin.join("fish"), 0o644);
        program(&out.join("evil"), 0o755);
        std::os::unix::fs::symlink("mksh", bin.join("bash")).unwrap();
        std::os::unix::fs::symlink(out.join("evil"), bin.join("zsh")).unwrap();
        std::os::unix::fs::symlink("../tmp/evil", bin.join("sh")).unwrap();
        // The shells file names cat, a program outside bin, and the
        // symlink that leads out.
        let shells_file = d.join("shells");
        let listed = format!("# shells\n{0}/cat\n{1}/evil\n{0}/zsh\n", bin.display(), out.display());
        fs::write(&shells_file, listed).unwrap();
        let shells_path = shells_file.to_string_lossy().into_owned();

        let shells = list_shells(&shells_path, &bin);
        assert_eq!(shells, [bin.join("bash"), bin.join("cat"), bin.join("mksh")]);
        let r = |t: &str| resolve_shell(t, &bin, &shells, &shells_path);
        assert_eq!(r("mksh").unwrap(), bin.join("mksh").to_string_lossy());
        assert_eq!(r("bash").unwrap(), bin.join("bash").to_string_lossy());
        assert_eq!(r("cat").unwrap(), bin.join("cat").to_string_lossy());
        assert!(r("rm").unwrap_err().contains("is not a login shell"), "{:?}", r("rm"));
        assert!(r("zsh").unwrap_err().contains("outside"), "{:?}", r("zsh"));
        assert!(r("sh").unwrap_err().contains("outside"), "{:?}", r("sh"));
        assert!(r("fish").unwrap_err().contains("not an executable shell"), "{:?}", r("fish"));
        assert!(r(&out.join("evil").to_string_lossy()).unwrap_err().contains("outside"));
        let _ = fs::remove_dir_all(&d);
    }
}
