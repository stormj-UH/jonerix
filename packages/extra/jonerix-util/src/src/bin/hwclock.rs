//! hwclock — query and set the hardware clock (RTC). Clean-room
//! implementation that drives the kernel RTC device directly via the
//! RTC ioctl ABI (linux/rtc.h UAPI). No util-linux source consulted.
//!
//! Reference:
//!   - linux/rtc.h (kernel UAPI header) and rtc(4)
//!   - hwclock(8) and adjtime_config(5) man pages (behavioural spec)
//!   - settimeofday(2) (kernel timezone, first-call rule)
//!
//! Functions: --show (default), --get, --hctosys, --systohc, --set
//! --date, --systz. The logic lives in `jxutil::clock`, where it is
//! tested against a simulated clock; this file parses the command line
//! and supplies the real devices.

#![deny(unsafe_op_in_unsafe_fn)]

use jxutil::clock::{self, Adjtime, Civil, Mode, Rtc, System, Timescale};
use jxutil::opts::{spec, Arg, Scanner, Spec};
use jxutil::syscall::*;
use jxutil::{pwfile, ValidFd};
use std::ffi::CString;
use std::mem::MaybeUninit;
use std::os::raw::c_long;
use std::process::ExitCode;

const VERSION: &str = concat!("hwclock from jonerix-util ", env!("CARGO_PKG_VERSION"));
const ADJTIME: &str = "/etc/adjtime";
/// Tried in this order when --rtc is not given (hwclock(8)).
const RTC_DEVICES: &[&str] = &["/dev/rtc0", "/dev/rtc", "/dev/misc/rtc"];

// ── linux/rtc.h UAPI ─────────────────────────────────────────────────────

/// Mirrors `struct rtc_time` from linux/rtc.h (kernel UAPI).
/// Layout: 9 consecutive i32 fields = 36 bytes on all Linux arches.
#[repr(C)]
#[derive(Default, Debug, Clone, Copy)]
struct RtcTime {
    tm_sec: i32,
    tm_min: i32,
    tm_hour: i32,
    tm_mday: i32,
    tm_mon: i32,  // 0-11
    tm_year: i32, // years since 1900
    tm_wday: i32,
    tm_yday: i32,
    tm_isdst: i32,
}

/// Full C `struct tm` as defined by musl/glibc on 64-bit Linux.
///
/// This is LARGER than RtcTime because libc adds `tm_gmtoff` (long) and
/// `tm_zone` (*const char) at the end. localtime_r and mktime read and
/// write ALL fields, so they must never be handed the smaller RtcTime.
#[repr(C)]
#[derive(Clone)]
struct CTm {
    tm_sec: i32,
    tm_min: i32,
    tm_hour: i32,
    tm_mday: i32,
    tm_mon: i32,
    tm_year: i32,
    tm_wday: i32,
    tm_yday: i32,
    tm_isdst: i32,
    tm_gmtoff: i64,
    tm_zone: *const u8,
}

impl CTm {
    fn zeroed() -> CTm {
        CTm {
            tm_sec: 0,
            tm_min: 0,
            tm_hour: 0,
            tm_mday: 0,
            tm_mon: 0,
            tm_year: 0,
            tm_wday: 0,
            tm_yday: 0,
            tm_isdst: 0,
            tm_gmtoff: 0,
            tm_zone: std::ptr::null(),
        }
    }
}

// ── ioctl request constants ──────────────────────────────────────────────
//
// _IOR/_IOW encoding (linux/ioctl.h), arch-generic (x86_64, aarch64, riscv):
//   bits [31:30] = direction: 0=none, 1=write(to kernel), 2=read(from kernel)
//   bits [29:16] = size of user-space struct
//   bits [15:8]  = type byte ('p' = 0x70 for RTC)
//   bits  [7:0]  = sequence number
//
// RTC_RD_TIME: _IOR('p', 9, struct rtc_time)  = 0x80247009
// RTC_SET_TIME: _IOW('p', 10, struct rtc_time) = 0x4024700a
//
// Note: MIPS/SPARC/PowerPC use a DIFFERENT ioctl encoding. This crate
// targets x86_64 and aarch64 only (the jonerix supported arches).
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))]
const RTC_RD_TIME: u64 = 0x80247009;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "riscv64"))]
const RTC_SET_TIME: u64 = 0x4024700a;

