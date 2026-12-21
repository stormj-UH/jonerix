//! ionice: the documented command forms work on a live process.
//! Lowering one's own I/O priority needs no privilege, so these run
//! everywhere the ioprio system calls are allowed.

mod common;
use common::{run, Run};

const IONICE: &str = env!("CARGO_BIN_EXE_ionice");

fn ok(args: &[&str]) -> String {
    let r = run(IONICE, args);
    assert_eq!(r.code, Some(0), "ionice {:?}\n{}", args, r.describe());
    r.out.trim().to_string()
}

fn refused(args: &[&str]) -> Run {
    let r = run(IONICE, args);
    assert_ne!(r.code, Some(0), "ionice {:?}\n{}", args, r.describe());
    assert!(r.out.is_empty(), "ionice {:?} printed to stdout\n{}", args, r.describe());
    r
}

/// `ionice <options> ionice`: the inner ionice reports the priority it
/// was started with.
fn started_with(options: &[&str]) -> String {
    let mut args = options.to_vec();
    args.push(IONICE);
    ok(&args)
}

#[test]
fn runs_a_command_with_the_requested_class() {
    // The form the 0.1.1 parser tried to execute as a program.
    assert_eq!(started_with(&["-c3"]), "idle");
    assert_eq!(started_with(&["-c", "3"]), "idle");
    assert_eq!(started_with(&["--class=3"]), "idle");
    assert_eq!(started_with(&["--class", "idle"]), "idle");
    assert_eq!(started_with(&["-c2", "-n7"]), "best-effort: prio 7");
    assert_eq!(started_with(&["-c", "2", "-n", "0"]), "best-effort: prio 0");
    assert_eq!(started_with(&["-n", "2"]), "best-effort: prio 2");
    assert_eq!(started_with(&["-c", "best-effort"]), "best-effort: prio 4");
    assert_eq!(started_with(&["--classdata=6"]), "best-effort: prio 6");
    assert_eq!(started_with(&["-c", "0"]), "none: prio 0");
    assert_eq!(started_with(&["-c", "none"]), "none: prio 0");
    assert_eq!(started_with(&["-t", "-c3"]), "idle");
    // Arguments of the command are passed through untouched.
    assert_eq!(ok(&["-c3", "sh", "-c", "echo \"$0 $1\"", "-c", "-n"]), "-c -n");
    assert_eq!(ok(&["-c3", "--", "sh", "-c", "echo dashes"]), "dashes");
    assert_eq!(ok(&["true"]), "");
}

#[test]
fn idle_ignores_a_level_and_says_so() {
    let mut args = vec!["-c", "3", "-n", "5", IONICE];
    let r = run(IONICE, &args);
    assert_eq!(r.code, Some(0), "{}", r.describe());
    assert_eq!(r.out.trim(), "idle");
    assert!(r.err.contains("ignoring given class data for idle class"), "{}", r.err);
    args[1] = "0";
    let r = run(IONICE, &args);
    assert_eq!(r.out.trim(), "none: prio 0");
    assert!(r.err.contains("ignoring given class data for none class"), "{}", r.err);
}

