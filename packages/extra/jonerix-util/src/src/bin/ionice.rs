//! ionice — get/set I/O scheduling class and priority for a process.
//! Clean-room implementation driving the ioprio_get(2) / ioprio_set(2)
//! Linux syscalls directly. No util-linux source consulted.
//!
//! Reference:
//!   - ionice(1) man page (behavioural spec)
//!   - ioprio_set(2), ioprio_get(2) man pages
//!   - linux/ioprio.h UAPI constants (class/data bit packing)
//!   - Documentation/block/ioprio.rst
//!
//! Synopsis (ionice(1)):
//!   ionice [-c class] [-n level] [-t] -p PID...
//!   ionice [-c class] [-n level] [-t] -P PGID...
//!   ionice [-c class] [-n level] [-t] -u UID...
//!   ionice [-c class] [-n level] [-t] command [argument...]

#![deny(unsafe_op_in_unsafe_fn)]

use jxutil::opts::{spec, Arg, Scanner, Spec};
use jxutil::syscall::*;
use std::ffi::CString;
use std::os::raw::c_char;
use std::process::ExitCode;

const VERSION: &str = concat!("ionice from jonerix-util ", env!("CARGO_PKG_VERSION"));

/// Priority level used when a class takes one and none was given
/// (ionice(1): "The default priority level is 4").
const DEFAULT_LEVEL: i32 = 4;

const O_CLASS: u32 = 1;
const O_LEVEL: u32 = 2;
const O_PID: u32 = 3;
const O_PGID: u32 = 4;
const O_UID: u32 = 5;
const O_IGNORE: u32 = 6;
const O_HELP: u32 = 7;
const O_VERSION: u32 = 8;

const SPECS: &[Spec] = &[
    spec(O_CLASS, Some('c'), Some("class"), Arg::Required),
    spec(O_LEVEL, Some('n'), Some("classdata"), Arg::Required),
    spec(O_PID, Some('p'), Some("pid"), Arg::Required),
    spec(O_PGID, Some('P'), Some("pgid"), Arg::Required),
    spec(O_IGNORE, Some('t'), Some("ignore"), Arg::None),
    spec(O_UID, Some('u'), Some("uid"), Arg::Required),
    spec(O_HELP, Some('h'), Some("help"), Arg::None),
    spec(O_VERSION, Some('V'), Some("version"), Arg::None),
];

/// What the IDs on the command line are.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Who {
    Process,
    Group,
    User,
}

impl Who {
    fn kernel(self) -> i32 {
        match self {
            Who::Process => IOPRIO_WHO_PROCESS,
            Who::Group => IOPRIO_WHO_PGRP,
            Who::User => IOPRIO_WHO_USER,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Who::Process => "PID",
            Who::Group => "PGID",
            Who::User => "UID",
        }
    }
}

/// A parsed command line.
#[derive(PartialEq, Eq, Debug)]
enum Action {
    Help,
    Version,
    /// Print the priority of each ID (of this process when the list is empty).
    Show { who: Who, ids: Vec<i32> },
    /// Set the priority of each ID.
    Set { who: Who, ids: Vec<i32>, prio: IoPriority, ignore: bool },
    /// Set our own priority, then become `cmd`.
    Run { prio: IoPriority, ignore: bool, cmd: Vec<String> },
}

/// The parsed action plus the notes to print before acting.
#[derive(PartialEq, Eq, Debug)]
struct Parsed {
    action: Action,
    notes: Vec<String>,
}

#[derive(PartialEq, Eq, Debug)]
enum Stop {
    /// Malformed command line: message, then the "Try --help" hint.
    Usage(String),
    /// A bad value: message only.
    Fail(String),
}

fn parse_class(s: &str) -> Result<i32, Stop> {
    let class = match s.to_ascii_lowercase().as_str() {
        "0" | "none" => IOPRIO_CLASS_NONE,
        "1" | "realtime" | "rt" => IOPRIO_CLASS_RT,
        "2" | "best-effort" | "be" => IOPRIO_CLASS_BE,
        "3" | "idle" => IOPRIO_CLASS_IDLE,
        _ => return Err(Stop::Fail(format!("unknown scheduling class: '{}'", s))),
    };
    Ok(class)
}