// settimeofday(2) by number: the C library's wrapper drops the timezone
// argument, which is the one this program needs to pass.
//   x86_64: arch/x86/entry/syscalls/syscall_64.tbl — 164 settimeofday
//   aarch64, riscv64: include/uapi/asm-generic/unistd.h — 170 settimeofday
#[cfg(target_arch = "x86_64")]
const SYS_SETTIMEOFDAY: c_long = 164;
#[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
const SYS_SETTIMEOFDAY: c_long = 170;

/// `struct timeval` as the 64-bit kernel ABI and libc define it.
#[repr(C)]
struct Timeval {
    tv_sec: i64,
    tv_usec: i64,
}

/// `struct timezone` (sys/time.h).
#[repr(C)]
struct Timezone {
    tz_minuteswest: i32,
    tz_dsttime: i32,
}

// ── C function bindings ──────────────────────────────────────────────────
extern "C" {
    fn tzset();
    fn localtime_r(t: *const i64, tm: *mut CTm) -> *mut CTm;
    fn mktime(tm: *mut CTm) -> i64;
}

// ── The real hardware clock ──────────────────────────────────────────────

struct Device {
    fd: ValidFd,
}

impl Rtc for Device {
    fn read(&mut self) -> std::io::Result<Civil> {
        let mut t = MaybeUninit::<RtcTime>::zeroed();
        // SAFETY:
        //   - the descriptor is open (ValidFd) for the lifetime of `self`.
        //   - RTC_RD_TIME is the read-time request of the Linux RTC driver
        //     and transfers one `struct rtc_time` (36 bytes) to user space.
        //   - `t.as_mut_ptr()` is non-null, aligned, writable for 36 bytes.
        let r = unsafe { ioctl(self.fd.as_raw(), RTC_RD_TIME as _, t.as_mut_ptr()) };
        if r < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: the value was zero-initialised, which is a valid RtcTime,
        // and the kernel filled it in.
        let t = unsafe { t.assume_init() };
        let field = |v: i32| u32::try_from(v).unwrap_or(u32::MAX);
        Ok(Civil {
            year: 1900 + t.tm_year as i64,
            month: field(t.tm_mon).saturating_add(1),
            day: field(t.tm_mday),
            hour: field(t.tm_hour),
            min: field(t.tm_min),
            sec: field(t.tm_sec),
        })
    }

    fn write(&mut self, c: &Civil) -> std::io::Result<()> {
        let t = RtcTime {
            tm_sec: c.sec as i32,
            tm_min: c.min as i32,
            tm_hour: c.hour as i32,
            tm_mday: c.day as i32,
            tm_mon: c.month as i32 - 1,
            tm_year: (c.year - 1900) as i32,
            tm_wday: 0,
            tm_yday: 0,
            tm_isdst: 0,
        };
        // SAFETY:
        //   - the descriptor is open (ValidFd) for the lifetime of `self`.
        //   - RTC_SET_TIME is the set-time request of the Linux RTC driver
        //     and reads one `struct rtc_time` (36 bytes) from user space.
        //   - `&t` is a valid, aligned pointer to a complete RtcTime.
        let r = unsafe { ioctl(self.fd.as_raw(), RTC_SET_TIME as _, &t as *const RtcTime) };
        if r < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
}

/// Stands in for the clock in test mode when a set function needs no
/// reading: nothing is opened, nothing can be written.
struct NoDevice;

impl Rtc for NoDevice {
    fn read(&mut self) -> std::io::Result<Civil> {
        Err(std::io::Error::other("no clock device is open in test mode"))
    }
    fn write(&mut self, _: &Civil) -> std::io::Result<()> {
        Err(std::io::Error::other("no clock device is open in test mode"))
    }
}

fn open_device(path: &str, write: bool) -> std::io::Result<Device> {
    let c = CString::new(path).map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL in path"))?;
    let flags = if write { O_RDWR } else { O_RDONLY } | O_CLOEXEC;
    // SAFETY:
    //   - `c.as_ptr()` is non-null, NUL-terminated, valid until open returns.
    //   - the flags are valid open(2) constants; no file is created, so the
    //     mode argument is unused.
    let fd = unsafe { open(c.as_ptr(), flags, 0) };
    match ValidFd::new(fd) {
        Some(fd) => Ok(Device { fd }),
        None => Err(std::io::Error::last_os_error()),
    }
}

// ── The real system ──────────────────────────────────────────────────────

struct Host;

impl Host {
    fn local(&self, t: i64) -> CTm {
        let mut tm = CTm::zeroed();
        // SAFETY: `&t` is a valid *const i64 and `&mut tm` a valid, fully
        // sized *mut CTm; localtime_r writes only into it. On failure it
        // leaves the zeroed value, which reads as UTC.
        unsafe {
            localtime_r(&t, &mut tm);
        }
        tm
    }
}

impl System for Host {
    fn now(&self) -> (i64, u32) {
        match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
            Ok(d) => (d.as_secs() as i64, d.subsec_micros()),
            Err(_) => (0, 0),
        }
    }

