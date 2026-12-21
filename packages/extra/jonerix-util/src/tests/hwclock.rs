//! hwclock: command-line behaviour that can be checked without a clock.
//!
//! No test here opens a real RTC device or changes a clock: every run
//! either uses --test (which changes nothing), names a scratch file as
//! the device, or stops at a usage error. What the functions do to the
//! clocks is tested in `jxutil::clock` against a simulated clock.

mod common;
use common::{run_env, Run, Scratch};

const HWCLOCK: &str = env!("CARGO_BIN_EXE_hwclock");

fn hw(tz: &str, args: &[&str]) -> Run {
    run_env(HWCLOCK, args, &[("TZ", tz)])
}

/// A successful run prints nothing on stderr: the boot script treats any
/// stderr output as a failure.
fn ok(tz: &str, args: &[&str]) -> String {
    let r = hw(tz, args);
    assert_eq!(r.code, Some(0), "hwclock {:?}\n{}", args, r.describe());
    assert!(r.err.is_empty(), "hwclock {:?} wrote to stderr\n{}", args, r.describe());
    r.out
}

fn refused(args: &[&str]) -> String {
    let r = hw("UTC0", args);
    assert_eq!(r.code, Some(1), "hwclock {:?}\n{}", args, r.describe());
    assert!(r.out.is_empty(), "hwclock {:?} printed to stdout\n{}", args, r.describe());
    r.err
}

const LOCK_UTC: &str = "Calling settimeofday(NULL, 0) to tell the kernel the Hardware Clock is on UTC.";
const NOTHING: &str = "Test mode: nothing was changed.";

#[test]
fn help_lists_what_the_boot_script_looks_for() {
    let out = ok("UTC0", &["--help"]);
    for needle in ["--systz", "-u, --utc", "-l, --localtime", "-s, --hctosys", "-w, --systohc", "-r, --show", "--noadjfile", "--test"] {
        assert!(out.contains(needle), "help lacks {:?}:\n{}", needle, out);
    }
    assert_eq!(ok("UTC0", &["-V"]).trim(), concat!("hwclock from jonerix-util ", env!("CARGO_PKG_VERSION")));
    assert_eq!(ok("UTC0", &["--version"]), ok("UTC0", &["-V"]));
}

#[test]
fn systz_plans_the_kernel_calls_for_each_timescale() {
    let none = "/nonexistent/adjtime";
    // Clock on UTC, zone UTC: one call with a zero offset.
    let out = ok("UTC0", &["--systz", "--test", "--utc", "--adjfile", none]);
    assert!(out.contains("Assuming hardware clock is kept in UTC time."), "{}", out);
    assert!(out.contains(LOCK_UTC), "{}", out);
    assert!(!out.contains("to set the kernel timezone"), "{}", out);
    assert!(out.contains(NOTHING), "{}", out);
    // The short form and the default timescale say the same.
    assert_eq!(ok("UTC0", &["--systz", "--test", "-u", "--adjfile", none]), out);
    assert_eq!(ok("UTC0", &["--systz", "--test", "--adjfile", none]), out);

    // Clock on UTC, zone 8 hours west: zero first, then the zone.
    let out = ok("PST8", &["--systz", "--test", "-u", "--adjfile", none]);
    let first = out.find(LOCK_UTC).expect(&out);
    let second = out.find("Calling settimeofday(NULL, 480) to set the kernel timezone.").expect(&out);
    assert!(first < second, "{}", out);

    // Clock on local time: one call carrying the offset, and no zero call.
    let out = ok("PST8", &["--systz", "--test", "-l", "--adjfile", none]);
    assert!(out.contains("Assuming hardware clock is kept in local time."), "{}", out);
    assert!(out.contains("Calling settimeofday(NULL, 480) to tell the kernel the Hardware Clock is on local time"), "{}", out);
    assert!(!out.contains("settimeofday(NULL, 0)"), "{}", out);
    assert_eq!(ok("PST8", &["--systz", "--test", "--localtime", "--adjfile", none]), out);
    // East of UTC the kernel's value is negative.
    let out = ok("IST-5:30", &["--systz", "--test", "-l", "--adjfile", none]);
    assert!(out.contains("Calling settimeofday(NULL, -330) to tell the kernel"), "{}", out);
}

#[test]
fn the_adjtime_file_supplies_the_timescale_and_options_override_it() {
    let s = Scratch::new("hwclock-adj");
    let adj = s.path("adjtime");
    std::fs::write(&adj, "0.000000 1797571861 0.000000\n1797571861\nLOCAL\n").unwrap();
    let out = ok("PST8", &["--systz", "--test", "--adjfile", &adj]);
    assert!(out.contains("kept in local time"), "{}", out);
    assert!(out.contains("settimeofday(NULL, 480) to tell the kernel the Hardware Clock is on local time"), "{}", out);
    let out = ok("PST8", &["--systz", "--test", "--utc", "--adjfile", &adj]);
    assert!(out.contains("kept in UTC time"), "{}", out);
    // --noadjfile: the file is not consulted.
    let out = ok("PST8", &["--systz", "--test", "--noadjfile", "--utc", "--adjfile", &adj]);
    assert!(out.contains("kept in UTC time"), "{}", out);
    std::fs::write(&adj, "0.000000 0 0.000000\n0\nUTC\n").unwrap();
    assert!(ok("PST8", &["--systz", "--test", "--adjfile", &adj]).contains("kept in UTC time"));
    assert!(ok("PST8", &["--systz", "--test", "-l", "--adjfile", &adj]).contains("kept in local time"));
    // A damaged file is reported and read as "UTC, nothing known".
    std::fs::write(&adj, "garbage\nx\nwhat\n").unwrap();
    let r = hw("PST8", &["--systz", "--test", "--adjfile", &adj]);
    assert_eq!(r.code, Some(0), "{}", r.describe());
    assert!(r.err.contains("Warning: unrecognized line in adjtime file: garbage"), "{}", r.err);
    assert!(r.out.contains("kept in UTC time"), "{}", r.out);
    // The file was only read.
    assert_eq!(std::fs::read_to_string(&adj).unwrap(), "garbage\nx\nwhat\n");
}