fn class_name(c: i32) -> &'static str {
    match c {
        IOPRIO_CLASS_NONE => "none",
        IOPRIO_CLASS_RT => "realtime",
        IOPRIO_CLASS_BE => "best-effort",
        IOPRIO_CLASS_IDLE => "idle",
        _ => "unknown",
    }
}

fn parse_level(s: &str) -> Result<i32, Stop> {
    match s.parse::<i32>() {
        Ok(n) if (0..=7).contains(&n) && s.bytes().all(|b| b.is_ascii_digit()) => Ok(n),
        _ => Err(Stop::Fail(format!("invalid class data argument: '{}' (priority levels are 0-7)", s))),
    }
}

fn parse_id(s: &str, who: Who) -> Result<i32, Stop> {
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(n) = s.parse::<i32>() {
            return Ok(n);
        }
    }
    Err(Stop::Fail(format!("invalid {} argument: '{}'", who.label(), s)))
}

fn parse(args: &[String]) -> Result<Parsed, Stop> {
    let mut class: Option<i32> = None;
    let mut level: Option<i32> = None;
    let mut target: Option<(Who, i32)> = None;
    let mut ignore = false;

    let mut sc = Scanner::new(args, SPECS);
    loop {
        let found = match sc.next() {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => return Err(Stop::Usage(e.to_string())),
        };
        let value = found.value.as_deref().unwrap_or("");
        match found.id {
            O_HELP => return Ok(Parsed { action: Action::Help, notes: Vec::new() }),
            O_VERSION => return Ok(Parsed { action: Action::Version, notes: Vec::new() }),
            O_IGNORE => ignore = true,
            O_CLASS => class = Some(parse_class(value)?),
            O_LEVEL => level = Some(parse_level(value)?),
            O_PID | O_PGID | O_UID => {
                if target.is_some() {
                    return Err(Stop::Fail("can handle only one of pid, pgid or uid at once".to_string()));
                }
                let who = match found.id {
                    O_PID => Who::Process,
                    O_PGID => Who::Group,
                    _ => Who::User,
                };
                target = Some((who, parse_id(value, who)?));
            }
            _ => unreachable!("option id without a handler"),
        }
    }
    let rest = sc.rest();

    // The priority to set, if one was asked for. A level alone means
    // best-effort; realtime and best-effort default to level 4; idle and
    // none take no level.
    let mut notes = Vec::new();
    let prio = if class.is_some() || level.is_some() {
        let c = class.unwrap_or(IOPRIO_CLASS_BE);
        let data = match c {
            IOPRIO_CLASS_RT | IOPRIO_CLASS_BE => level.unwrap_or(DEFAULT_LEVEL),
            _ => {
                if level.is_some() {
                    notes.push(format!("ignoring given class data for {} class", class_name(c)));
                }
                0
            }
        };
        Some(IoPriority::new(c, data).expect("class and level were range-checked"))
    } else {
        None
    };

    let action = match (target, prio) {
        (Some((who, first)), prio) => {
            // Everything after the options is more IDs of the same kind.
            let mut ids = vec![first];
            for word in rest {
                ids.push(parse_id(word, who)?);
            }
            match prio {
                Some(prio) => Action::Set { who, ids, prio, ignore },
                None => Action::Show { who, ids },
            }
        }
        (None, Some(prio)) => {
            if rest.is_empty() {
                // A priority with nothing to apply it to.
                return Err(Stop::Usage("bad usage".to_string()));
            }
            Action::Run { prio, ignore, cmd: rest.to_vec() }
        }
        (None, None) => {
            if rest.is_empty() {
                Action::Show { who: Who::Process, ids: Vec::new() }
            } else {
                // A bare command runs best-effort at the default level.
                let prio = IoPriority::new(IOPRIO_CLASS_BE, DEFAULT_LEVEL).expect("valid constants");
                Action::Run { prio, ignore, cmd: rest.to_vec() }
            }
        }
    };
    Ok(Parsed { action, notes })
}