    fn pause(&mut self, micros: u64) {
        std::thread::sleep(std::time::Duration::from_micros(micros));
    }

    fn set_time(&mut self, sec: i64, micros: u32) -> std::io::Result<()> {
        let tv = Timeval { tv_sec: sec, tv_usec: micros as i64 };
        // SAFETY: SYS_SETTIMEOFDAY is settimeofday(2) on this architecture;
        // its arguments are a pointer to a timeval, valid for the call, and
        // a null timezone pointer, which the kernel accepts.
        let r = unsafe { syscall(SYS_SETTIMEOFDAY, &tv as *const Timeval, std::ptr::null::<Timezone>()) };
        if r < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    fn set_kernel_tz(&mut self, minutes_west: i32) -> std::io::Result<()> {
        let tz = Timezone { tz_minuteswest: minutes_west, tz_dsttime: 0 };
        // SAFETY: SYS_SETTIMEOFDAY is settimeofday(2) on this architecture;
        // its arguments are a null timeval pointer, which the kernel
        // accepts, and a pointer to a timezone, valid for the call.
        let r = unsafe { syscall(SYS_SETTIMEOFDAY, std::ptr::null::<Timeval>(), &tz as *const Timezone) };
        if r < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    fn utc_offset(&self, t: i64) -> i64 {
        self.local(t).tm_gmtoff
    }

    fn local_to_utc(&self, c: &Civil) -> Option<i64> {
        let mut tm = CTm::zeroed();
        tm.tm_sec = c.sec as i32;
        tm.tm_min = c.min as i32;
        tm.tm_hour = c.hour as i32;
        tm.tm_mday = c.day as i32;
        tm.tm_mon = c.month as i32 - 1;
        tm.tm_year = i32::try_from(c.year - 1900).ok()?;
        // Let the C library decide whether daylight saving time applies.
        tm.tm_isdst = -1;
        // SAFETY: `&mut tm` is a valid, fully sized *mut CTm; mktime reads
        // it and normalises it in place.
        let t = unsafe { mktime(&mut tm) };
        // mktime returns -1 for a time it cannot represent; one second
        // before the epoch is not a time anybody sets a clock to.
        if t == -1 {
            None
        } else {
            Some(t)
        }
    }
}

// ── Command line ─────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Function {
    Show,
    Get,
    Hctosys,
    Systohc,
    Set,
    Systz,
}

impl Function {
    fn option(self) -> &'static str {
        match self {
            Function::Show => "--show",
            Function::Get => "--get",
            Function::Hctosys => "--hctosys",
            Function::Systohc => "--systohc",
            Function::Set => "--set",
            Function::Systz => "--systz",
        }
    }
}

const O_SHOW: u32 = 1;
const O_GET: u32 = 2;
const O_HCTOSYS: u32 = 3;
const O_SYSTOHC: u32 = 4;
const O_SET: u32 = 5;
const O_SYSTZ: u32 = 6;
const O_UTC: u32 = 10;
const O_LOCAL: u32 = 11;
const O_RTC: u32 = 12;
const O_ADJFILE: u32 = 13;
const O_NOADJFILE: u32 = 14;
const O_DATE: u32 = 15;
const O_DELAY: u32 = 16;
const O_TEST: u32 = 17;
const O_VERBOSE: u32 = 18;
const O_HELP: u32 = 19;
const O_VERSION: u32 = 20;
/// Documented by hwclock(8) and not provided here.
const O_REFUSED: u32 = 30;
const O_REFUSED_ARG: u32 = 31;