#[test]
fn set_functions_in_test_mode_open_no_device_and_write_no_file() {
    let s = Scratch::new("hwclock-set");
    let adj = s.path("adjtime");
    // The reference prints for this input: "Set RTC to 1797617472" and
    // "Setting Hardware Clock to 18:11:12".
    let out = ok("PST8", &["--set", "--date=2026-12-18 10:11:12", "--test", "--utc", "--adjfile", &adj, "-f", "/nonexistent/rtc"]);
    assert!(out.contains("Setting Hardware Clock to 18:11:12 = 1797617472 seconds since 1969"), "{}", out);
    assert!(out.contains(&format!("New {} data:\n0.000000 1797617472 0.000000\n1797617472\nUTC\n", adj)), "{}", out);
    assert!(out.contains(NOTHING), "{}", out);
    assert!(!std::path::Path::new(&adj).exists(), "--test wrote the adjtime file");
    // Clock on local time: it is given the local fields.
    let out = ok("PST8", &["--set", "--date", "2026-12-18T10:11:12", "--test", "-l", "--adjfile", &adj, "-f", "/nonexistent/rtc"]);
    assert!(out.contains("Setting Hardware Clock to 10:11:12 = 1797617472 seconds since 1969"), "{}", out);
    assert!(out.contains("\nLOCAL\n"), "{}", out);
    // An existing drift rate is kept.
    std::fs::write(&adj, "2.000000 1797571861 0.000000\n0\nLOCAL\n").unwrap();
    let out = ok("PST8", &["--set", "--date=2026-12-18", "--test", "--adjfile", &adj, "-f", "/nonexistent/rtc"]);
    assert!(out.contains("Setting Hardware Clock to 00:00:00 = 1797580800 seconds since 1969"), "{}", out);
    assert!(out.contains("data:\n2.000000 1797580800 0.000000\n1797580800\nLOCAL\n"), "{}", out);
    assert_eq!(std::fs::read_to_string(&adj).unwrap(), "2.000000 1797571861 0.000000\n0\nLOCAL\n");
    // --noadjfile: no file data at all.
    let out = ok("UTC0", &["--systohc", "--test", "--noadjfile", "-u", "-f", "/nonexistent/rtc"]);
    assert!(out.contains("Setting Hardware Clock to "), "{}", out);
    assert!(!out.contains(" data:"), "{}", out);
    assert!(out.contains(NOTHING), "{}", out);
}

#[test]
fn something_that_is_not_a_clock_is_an_error() {
    let s = Scratch::new("hwclock-dev");
    let file = s.path("not-a-clock");
    std::fs::write(&file, "").unwrap();
    let adj = s.path("adjtime");
    for function in ["--show", "--get", "--hctosys"] {
        let err = refused(&[function, "-u", "-f", &file, "--adjfile", &adj]);
        assert!(err.starts_with("hwclock: cannot read the Hardware Clock: "), "{}: {}", function, err);
        let err = refused(&[function, "-u", "--rtc=/nonexistent/rtc", "--adjfile", &adj]);
        assert_eq!(err.trim(), "hwclock: cannot open /nonexistent/rtc: No such file or directory", "{}", function);
    }
    // A set function fails before anything is recorded.
    let err = refused(&["--systohc", "-u", "-f", "/nonexistent/rtc", "--adjfile", &adj]);
    assert!(err.contains("cannot open /nonexistent/rtc"), "{}", err);
    assert!(!std::path::Path::new(&adj).exists());
}

#[test]
fn bad_command_lines_are_refused() {
    for (args, needle) in [
        (&["-u", "-l"][..], "--utc and --localtime cannot be used together"),
        (&["--systz", "--hctosys"], "only one function can be given at a time"),
        (&["--noadjfile"], "with --noadjfile, either --utc or --localtime must be given"),
        (&["--set", "--test"], "--date is required for --set"),
        (&["--set", "--date=garbage", "--test"], "invalid date 'garbage'"),
        (&["--set", "--date=2026-13-45 99:99:99", "--test"], "invalid date '2026-13-45 99:99:99'"),
        (&["--set", "--date=2026-02-30", "--test"], "invalid date '2026-02-30'"),
        (&["extra"], "too many arguments"),
        (&["--bogus"], "unrecognized option '--bogus'"),
        (&["-t"], "invalid option -- 't'"),
        (&["-f"], "option requires an argument -- 'f'"),
        (&["--adjust"], "option --adjust is not supported by this implementation"),
        (&["--predict", "--date=2026-01-01"], "option --predict is not supported by this implementation"),
        (&["--systohc", "--update-drift"], "option --update-drift is not supported by this implementation"),
        (&["--directisa"], "option --directisa is not supported by this implementation"),
        (&["--delay=7", "--systohc", "--test"], "invalid --delay argument: '7'"),
    ] {
        let err = refused(args);
        assert!(err.contains(needle), "{:?}: {}", args, err);
    }
    assert!(refused(&["--bogus"]).contains("Try 'hwclock --help' for more information."));
}