/// "class: prio N" as ionice(1) prints it; idle has no level.
fn describe(word: i32) -> String {
    let class = ioprio_class(word);
    match class {
        IOPRIO_CLASS_IDLE => "idle".to_string(),
        _ => format!("{}: prio {}", class_name(class), ioprio_data(word)),
    }
}

fn show(who: Who, id: i32) -> bool {
    let v = ioprio_get(who.kernel(), id);
    if v < 0 {
        eprintln!("ionice: ioprio_get failed: {}", jxutil::last_error());
        return false;
    }
    println!("{}", describe(v as i32));
    true
}

fn set(who: Who, id: i32, prio: IoPriority, ignore: bool) -> bool {
    if ioprio_set(who.kernel(), id, prio.packed()) < 0 && !ignore {
        eprintln!("ionice: ioprio_set failed: {}", jxutil::last_error());
        return false;
    }
    true
}

fn print_help() {
    println!("Usage:");
    println!(" ionice [options] -p <pid>...");
    println!(" ionice [options] -P <pgid>...");
    println!(" ionice [options] -u <uid>...");
    println!(" ionice [options] <command> [<argument>...]");
    println!();
    println!("Show or change the I/O-scheduling class and priority of a process.");
    println!();
    println!("Options:");
    println!(" -c, --class <class>    name or number of scheduling class,");
    println!("                          0: none, 1: realtime, 2: best-effort, 3: idle");
    println!("                          (rt and be are accepted as short names)");
    println!(" -n, --classdata <num>  priority (0..7) in the specified scheduling class,");
    println!("                          only for the realtime and best-effort classes");
    println!(" -p, --pid <pid>...     act on these already running processes");
    println!(" -P, --pgid <pgrp>...   act on already running processes in these groups");
    println!(" -t, --ignore           ignore failures");
    println!(" -u, --uid <uid>...     act on already running processes owned by these users");
    println!();
    println!(" -h, --help             display this help");
    println!(" -V, --version          display version");
    println!();
    println!("Without a class or priority, the current values are printed.");
    println!("A command without a class runs best-effort at priority 4.");
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let parsed = match parse(&args) {
        Ok(p) => p,
        Err(Stop::Usage(m)) => return ExitCode::from(jxutil::opts::usage_error("ionice", &m)),
        Err(Stop::Fail(m)) => {
            eprintln!("ionice: {}", m);
            return ExitCode::FAILURE;
        }
    };
    for note in &parsed.notes {
        eprintln!("ionice: {}", note);
    }
    match parsed.action {
        Action::Help => {
            print_help();
            ExitCode::SUCCESS
        }
        Action::Version => {
            println!("{}", VERSION);
            ExitCode::SUCCESS
        }
        Action::Show { who, ids } => {
            // No ID: this process.
            let ids = if ids.is_empty() { vec![0] } else { ids };
            let mut ok = true;
            for id in ids {
                ok &= show(who, id);
            }
            if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE }
        }
        Action::Set { who, ids, prio, ignore } => {
            let mut ok = true;
            for id in ids {
                ok &= set(who, id, prio, ignore);
            }
            if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE }
        }
        Action::Run { prio, ignore, cmd } => {
            // The command is not run at a priority other than the one
            // asked for, unless -t says that is acceptable.
            if !set(Who::Process, 0, prio, ignore) {
                return ExitCode::FAILURE;
            }
            exec_command(&cmd)
        }
    }
}