const SPECS: &[Spec] = &[
    spec(O_SHOW, Some('r'), Some("show"), Arg::None),
    spec(O_GET, None, Some("get"), Arg::None),
    spec(O_HCTOSYS, Some('s'), Some("hctosys"), Arg::None),
    spec(O_SYSTOHC, Some('w'), Some("systohc"), Arg::None),
    spec(O_SET, None, Some("set"), Arg::None),
    spec(O_SYSTZ, None, Some("systz"), Arg::None),
    spec(O_UTC, Some('u'), Some("utc"), Arg::None),
    spec(O_LOCAL, Some('l'), Some("localtime"), Arg::None),
    spec(O_RTC, Some('f'), Some("rtc"), Arg::Required),
    spec(O_ADJFILE, None, Some("adjfile"), Arg::Required),
    spec(O_NOADJFILE, None, Some("noadjfile"), Arg::None),
    spec(O_DATE, None, Some("date"), Arg::Required),
    spec(O_DELAY, None, Some("delay"), Arg::Required),
    spec(O_TEST, None, Some("test"), Arg::None),
    spec(O_VERBOSE, Some('v'), Some("verbose"), Arg::None),
    spec(O_VERBOSE, Some('D'), Some("debug"), Arg::None),
    spec(O_HELP, Some('h'), Some("help"), Arg::None),
    spec(O_VERSION, Some('V'), Some("version"), Arg::None),
    spec(O_REFUSED, Some('a'), Some("adjust"), Arg::None),
    spec(O_REFUSED, None, Some("predict"), Arg::None),
    spec(O_REFUSED, None, Some("update-drift"), Arg::None),
    spec(O_REFUSED, None, Some("getepoch"), Arg::None),
    spec(O_REFUSED, None, Some("setepoch"), Arg::None),
    spec(O_REFUSED, None, Some("directisa"), Arg::None),
    spec(O_REFUSED, None, Some("vl-read"), Arg::None),
    spec(O_REFUSED, None, Some("vl-clear"), Arg::None),
    spec(O_REFUSED_ARG, None, Some("epoch"), Arg::Required),
    spec(O_REFUSED_ARG, None, Some("param-get"), Arg::Required),
    spec(O_REFUSED_ARG, None, Some("param-set"), Arg::Required),
];

#[derive(Debug, PartialEq)]
struct Plan {
    function: Function,
    scale: Option<Timescale>,
    rtc: Option<String>,
    adjfile: String,
    noadjfile: bool,
    date: Option<String>,
    delay: Option<f64>,
    test: bool,
    verbose: bool,
}

#[derive(Debug, PartialEq)]
enum Stop {
    Help,
    Version,
    /// Malformed command line: message, then the "Try --help" hint.
    Usage(String),
    Fail(String),
}

fn parse(args: &[String]) -> Result<Plan, Stop> {
    let mut function: Option<Function> = None;
    let mut utc = false;
    let mut local = false;
    let mut plan = Plan {
        function: Function::Show,
        scale: None,
        rtc: None,
        adjfile: ADJTIME.to_string(),
        noadjfile: false,
        date: None,
        delay: None,
        test: false,
        verbose: false,
    };
    let mut sc = Scanner::new(args, SPECS);
    loop {
        let found = match sc.next() {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => return Err(Stop::Usage(e.to_string())),
        };
        let value = found.value.clone().unwrap_or_default();
        let mut pick = |f: Function| -> Result<(), Stop> {
            match function {
                Some(other) if other != f => Err(Stop::Fail(format!(
                    "only one function can be given at a time ({} and {} were given)",
                    other.option(),
                    f.option()
                ))),
                _ => {
                    function = Some(f);
                    Ok(())
                }
            }
        };
        match found.id {
            O_HELP => return Err(Stop::Help),
            O_VERSION => return Err(Stop::Version),
            O_SHOW => pick(Function::Show)?,
            O_GET => pick(Function::Get)?,
            O_HCTOSYS => pick(Function::Hctosys)?,
            O_SYSTOHC => pick(Function::Systohc)?,
            O_SET => pick(Function::Set)?,
            O_SYSTZ => pick(Function::Systz)?,
            O_UTC => utc = true,
            O_LOCAL => local = true,
            O_RTC => plan.rtc = Some(value),
            O_ADJFILE => plan.adjfile = value,
            O_NOADJFILE => plan.noadjfile = true,
            O_DATE => plan.date = Some(value),
            O_DELAY => match value.parse::<f64>() {
                Ok(d) if (0.0..1.0).contains(&d) => plan.delay = Some(d),
                _ => return Err(Stop::Fail(format!("invalid --delay argument: '{}' (seconds, from 0 to below 1)", value))),
            },
            O_TEST => plan.test = true,
            O_VERBOSE => plan.verbose = true,
            O_REFUSED | O_REFUSED_ARG => {
                return Err(Stop::Fail(format!("option {} is not supported by this implementation", found.spelled)));
            }
            _ => unreachable!("option id without a handler"),
        }
    }
    if !sc.rest().is_empty() {
        return Err(Stop::Usage("too many arguments".to_string()));
    }
    if utc && local {
        return Err(Stop::Fail("--utc and --localtime cannot be used together".to_string()));
    }
    plan.scale = if utc {
        Some(Timescale::Utc)
    } else if local {
        Some(Timescale::Local)
    } else {
        None
    };
    if plan.noadjfile && plan.scale.is_none() {
        return Err(Stop::Fail("with --noadjfile, either --utc or --localtime must be given".to_string()));
    }
    plan.function = function.unwrap_or(Function::Show);
    if plan.function == Function::Set && plan.date.is_none() {
        return Err(Stop::Fail("--date is required for --set".to_string()));
    }
    // --test says what would be done, so it implies --verbose.
    plan.verbose |= plan.test;
    Ok(plan)
}