#[test]
fn sets_and_shows_a_running_process() {
    let mut child = std::process::Command::new("sleep").arg("60").spawn().unwrap();
    let pid = child.id().to_string();
    let check = || {
        // Fresh process: whatever it inherited, in the documented format.
        let first = ok(&["-p", &pid]);
        assert!(first == "idle" || first.contains(": prio "), "{}", first);
        ok(&["-c", "2", "-n", "7", "-p", &pid]);
        assert_eq!(ok(&["-p", &pid]), "best-effort: prio 7");
        assert_eq!(ok(&[&format!("-p{}", pid)]), "best-effort: prio 7");
        assert_eq!(ok(&["--pid", &pid]), "best-effort: prio 7");
        // A level alone means best-effort; a class alone means level 4.
        ok(&["-n", "3", "-p", &pid]);
        assert_eq!(ok(&["-p", &pid]), "best-effort: prio 3");
        ok(&["-c", "2", "-p", &pid]);
        assert_eq!(ok(&["-p", &pid]), "best-effort: prio 4");
        // Options after the ID.
        ok(&["-p", &pid, "-c", "3"]);
        assert_eq!(ok(&["-p", &pid]), "idle");
        // Class none (0.1.1 sent level 4 with it and the kernel refused).
        ok(&["-c", "0", "-p", &pid]);
        assert_eq!(ok(&["-p", &pid]), "none: prio 0");
        // Several IDs: one line each, in order.
        ok(&["-c", "3", "-p", &pid]);
        let me = std::process::id().to_string();
        let both = ok(&["-p", &pid, &me]);
        assert_eq!(both.lines().count(), 2, "{}", both);
        assert_eq!(both.lines().next(), Some("idle"));
        // Setting several at once.
        ok(&["-c", "2", "-n", "5", "-p", &pid, &pid]);
        assert_eq!(ok(&["-p", &pid]), "best-effort: prio 5");
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(check));
    let _ = child.kill();
    let _ = child.wait();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

#[test]
fn shows_itself_a_group_and_a_user() {
    let own = ok(&[]);
    assert!(own == "idle" || own.contains(": prio "), "{}", own);
    assert_eq!(ok(&["-t"]), own);
    // Process group 0 and "user" lookups answer in the same format.
    let grp = ok(&["-P", "0"]);
    assert!(grp == "idle" || grp.contains(": prio "), "{}", grp);
    let r = run(IONICE, &["-u", "4294900000"]);
    assert_eq!(r.code, Some(1), "{}", r.describe());
    assert!(r.err.contains("invalid UID argument") || r.err.contains("ioprio_get failed"), "{}", r.err);
}

#[test]
fn failures_are_reported_and_nothing_runs() {
    let r = refused(&["-p", "2147483647"]);
    assert!(r.err.contains("ioprio_get failed: No such process"), "{}", r.err);
    let r = refused(&["-c", "3", "-p", "2147483647"]);
    assert!(r.err.contains("ioprio_set failed: No such process"), "{}", r.err);
    // -t: the failure is ignored.
    assert_eq!(run(IONICE, &["-t", "-c", "3", "-p", "2147483647"]).code, Some(0));

    for (args, needle) in [
        (&["-c", "4", "sh", "-c", "echo RAN"][..], "unknown scheduling class: '4'"),
        (&["-c", "bogus", "sh", "-c", "echo RAN"], "unknown scheduling class: 'bogus'"),
        (&["-n", "9", "sh", "-c", "echo RAN"], "invalid class data argument: '9'"),
        (&["-n", "abc", "sh", "-c", "echo RAN"], "invalid class data argument: 'abc'"),
        (&["-p", "abc"], "invalid PID argument: 'abc'"),
        (&["-c", "3", "-p", "1", "true"], "invalid PID argument: 'true'"),
        (&["-p", "1", "-P", "1"], "can handle only one of pid, pgid or uid at once"),
        (&["-c", "3"], "bad usage"),
        (&["-n", "2"], "bad usage"),
        (&["--bogus", "sh", "-c", "echo RAN"], "unrecognized option '--bogus'"),
        (&["-x"], "invalid option -- 'x'"),
        (&["-c"], "option requires an argument -- 'c'"),
    ] {
        let r = refused(args);
        assert_eq!(r.code, Some(1), "{:?}: {}", args, r.describe());
        assert!(r.err.contains(needle), "{:?}: {}", args, r.err);
    }

    let r = run(IONICE, &["-c3", "/nonexistent/program"]);
    assert_eq!(r.code, Some(127), "{}", r.describe());
    assert!(r.err.contains("failed to execute /nonexistent/program: No such file or directory"), "{}", r.err);
    let r = run(IONICE, &["-c3", "/proc/self/status"]);
    assert_eq!(r.code, Some(126), "{}", r.describe());
}

#[test]
fn help_and_version() {
    let r = run(IONICE, &["--help"]);
    assert_eq!(r.code, Some(0));
    for needle in ["-c, --class <class>", "-n, --classdata <num>", "-p, --pid <pid>...", "-P, --pgid", "-u, --uid", "-t, --ignore"] {
        assert!(r.out.contains(needle), "help lacks {:?}:\n{}", needle, r.out);
    }
    assert_eq!(ok(&["-V"]), concat!("ionice from jonerix-util ", env!("CARGO_PKG_VERSION")));
    assert_eq!(ok(&["--version"]), ok(&["-V"]));
}