fn exec_command(cmd: &[String]) -> ExitCode {
    let cargs: Vec<CString> = match cmd.iter().map(|s| CString::new(s.as_str())).collect() {
        Ok(v) => v,
        Err(_) => {
            eprintln!("ionice: NUL byte in command");
            return ExitCode::FAILURE;
        }
    };
    let mut ptrs: Vec<*const c_char> = cargs.iter().map(|c| c.as_ptr()).collect();
    ptrs.push(std::ptr::null());
    // SAFETY:
    //   - `ptrs` is a NULL-terminated array of pointers to NUL-terminated
    //     strings owned by `cargs`, which outlives the call; `cmd` is not
    //     empty, so ptrs[0] is a string.
    //   - On success execvp does not return.
    unsafe {
        execvp(ptrs[0], ptrs.as_ptr());
    }
    let err = std::io::Error::last_os_error();
    eprintln!("ionice: failed to execute {}: {}", cmd[0], jxutil::plain(&err));
    // 127: not found, 126: found but cannot be run (shell convention).
    ExitCode::from(if err.raw_os_error() == Some(2) { 127 } else { 126 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(words: &[&str]) -> Result<Parsed, Stop> {
        let v: Vec<String> = words.iter().map(|s| s.to_string()).collect();
        parse(&v)
    }

    fn prio(class: i32, data: i32) -> IoPriority {
        IoPriority::new(class, data).unwrap()
    }

    fn run_of(words: &[&str]) -> (IoPriority, bool, Vec<String>) {
        match p(words).unwrap().action {
            Action::Run { prio, ignore, cmd } => (prio, ignore, cmd),
            other => panic!("{:?} -> {:?}", words, other),
        }
    }

    #[test]
    fn every_documented_spelling_of_class_and_level() {
        // The forms scripts use: attached, separate, long, long with "=".
        for words in [
            &["-c3", "true"][..],
            &["-c", "3", "true"],
            &["--class=3", "true"],
            &["--class", "3", "true"],
            &["-c", "idle", "true"],
            &["-c", "Idle", "true"],
            &["-tc3", "true"],
        ] {
            let (pr, _, cmd) = run_of(words);
            assert_eq!(pr, prio(IOPRIO_CLASS_IDLE, 0), "{:?}", words);
            assert_eq!(cmd, vec!["true"], "{:?}", words);
        }
        for words in [
            &["-c2", "-n7", "cmd", "-x"][..],
            &["-c", "2", "-n", "7", "cmd", "-x"],
            &["-n7", "-c2", "cmd", "-x"],
            &["--class=best-effort", "--classdata=7", "cmd", "-x"],
            &["-c", "be", "--classdata", "7", "--", "cmd", "-x"],
        ] {
            let (pr, _, cmd) = run_of(words);
            assert_eq!(pr, prio(IOPRIO_CLASS_BE, 7), "{:?}", words);
            assert_eq!(cmd, vec!["cmd", "-x"], "{:?}", words);
        }
    }

    #[test]
    fn defaults() {
        // A level alone is best-effort; a class alone gets level 4.
        assert_eq!(run_of(&["-n", "2", "cmd"]).0, prio(IOPRIO_CLASS_BE, 2));
        assert_eq!(run_of(&["-c", "2", "cmd"]).0, prio(IOPRIO_CLASS_BE, 4));
        assert_eq!(run_of(&["-c", "realtime", "cmd"]).0, prio(IOPRIO_CLASS_RT, 4));
        assert_eq!(run_of(&["cmd", "arg"]).0, prio(IOPRIO_CLASS_BE, 4));
        // none and idle carry no level; a given one is ignored with a note.
        assert_eq!(run_of(&["-c", "0", "cmd"]).0, prio(IOPRIO_CLASS_NONE, 0));
        let parsed = p(&["-c", "3", "-n", "5", "cmd"]).unwrap();
        assert_eq!(parsed.notes, vec!["ignoring given class data for idle class"]);
        let parsed = p(&["-c", "none", "-n", "5", "-p", "1"]).unwrap();
        assert_eq!(parsed.notes, vec!["ignoring given class data for none class"]);
        assert_eq!(
            parsed.action,
            Action::Set { who: Who::Process, ids: vec![1], prio: prio(IOPRIO_CLASS_NONE, 0), ignore: false }
        );
        assert!(run_of(&["-t", "-c", "1", "cmd"]).1);
    }

    #[test]
    fn targets() {
        assert_eq!(p(&[]).unwrap().action, Action::Show { who: Who::Process, ids: vec![] });
        assert_eq!(p(&["-t"]).unwrap().action, Action::Show { who: Who::Process, ids: vec![] });
        assert_eq!(p(&["-p", "89", "91"]).unwrap().action, Action::Show { who: Who::Process, ids: vec![89, 91] });
        assert_eq!(p(&["-p89"]).unwrap().action, Action::Show { who: Who::Process, ids: vec![89] });
        assert_eq!(p(&["-P", "0"]).unwrap().action, Action::Show { who: Who::Group, ids: vec![0] });
        assert_eq!(p(&["--uid=0"]).unwrap().action, Action::Show { who: Who::User, ids: vec![0] });
        // Options may follow the first ID.
        assert_eq!(
            p(&["-p", "7", "-c", "3", "8"]).unwrap().action,
            Action::Set { who: Who::Process, ids: vec![7, 8], prio: prio(IOPRIO_CLASS_IDLE, 0), ignore: false }
        );
        assert_eq!(
            p(&["-c", "2", "-n", "0", "-P", "5"]).unwrap().action,
            Action::Set { who: Who::Group, ids: vec![5], prio: prio(IOPRIO_CLASS_BE, 0), ignore: false }
        );
    }

    #[test]
    fn refusals() {
        let fail = |w: &[&str]| match p(w) {
            Err(Stop::Fail(m)) | Err(Stop::Usage(m)) => m,
            other => panic!("{:?} was accepted: {:?}", w, other),
        };
        assert_eq!(fail(&["-c", "4", "true"]), "unknown scheduling class: '4'");
        assert_eq!(fail(&["-c", "-1", "true"]), "unknown scheduling class: '-1'");
        assert_eq!(fail(&["-c", "bogus", "true"]), "unknown scheduling class: 'bogus'");
        assert!(fail(&["-n", "8", "true"]).starts_with("invalid class data argument: '8'"));
        assert!(fail(&["-n", "9", "true"]).starts_with("invalid class data argument: '9'"));
        assert!(fail(&["-n", "-1", "true"]).starts_with("invalid class data argument: '-1'"));
        assert!(fail(&["-n", "abc", "true"]).starts_with("invalid class data argument: 'abc'"));
        assert!(fail(&["-n", "+3", "true"]).starts_with("invalid class data argument"));
        assert_eq!(fail(&["-p", "abc"]), "invalid PID argument: 'abc'");
        assert_eq!(fail(&["-c", "3", "-p", "7", "true"]), "invalid PID argument: 'true'");
        assert_eq!(fail(&["-P", "x"]), "invalid PGID argument: 'x'");
        assert_eq!(fail(&["-u", "-3"]), "invalid UID argument: '-3'");
        assert_eq!(fail(&["-p", "1", "-p", "2"]), "can handle only one of pid, pgid or uid at once");
        assert_eq!(fail(&["-p", "1", "-u", "0"]), "can handle only one of pid, pgid or uid at once");
        assert_eq!(fail(&["-c", "3"]), "bad usage");
        assert_eq!(fail(&["-n", "2"]), "bad usage");
        assert_eq!(fail(&["--bogus"]), "unrecognized option '--bogus'");
        assert_eq!(fail(&["-x"]), "invalid option -- 'x'");
        assert_eq!(fail(&["-c"]), "option requires an argument -- 'c'");
        assert_eq!(fail(&["--cl", "3", "true"]), "option '--cl' is ambiguous; possibilities: '--class' '--classdata'");
    }

    #[test]
    fn output_format() {
        assert_eq!(describe(ioprio_pack(IOPRIO_CLASS_NONE, 0)), "none: prio 0");
        assert_eq!(describe(ioprio_pack(IOPRIO_CLASS_BE, 7)), "best-effort: prio 7");
        assert_eq!(describe(ioprio_pack(IOPRIO_CLASS_RT, 2)), "realtime: prio 2");
        assert_eq!(describe(ioprio_pack(IOPRIO_CLASS_IDLE, 0)), "idle");
    }
}