fn print_help() {
    println!("Usage:");
    println!(" hwclock [function] [option...]");
    println!();
    println!("Read or set the Hardware Clock (RTC).");
    println!();
    println!("Functions (one at a time; --show when none is given):");
    println!(" -r, --show           display the Hardware Clock time, in local time");
    println!("     --get            the same, corrected for the drift recorded in the adjtime file");
    println!(" -s, --hctosys        set the System Clock from the Hardware Clock");
    println!(" -w, --systohc        set the Hardware Clock from the System Clock");
    println!("     --set            set the Hardware Clock to the time given with --date");
    println!("     --systz          tell the kernel the timezone and the Hardware Clock's timescale");
    println!();
    println!("Options:");
    println!(" -u, --utc            the Hardware Clock is kept in UTC");
    println!(" -l, --localtime      the Hardware Clock is kept in local time");
    println!(" -f, --rtc <file>     use this device instead of /dev/rtc0, /dev/rtc, /dev/misc/rtc");
    println!("     --date <time>    local time for --set: 'YYYY-MM-DD HH:MM:SS', 'YYYY-MM-DD' or 'HH:MM'");
    println!("     --delay <sec>    how long after a full second the clock must be written");
    println!("     --adjfile <file> use this file instead of {}", ADJTIME);
    println!("     --noadjfile      do not read or write the adjtime file (needs --utc or --localtime)");
    println!("     --test           change nothing; say what would be done");
    println!(" -v, --verbose        say what is being done");
    println!();
    println!(" -h, --help           display this help");
    println!(" -V, --version        display version");
    println!();
    println!("Without --utc or --localtime the timescale recorded in the adjtime file is used,");
    println!("and UTC if there is none. --systohc and --set record the time and the timescale");
    println!("there.");
    println!();
    println!("Not implemented (refused): --adjust, --predict, --update-drift, --getepoch,");
    println!("--setepoch, --epoch, --directisa, --vl-read, --vl-clear, --param-get, --param-set.");
}

/// The write delay a clock needs: half a second for the PC CMOS clock and
/// for a clock whose driver cannot be determined, none for the others
/// (hwclock(8), --delay).
fn default_delay(device: &str) -> f64 {
    let name = device.rsplit('/').next().unwrap_or("");
    match std::fs::read_to_string(format!("/sys/class/rtc/{}/name", name)) {
        Ok(driver) if !driver.trim_start().starts_with("rtc_cmos") => 0.0,
        _ => 0.5,
    }
}

fn open_clock(plan: &Plan, write: bool, log: clock::Log) -> Result<(Device, String), String> {
    let candidates: Vec<&str> = match &plan.rtc {
        Some(p) => vec![p.as_str()],
        None => RTC_DEVICES.to_vec(),
    };
    let mut last = String::new();
    for path in &candidates {
        log(format!("Trying to open: {}", path));
        match open_device(path, write) {
            Ok(d) => return Ok((d, path.to_string())),
            Err(e) => last = format!("cannot open {}: {}", path, jxutil::plain(&e)),
        }
    }
    if candidates.len() > 1 {
        last = format!("cannot open the Hardware Clock (tried {}); the last error: {}", candidates.join(", "), last);
    }
    Err(last)
}

fn run(plan: &Plan) -> Result<(), String> {
    let verbose = plan.verbose;
    let mut log = |line: String| {
        if verbose {
            println!("{}", line);
        }
    };
    // SAFETY: tzset() reads TZ and the zone files and sets the C
    // library's timezone state; nothing else runs in this process yet.
    unsafe {
        tzset();
    }
    let mut host = Host;

    // A bad date is reported before anything else is said or done.
    let when = match (&plan.function, &plan.date) {
        (Function::Set, Some(d)) => Some(clock::parse_date(&host, d).ok_or_else(|| format!("invalid date '{}'", d))?),
        _ => None,
    };

    let adj = if plan.noadjfile {
        Adjtime::default()
    } else {
        match std::fs::read_to_string(&plan.adjfile) {
            Ok(text) => {
                let (adj, warnings) = Adjtime::parse(&text);
                for w in warnings {
                    eprintln!("hwclock: Warning: {}", w);
                }
                adj
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Adjtime::default(),
            Err(e) => return Err(format!("cannot read {}: {}", plan.adjfile, jxutil::plain(&e))),
        }
    };
    let scale = plan.scale.or(adj.scale).unwrap_or(Timescale::Utc);
    log(format!(
        "Assuming hardware clock is kept in {} time.",
        match scale {
            Timescale::Utc => "UTC",
            Timescale::Local => "local",
        }
    ));
    let mut mode = Mode { scale, test: plan.test, delay: plan.delay.unwrap_or(0.0) };

    if plan.function == Function::Systz {
        clock::systz(&mut host, mode, &mut log)?;
        if plan.test {
            println!("Test mode: nothing was changed.");
        }
        return Ok(());
    }

    let sets_clock = matches!(plan.function, Function::Systohc | Function::Set);

    // In test mode a set function has no use for the device.
    let mut device: Box<dyn Rtc> = if sets_clock && plan.test {
        Box::new(NoDevice)
    } else {
        let (device, path) = open_clock(plan, sets_clock, &mut log)?;
        if sets_clock && plan.delay.is_none() {
            mode.delay = default_delay(&path);
        }
        Box::new(device)
    };
    if sets_clock {
        log(format!("Using delay: {:.6} seconds", mode.delay));
    }

    let written = match plan.function {
        Function::Show => {
            println!("{}", clock::show(device.as_mut(), &mut host, mode, None, &mut log)?);
            None
        }
        Function::Get => {
            println!("{}", clock::show(device.as_mut(), &mut host, mode, Some(&adj), &mut log)?);
            None
        }
        Function::Hctosys => {
            clock::hctosys(device.as_mut(), &mut host, mode, &adj, &mut log)?;
            None
        }
        Function::Systohc => Some(clock::systohc(device.as_mut(), &mut host, mode, &mut log)?),
        Function::Set => Some(clock::set(device.as_mut(), &mut host, mode, when.expect("date was parsed"), &mut log)?),
        Function::Systz => unreachable!("handled above"),
    };

    if let Some(t) = written {
        if !plan.noadjfile {
            let new = adj.after_set(t, scale).render();
            log(format!("New {} data:\n{}", plan.adjfile, new.trim_end()));
            if !plan.test {
                pwfile::replace(&plan.adjfile, new.as_bytes(), false, None)
                    .map_err(|e| format!("the Hardware Clock was set, but {} could not be updated: {}", plan.adjfile, jxutil::plain(&e)))?;
            }
        }
    }
    if plan.test {
        println!("Test mode: nothing was changed.");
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
        Err(Stop::Usage(m)) => return ExitCode::from(jxutil::opts::usage_error("hwclock", &m)),
        Err(Stop::Fail(m)) => {
            eprintln!("hwclock: {}", m);
            return ExitCode::FAILURE;
        }
    };
    match run(&plan) {
        Ok(()) => ExitCode::SUCCESS,
        Err(m) => {
            eprintln!("hwclock: {}", m);
            ExitCode::FAILURE
        }
    }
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
            other => panic!("{:?} -> {:?}", words, other),
        }
    }

    #[test]
    fn functions_and_timescale() {
        assert_eq!(p(&[]).unwrap().function, Function::Show);
        for (words, f) in [
            (&["-r"][..], Function::Show),
            (&["--show"], Function::Show),
            (&["--get"], Function::Get),
            (&["-s"], Function::Hctosys),
            (&["--hctosys"], Function::Hctosys),
            (&["-w"], Function::Systohc),
            (&["--systohc"], Function::Systohc),
            (&["--systz"], Function::Systz),
            (&["--set", "--date", "2026-01-01"], Function::Set),
        ] {
            assert_eq!(p(words).unwrap().function, f, "{:?}", words);
        }
        // The forms the 0.1.1 parser rejected or ignored.
        assert_eq!(p(&["-u"]).unwrap().scale, Some(Timescale::Utc));
        assert_eq!(p(&["--utc"]).unwrap().scale, Some(Timescale::Utc));
        assert_eq!(p(&["-l"]).unwrap().scale, Some(Timescale::Local));
        assert_eq!(p(&["--localtime"]).unwrap().scale, Some(Timescale::Local));
        assert_eq!(p(&["--show"]).unwrap().scale, None);
        // What the boot script runs.
        let plan = p(&["--systz", "--utc"]).unwrap();
        assert_eq!((plan.function, plan.scale), (Function::Systz, Some(Timescale::Utc)));
        let plan = p(&["--hctosys", "--localtime"]).unwrap();
        assert_eq!((plan.function, plan.scale), (Function::Hctosys, Some(Timescale::Local)));
        let plan = p(&["-wu"]).unwrap();
        assert_eq!((plan.function, plan.scale), (Function::Systohc, Some(Timescale::Utc)));
    }

    #[test]
    fn options() {
        let plan = p(&["-f", "/dev/rtc1", "--adjfile=/x/adj", "--delay", "0.25", "-v"]).unwrap();
        assert_eq!(plan.rtc.as_deref(), Some("/dev/rtc1"));
        assert_eq!(plan.adjfile, "/x/adj");
        assert_eq!(plan.delay, Some(0.25));
        assert!(plan.verbose && !plan.test);
        assert_eq!(p(&["--rtc=/dev/rtc"]).unwrap().rtc.as_deref(), Some("/dev/rtc"));
        // --test implies --verbose; -D is the old name of --verbose.
        let plan = p(&["--test"]).unwrap();
        assert!(plan.test && plan.verbose);
        assert!(p(&["-D"]).unwrap().verbose);
        assert!(p(&["--noadjfile", "-u"]).unwrap().noadjfile);
        // --date without --set is accepted and unused.
        assert_eq!(p(&["--show", "--date=2026-01-01"]).unwrap().function, Function::Show);
        assert_eq!(p(&["--help"]), Err(Stop::Help));
        assert_eq!(p(&["-V"]), Err(Stop::Version));
    }

    #[test]
    fn refusals() {
        assert_eq!(fail(&["-u", "-l"]), "--utc and --localtime cannot be used together");
        assert_eq!(fail(&["--systz", "--hctosys"]), "only one function can be given at a time (--systz and --hctosys were given)");
        assert_eq!(fail(&["-r", "-w"]), "only one function can be given at a time (--show and --systohc were given)");
        assert_eq!(fail(&["--noadjfile"]), "with --noadjfile, either --utc or --localtime must be given");
        assert_eq!(fail(&["--set"]), "--date is required for --set");
        assert_eq!(fail(&["extra"]), "too many arguments");
        assert_eq!(fail(&["--bogus"]), "unrecognized option '--bogus'");
        assert_eq!(fail(&["-t"]), "invalid option -- 't'");
        assert!(fail(&["--delay=2"]).starts_with("invalid --delay argument: '2'"));
        assert!(fail(&["--delay=x"]).starts_with("invalid --delay argument: 'x'"));
        for (words, name) in [
            (&["--adjust"][..], "--adjust"),
            (&["-a"], "-a"),
            (&["--predict", "--date=2026-01-01"], "--predict"),
            (&["--systohc", "--update-drift"], "--update-drift"),
            (&["--getepoch"], "--getepoch"),
            (&["--setepoch", "--epoch=1900"], "--setepoch"),
            (&["--directisa"], "--directisa"),
            (&["--vl-read"], "--vl-read"),
            (&["--param-get=features"], "--param-get"),
        ] {
            assert_eq!(fail(words), format!("option {} is not supported by this implementation", name), "{:?}", words);
        }
        // The same function twice is not a conflict.
        assert_eq!(p(&["-r", "--show"]).unwrap().function, Function::Show);
    }
}
