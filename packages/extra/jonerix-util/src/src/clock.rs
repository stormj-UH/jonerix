//! The logic behind `hwclock`, written against two small traits so that
//! the test suite can run every function against a simulated clock.
//! Nothing in this module opens a device or changes a clock; the binary
//! supplies the real implementations.
//!
//! Reference: hwclock(8) and adjtime_config(5) (behaviour), settimeofday(2)
//! (kernel timezone and the "warp clock" rule), rtc(4).

use std::io;

/// Which timescale the hardware clock keeps.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Timescale {
    Utc,
    Local,
}

/// A calendar date and time of day, without a timezone.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Civil {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub min: u32,
    pub sec: u32,
}

/// Days since 1970-01-01 of a proleptic Gregorian date.
pub fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (month as i64 + 9) % 12; // March = 0
    let doy = (153 * mp + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The inverse of [`days_from_civil`].
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + if month <= 2 { 1 } else { 0 };
    (year, month, day)
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        _ => 0,
    }
}

impl Civil {
    /// True for a date that exists and a time of day below 24:00:00.
    pub fn is_valid(&self) -> bool {
        (1..=12).contains(&self.month)
            && self.day >= 1
            && self.day <= days_in_month(self.year, self.month)
            && self.hour < 24
            && self.min < 60
            && self.sec < 60
    }

    /// Seconds since the epoch when these fields are read as UTC.
    pub fn as_utc(&self) -> i64 {
        days_from_civil(self.year, self.month, self.day) * 86_400
            + self.hour as i64 * 3600
            + self.min as i64 * 60
            + self.sec as i64
    }

    /// The UTC date and time of an epoch second.
    pub fn from_utc(t: i64) -> Civil {
        let (year, month, day) = civil_from_days(t.div_euclid(86_400));
        let s = t.rem_euclid(86_400);
        Civil { year, month, day, hour: (s / 3600) as u32, min: (s % 3600 / 60) as u32, sec: (s % 60) as u32 }
    }
}

/// The hardware clock: it holds a date and time of day and nothing else.
pub trait Rtc {
    fn read(&mut self) -> io::Result<Civil>;
    fn write(&mut self, t: &Civil) -> io::Result<()>;
}

/// The running system: its clock, the kernel's timezone, and the
/// configured local timezone.
pub trait System {
    /// System time: seconds since the epoch and microseconds.
    fn now(&self) -> (i64, u32);
    /// Let this many microseconds pass.
    fn pause(&mut self, micros: u64);
    fn set_time(&mut self, sec: i64, micros: u32) -> io::Result<()>;
    /// settimeofday(NULL, {minutes_west, 0}).
    fn set_kernel_tz(&mut self, minutes_west: i32) -> io::Result<()>;
    /// How many seconds local time is ahead of UTC at epoch second `t`.
    fn utc_offset(&self, t: i64) -> i64;
    /// The epoch second at which local clocks show `c`.
    fn local_to_utc(&self, c: &Civil) -> Option<i64>;
}

/// The contents of the adjtime file (adjtime_config(5)).
#[derive(Clone, Debug, PartialEq)]
pub struct Adjtime {
    /// Systematic drift in seconds per day.
    pub drift: f64,
    /// When the clock was last set or adjusted (epoch seconds, 0 = never).
    pub last_adjust: i64,
    /// Line 1, third number: a correction that is still outstanding.
    pub not_adjusted: f64,
    /// When the clock was last calibrated (epoch seconds, 0 = never).
    pub last_calibration: i64,
    /// Line 3, if present.
    pub scale: Option<Timescale>,
}

impl Default for Adjtime {
    fn default() -> Self {
        Adjtime { drift: 0.0, last_adjust: 0, not_adjusted: 0.0, last_calibration: 0, scale: None }
    }
}

impl Adjtime {
    /// Parse the file. What cannot be understood is reported in the second
    /// value and read as zero / unset, so a damaged file never stops the
    /// clock from being read.
    pub fn parse(text: &str) -> (Adjtime, Vec<String>) {
        let mut adj = Adjtime::default();
        let mut warnings = Vec::new();
        if text.trim().is_empty() {
            return (adj, warnings);
        }
        let mut lines = text.lines();
        let first = lines.next().unwrap_or("");
        let nums: Vec<&str> = first.split_whitespace().collect();
        match (
            nums.first().and_then(|s| s.parse::<f64>().ok()).filter(|d| d.is_finite()),
            nums.get(1).and_then(|s| s.parse::<i64>().ok()),
            nums.get(2).and_then(|s| s.parse::<f64>().ok()).filter(|d| d.is_finite()),
        ) {
            (Some(drift), Some(last), Some(rest)) => {
                adj.drift = drift;
                adj.last_adjust = last;
                adj.not_adjusted = rest;
            }
            _ => warnings.push(format!("unrecognized line in adjtime file: {}", first)),
        }
        if let Some(second) = lines.next() {
            match second.trim().parse::<i64>() {
                Ok(t) => adj.last_calibration = t,
                Err(_) => warnings.push(format!("unrecognized line in adjtime file: {}", second)),
            }
        }
        match lines.next().map(str::trim) {
            Some("UTC") => adj.scale = Some(Timescale::Utc),
            Some("LOCAL") => adj.scale = Some(Timescale::Local),
            Some("") | None => {}
            Some(_) => warnings.push("unrecognized third line in adjtime file (expected UTC or LOCAL)".to_string()),
        }
        (adj, warnings)
    }

    /// The file as written after the clock was set at `when`: the drift
    /// rate is kept, both timestamps become `when`.
    pub fn after_set(&self, when: i64, scale: Timescale) -> Adjtime {
        Adjtime { drift: self.drift, last_adjust: when, not_adjusted: 0.0, last_calibration: when, scale: Some(scale) }
    }

    pub fn render(&self) -> String {
        format!(
            "{:.6} {} {:.6}\n{}\n{}\n",
            self.drift,
            self.last_adjust,
            self.not_adjusted,
            self.last_calibration,
            match self.scale {
                Some(Timescale::Local) => "LOCAL",
                _ => "UTC",
            }
        )
    }

    /// Seconds to add to a hardware-clock reading taken at `hw` to make up
    /// for its systematic drift since the last adjustment. Zero when no
    /// drift rate is recorded or the clock was never set by hwclock: there
    /// is then no period to apply a rate to.
    pub fn drift_at(&self, hw: i64) -> f64 {
        if self.last_adjust <= 0 || hw < self.last_adjust {
            return 0.0;
        }
        self.drift * (hw - self.last_adjust) as f64 / 86_400.0 + self.not_adjusted
    }
}

/// How a function is to be carried out.
#[derive(Clone, Copy, Debug)]
pub struct Mode {
    pub scale: Timescale,
    /// Change nothing; only say what would be done.
    pub test: bool,
    /// Seconds after a full second at which the hardware clock must be
    /// written for it to show that second (0.5 for the PC CMOS clock).
    pub delay: f64,
}

/// Receives one line of commentary at a time (shown with --verbose).
pub type Log<'a> = &'a mut dyn FnMut(String);

/// How long to watch for the hardware clock to tick, and how often.
const TICK_STEP_MICROS: u64 = 2_000;
const TICK_LIMIT_MICROS: u64 = 2_500_000;

/// The epoch second a hardware-clock reading stands for.
pub fn rtc_to_utc(sys: &dyn System, c: &Civil, scale: Timescale) -> Result<i64, String> {
    if !c.is_valid() {
        return Err(format!(
            "the Hardware Clock holds an invalid time ({:04}-{:02}-{:02} {:02}:{:02}:{:02})",
            c.year, c.month, c.day, c.hour, c.min, c.sec
        ));
    }
    match scale {
        Timescale::Utc => Ok(c.as_utc()),
        Timescale::Local => {
            sys.local_to_utc(c).ok_or_else(|| "cannot convert the Hardware Clock's local time to UTC".to_string())
        }
    }
}

/// What the hardware clock must hold at epoch second `t`.
pub fn utc_to_rtc(sys: &dyn System, t: i64, scale: Timescale) -> Civil {
    match scale {
        Timescale::Utc => Civil::from_utc(t),
        Timescale::Local => Civil::from_utc(t + sys.utc_offset(t)),
    }
}

/// Read the hardware clock. With `on_tick`, return at the moment it
/// moves on to a new second, so the value is exact at the time of return.
pub fn read_clock(rtc: &mut dyn Rtc, sys: &mut dyn System, scale: Timescale, on_tick: bool, log: Log) -> Result<i64, String> {
    let read = |rtc: &mut dyn Rtc| rtc.read().map_err(|e| format!("cannot read the Hardware Clock: {}", crate::plain(&e)));
    let mut c = read(rtc)?;
    if on_tick {
        log("Waiting for clock tick...".to_string());
        let first = c;
        let mut waited = 0;
        while c == first {
            if waited >= TICK_LIMIT_MICROS {
                return Err("timed out waiting for the Hardware Clock to tick".to_string());
            }
            sys.pause(TICK_STEP_MICROS);
            waited += TICK_STEP_MICROS;
            c = read(rtc)?;
        }
    }
    let t = rtc_to_utc(sys, &c, scale)?;
    log(format!(
        "Time read from Hardware Clock: {:04}/{:02}/{:02} {:02}:{:02}:{:02} = {} seconds since 1969",
        c.year, c.month, c.day, c.hour, c.min, c.sec, t
    ));
    Ok(t)
}

/// ISO 8601 local date, time and UTC offset, as `--show` prints it.
pub fn format_local(sys: &dyn System, sec: i64, micros: u32) -> String {
    let off = sys.utc_offset(sec);
    let c = Civil::from_utc(sec + off);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:06}{}{:02}:{:02}",
        c.year,
        c.month,
        c.day,
        c.hour,
        c.min,
        c.sec,
        micros,
        if off < 0 { '-' } else { '+' },
        off.abs() / 3600,
        off.abs() % 3600 / 60
    )
}

/// `t` plus a correction in seconds, as whole seconds and microseconds.
/// The correction is split before it is added: an epoch second and a
/// microsecond do not fit one f64 together.
pub fn corrected(t: i64, correction: f64) -> (i64, u32) {
    let whole = correction.floor();
    (t + whole as i64, (((correction - whole) * 1e6) as u32).min(999_999))
}

/// `--show` (drift = None) and `--get` (drift = the adjtime data).
pub fn show(rtc: &mut dyn Rtc, sys: &mut dyn System, mode: Mode, drift: Option<&Adjtime>, log: Log) -> Result<String, String> {
    let hw = read_clock(rtc, sys, mode.scale, false, log)?;
    let correction = drift.map_or(0.0, |a| a.drift_at(hw));
    if drift.is_some() {
        log(format!("Calculated Hardware Clock drift is {:.6} seconds", correction));
    }
    let (sec, micros) = corrected(hw, correction);
    Ok(format_local(sys, sec, micros))
}

/// The kernel's timezone value for local time at `t`: minutes west of UTC.
fn minutes_west(sys: &dyn System, t: i64) -> i32 {
    (-sys.utc_offset(t) / 60) as i32
}

/// Tell the kernel which timescale the hardware clock keeps and what the
/// local timezone is (settimeofday(2)).
///
/// The first settimeofday() after boot that carries a timezone and no
/// time is special: a non-zero offset tells the kernel that the hardware
/// clock, from which it set the system clock, runs on local time, and the
/// kernel moves the system clock to UTC by that offset. So for a clock on
/// UTC a zero offset is sent first, which uses that one chance up
/// harmlessly, and the timezone after it. For a clock on local time the
/// offset is sent at once.
fn inform_kernel(sys: &mut dyn System, mode: Mode, t: i64, log: Log) -> Result<(), String> {
    let west = minutes_west(sys, t);
    let call = |sys: &mut dyn System, west: i32, why: &str, log: Log| -> Result<(), String> {
        log(format!("Calling settimeofday(NULL, {}) to {}.", west, why));
        if mode.test {
            return Ok(());
        }
        sys.set_kernel_tz(west).map_err(|e| format!("settimeofday() failed: {}", crate::plain(&e)))
    };
    match mode.scale {
        Timescale::Utc => {
            call(sys, 0, "tell the kernel the Hardware Clock is on UTC", log)?;
            if west != 0 {
                call(sys, west, "set the kernel timezone", log)?;
            }
        }
        Timescale::Local => {
            call(sys, west, "tell the kernel the Hardware Clock is on local time and set the kernel timezone", log)?;
        }
    }
    Ok(())
}

/// `--systz`: the kernel part of `--hctosys`, without reading the
/// hardware clock or setting the system clock.
pub fn systz(sys: &mut dyn System, mode: Mode, log: Log) -> Result<(), String> {
    let (now, _) = sys.now();
    inform_kernel(sys, mode, now, log)
}

/// `--hctosys`: set the system clock from the hardware clock.
pub fn hctosys(rtc: &mut dyn Rtc, sys: &mut dyn System, mode: Mode, adj: &Adjtime, log: Log) -> Result<(), String> {
    let hw = read_clock(rtc, sys, mode.scale, true, log)?;
    let correction = adj.drift_at(hw);
    log(format!("Calculated Hardware Clock drift is {:.6} seconds", correction));
    let (sec, micros) = corrected(hw, correction);
    inform_kernel(sys, mode, sec, log)?;
    log(format!("Calling settimeofday({}.{:06}, NULL) to set the System time.", sec, micros));
    if mode.test {
        return Ok(());
    }
    sys.set_time(sec, micros).map_err(|e| format!("settimeofday() failed: {}", crate::plain(&e)))
}

/// Put `t` into the hardware clock at the moment the system clock reads
/// `t` plus the clock's write delay, so that both tick together.
fn write_clock(rtc: &mut dyn Rtc, sys: &dyn System, mode: Mode, t: i64, log: Log) -> Result<(), String> {
    let c = utc_to_rtc(sys, t, mode.scale);
    log(format!("Setting Hardware Clock to {:02}:{:02}:{:02} = {} seconds since 1969", c.hour, c.min, c.sec, t));
    if mode.test {
        return Ok(());
    }
    rtc.write(&c).map_err(|e| format!("cannot set the Hardware Clock: {}", crate::plain(&e)))
}

fn delay_micros(mode: Mode) -> i64 {
    (mode.delay.clamp(0.0, 0.999_999) * 1e6) as i64
}

/// `--systohc`: set the hardware clock from the system clock. Returns the
/// time written.
pub fn systohc(rtc: &mut dyn Rtc, sys: &mut dyn System, mode: Mode, log: Log) -> Result<i64, String> {
    let delay = delay_micros(mode);
    let (sec, micros) = sys.now();
    // The next moment of the form "full second + delay".
    let target = if (micros as i64) <= delay { sec } else { sec + 1 };
    let wait = (target - sec) * 1_000_000 + delay - micros as i64;
    if !mode.test && wait > 0 {
        sys.pause(wait as u64);
    }
    write_clock(rtc, sys, mode, target, log)?;
    Ok(target)
}

/// `--set --date`: set the hardware clock to `when`. Returns `when`.
pub fn set(rtc: &mut dyn Rtc, sys: &mut dyn System, mode: Mode, when: i64, log: Log) -> Result<i64, String> {
    let delay = delay_micros(mode);
    if !mode.test && delay > 0 {
        sys.pause(delay as u64);
    }
    write_clock(rtc, sys, mode, when, log)?;
    Ok(when)
}

/// Parse a `--date` argument: local date and time in ISO 8601 order.
/// Accepted: "YYYY-MM-DD", "YYYY-MM-DD HH:MM[:SS]" (also with "T"
/// between the two), and "HH:MM[:SS]" for today. Fractions of a second
/// are dropped. Anything else, and any date that does not exist, is None.
pub fn parse_date(sys: &dyn System, s: &str) -> Option<i64> {
    let s = s.trim();
    let (date, time) = match s.split_once([' ', 'T']) {
        Some((d, t)) => (Some(d), Some(t.trim())),
        None if s.contains(':') => (None, Some(s)),
        None => (Some(s), None),
    };
    let number = |t: &str, digits: std::ops::RangeInclusive<usize>| -> Option<u32> {
        if digits.contains(&t.len()) && t.bytes().all(|b| b.is_ascii_digit()) {
            t.parse().ok()
        } else {
            None
        }
    };
    let (year, month, day) = match date {
        Some(d) => {
            let mut it = d.split('-');
            let y = number(it.next()?, 4..=4)?;
            let m = number(it.next()?, 1..=2)?;
            let dd = number(it.next()?, 1..=2)?;
            if it.next().is_some() {
                return None;
            }
            (y as i64, m, dd)
        }
        None => {
            let (now, _) = sys.now();
            let today = Civil::from_utc(now + sys.utc_offset(now));
            (today.year, today.month, today.day)
        }
    };
    let (hour, min, sec) = match time {
        Some(t) => {
            let mut it = t.split(':');
            let h = number(it.next()?, 1..=2)?;
            let m = number(it.next()?, 2..=2)?;
            let sec = match it.next() {
                // Whole seconds, with an optional fraction that is dropped.
                Some(sec) => {
                    let (whole, frac) = sec.split_once('.').unwrap_or((sec, "0"));
                    if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
                        return None;
                    }
                    number(whole, 2..=2)?
                }
                None => 0,
            };
            if it.next().is_some() {
                return None;
            }
            (h, m, sec)
        }
        None => (0, 0, 0),
    };
    let c = Civil { year, month, day, hour, min, sec };
    if !c.is_valid() {
        return None;
    }
    sys.local_to_utc(&c)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    /// 2026-12-19 05:06:21 UTC.
    const T0: i64 = 1_797_656_781;

    #[derive(Debug, PartialEq, Clone)]
    enum Call {
        SetTime(i64, u32),
        KernelTz(i32),
        RtcWrite(Civil, i64),
    }

    /// One simulated machine: true time advances only through `pause`.
    #[derive(Clone)]
    struct World {
        /// True time in microseconds since the epoch.
        true_micros: Rc<Cell<i64>>,
        /// System clock minus true time, microseconds.
        sys_error: Rc<Cell<i64>>,
        /// Hardware clock (as an epoch value of its fields) minus true time.
        rtc_error: Rc<Cell<i64>>,
        /// Local time minus UTC, seconds.
        offset: i64,
        calls: Rc<RefCell<Vec<Call>>>,
        rtc_stopped: bool,
    }

    impl World {
        fn new(start_micros: i64, offset: i64) -> World {
            World {
                true_micros: Rc::new(Cell::new(start_micros)),
                sys_error: Rc::new(Cell::new(0)),
                rtc_error: Rc::new(Cell::new(0)),
                offset,
                calls: Rc::new(RefCell::new(Vec::new())),
                rtc_stopped: false,
            }
        }
        fn calls(&self) -> Vec<Call> {
            self.calls.borrow().clone()
        }
        fn sys_micros(&self) -> i64 {
            self.true_micros.get() + self.sys_error.get()
        }
        fn rtc_micros(&self) -> i64 {
            self.true_micros.get() + self.rtc_error.get()
        }
    }

    impl System for World {
        fn now(&self) -> (i64, u32) {
            let m = self.sys_micros();
            (m.div_euclid(1_000_000), m.rem_euclid(1_000_000) as u32)
        }
        fn pause(&mut self, micros: u64) {
            self.true_micros.set(self.true_micros.get() + micros as i64);
        }
        fn set_time(&mut self, sec: i64, micros: u32) -> io::Result<()> {
            self.calls.borrow_mut().push(Call::SetTime(sec, micros));
            self.sys_error.set(sec * 1_000_000 + micros as i64 - self.true_micros.get());
            Ok(())
        }
        fn set_kernel_tz(&mut self, minutes_west: i32) -> io::Result<()> {
            self.calls.borrow_mut().push(Call::KernelTz(minutes_west));
            Ok(())
        }
        fn utc_offset(&self, _t: i64) -> i64 {
            self.offset
        }
        fn local_to_utc(&self, c: &Civil) -> Option<i64> {
            Some(c.as_utc() - self.offset)
        }
    }

    impl Rtc for World {
        fn read(&mut self) -> io::Result<Civil> {
            if self.rtc_stopped {
                return Ok(Civil::from_utc(T0));
            }
            Ok(Civil::from_utc(self.rtc_micros().div_euclid(1_000_000)))
        }
        fn write(&mut self, t: &Civil) -> io::Result<()> {
            // The clock restarts its second when written.
            self.rtc_error.set(t.as_utc() * 1_000_000 - self.true_micros.get());
            self.calls.borrow_mut().push(Call::RtcWrite(*t, self.sys_micros()));
            Ok(())
        }
    }

    fn mode(scale: Timescale) -> Mode {
        Mode { scale, test: false, delay: 0.0 }
    }

    fn quiet() -> impl FnMut(String) {
        |_| {}
    }

    /// Two handles on one world: the functions take the clock and the
    /// system as separate arguments.
    fn pair(w: &World) -> (World, World) {
        (w.clone(), w.clone())
    }

    #[test]
    fn calendar_arithmetic() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        assert_eq!(Civil::from_utc(T0), Civil { year: 2026, month: 12, day: 19, hour: 5, min: 6, sec: 21 });
        assert_eq!(Civil::from_utc(-1), Civil { year: 1969, month: 12, day: 31, hour: 23, min: 59, sec: 59 });
        assert_eq!(Civil::from_utc(951_782_400), Civil { year: 2000, month: 2, day: 29, hour: 0, min: 0, sec: 0 });
        // Every day over eight centuries converts there and back.
        let mut prev = None;
        for days in -146_097..(2 * 146_097) {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days);
            let c = Civil { year: y, month: m, day: d, hour: 23, min: 59, sec: 59 };
            assert!(c.is_valid(), "{:?}", c);
            assert_eq!(Civil::from_utc(c.as_utc()), c);
            if let Some(p) = prev {
                assert!((y, m, d) > p);
            }
            prev = Some((y, m, d));
        }
        for bad in [(2026, 2, 29), (2026, 13, 1), (2026, 0, 1), (2026, 4, 31), (2100, 2, 29), (2026, 1, 0)] {
            assert!(!Civil { year: bad.0, month: bad.1, day: bad.2, hour: 0, min: 0, sec: 0 }.is_valid(), "{:?}", bad);
        }
        assert!(Civil { year: 2024, month: 2, day: 29, hour: 0, min: 0, sec: 0 }.is_valid());
        assert!(!Civil { year: 2026, month: 1, day: 1, hour: 24, min: 0, sec: 0 }.is_valid());
        assert!(!Civil { year: 2026, month: 1, day: 1, hour: 0, min: 60, sec: 0 }.is_valid());
        assert!(!Civil { year: 2026, month: 1, day: 1, hour: 0, min: 0, sec: 60 }.is_valid());
    }

    #[test]
    fn show_prints_local_time_whatever_the_clock_keeps() {
        // Clock on UTC, zone UTC-8: the reference prints 2026-12-18 21:06:21-08:00.
        let w = World::new(T0 * 1_000_000, -8 * 3600);
        let (mut r, mut s) = pair(&w);
        let out = show(&mut r, &mut s, mode(Timescale::Utc), None, &mut quiet()).unwrap();
        assert_eq!(out, "2026-12-18 21:06:21.000000-08:00");
        // Clock on local time: its fields are already local.
        let out = show(&mut r, &mut s, mode(Timescale::Local), None, &mut quiet()).unwrap();
        assert_eq!(out, "2026-12-19 05:06:21.000000-08:00");
        // A zone ahead of UTC by a fraction of an hour.
        let w = World::new(T0 * 1_000_000, 5 * 3600 + 1800);
        let (mut r, mut s) = pair(&w);
        let out = show(&mut r, &mut s, mode(Timescale::Utc), None, &mut quiet()).unwrap();
        assert_eq!(out, "2026-12-19 10:36:21.000000+05:30");
        // Showing changes nothing.
        assert!(w.calls().is_empty());
    }

    #[test]
    fn get_applies_the_recorded_drift_and_show_does_not() {
        let w = World::new(T0 * 1_000_000, 0);
        let (mut r, mut s) = pair(&w);
        let adj = Adjtime { drift: 2.0, last_adjust: T0 - 86_400, not_adjusted: 0.0, last_calibration: T0 - 86_400, scale: None };
        let got = show(&mut r, &mut s, mode(Timescale::Utc), Some(&adj), &mut quiet()).unwrap();
        assert_eq!(got, "2026-12-19 05:06:23.000000+00:00");
        let shown = show(&mut r, &mut s, mode(Timescale::Utc), None, &mut quiet()).unwrap();
        assert_eq!(shown, "2026-12-19 05:06:21.000000+00:00");
    }

    #[test]
    fn drift_figures_match_the_reference() {
        // The system time the reference implementation arrives at for
        // these files and clock readings (its --hctosys --test output).
        let a = Adjtime { drift: 2.0, last_adjust: 1_797_571_861, not_adjusted: 0.0, last_calibration: 0, scale: None };
        let hw = 1_797_658_262; // 86401 s after the last adjustment
        assert_eq!(corrected(hw, a.drift_at(hw)), (1_797_658_264, 23));
        let a = Adjtime { drift: -3.5, last_adjust: 1_797_615_061, not_adjusted: 0.0, last_calibration: 0, scale: None };
        let hw = 1_797_658_265; // 43204 s
        assert_eq!(corrected(hw, a.drift_at(hw)), (1_797_658_263, 249_837));
        let a = Adjtime { drift: 0.0, last_adjust: 1_797_615_061, not_adjusted: 5.0, last_calibration: 0, scale: None };
        let hw = 1_797_658_266;
        assert_eq!(corrected(hw, a.drift_at(hw)), (1_797_658_271, 0));
        assert_eq!(corrected(100, 0.0), (100, 0));
        assert_eq!(corrected(100, -0.25), (99, 750_000));
        // No record of when the clock was set: nothing to multiply the rate by.
        let a = Adjtime { drift: 2.0, last_adjust: 0, not_adjusted: 0.0, last_calibration: 0, scale: None };
        assert_eq!(a.drift_at(T0), 0.0);
        assert_eq!(Adjtime::default().drift_at(T0), 0.0);
    }

    #[test]
    fn adjtime_file_round_trip() {
        let (a, w) = Adjtime::parse("2.000000 1797571861 0.000000\n1797571861\nLOCAL\n");
        assert!(w.is_empty());
        assert_eq!(a, Adjtime { drift: 2.0, last_adjust: 1_797_571_861, not_adjusted: 0.0, last_calibration: 1_797_571_861, scale: Some(Timescale::Local) });
        assert_eq!(a.render(), "2.000000 1797571861 0.000000\n1797571861\nLOCAL\n");
        // After a set: the rate is kept, both timestamps move.
        assert_eq!(a.after_set(T0, Timescale::Utc).render(), format!("2.000000 {} 0.000000\n{}\nUTC\n", T0, T0));
        assert_eq!(Adjtime::default().after_set(T0, Timescale::Local).render(), format!("0.000000 {} 0.000000\n{}\nLOCAL\n", T0, T0));
        // Missing pieces.
        assert_eq!(Adjtime::parse(""), (Adjtime::default(), vec![]));
        let (a, w) = Adjtime::parse("0.0 0 0.0\n0\n");
        assert!(w.is_empty());
        assert_eq!(a.scale, None);
        let (a, w) = Adjtime::parse("0.0 0 0.0\n0\nUTC\n");
        assert!(w.is_empty());
        assert_eq!(a.scale, Some(Timescale::Utc));
        // Damage is reported and read as "nothing known".
        let (a, w) = Adjtime::parse("garbage\nx\nwhat\n");
        assert_eq!(a, Adjtime::default());
        assert_eq!(w.len(), 3);
        let (a, w) = Adjtime::parse("nan 5 inf\n7\n");
        assert_eq!(a.drift, 0.0);
        assert_eq!(a.last_calibration, 7);
        assert_eq!(w.len(), 1);
    }

    #[test]
    fn hctosys_sets_the_system_clock_at_the_tick() {
        // System clock 90 s slow; hardware clock right and 0.3 s into a second.
        let w = World::new(T0 * 1_000_000 + 300_000, 0);
        w.sys_error.set(-90_000_000);
        let (mut r, mut s) = pair(&w);
        hctosys(&mut r, &mut s, mode(Timescale::Utc), &Adjtime::default(), &mut quiet()).unwrap();
        // UTC clock: a zero offset first; no second call since the zone is UTC.
        assert_eq!(w.calls(), vec![Call::KernelTz(0), Call::SetTime(T0 + 1, 0)]);
        // The system clock is now within one polling step of true time.
        assert!(w.sys_error.get().abs() <= TICK_STEP_MICROS as i64, "{}", w.sys_error.get());
    }

    #[test]
    fn hctosys_with_a_local_clock_and_a_zone() {
        // Zone UTC-8 (480 minutes west). Clock on UTC.
        let w = World::new(T0 * 1_000_000, -8 * 3600);
        let (mut r, mut s) = pair(&w);
        hctosys(&mut r, &mut s, mode(Timescale::Utc), &Adjtime::default(), &mut quiet()).unwrap();
        assert_eq!(w.calls(), vec![Call::KernelTz(0), Call::KernelTz(480), Call::SetTime(T0 + 1, 0)]);

        // Clock on local time: it shows 8 hours less than UTC.
        let w = World::new(T0 * 1_000_000, -8 * 3600);
        w.rtc_error.set(-8 * 3600 * 1_000_000);
        let (mut r, mut s) = pair(&w);
        hctosys(&mut r, &mut s, mode(Timescale::Local), &Adjtime::default(), &mut quiet()).unwrap();
        // One call carrying the offset, never a zero first; then the UTC time.
        assert_eq!(w.calls(), vec![Call::KernelTz(480), Call::SetTime(T0 + 1, 0)]);

        // East of UTC the kernel value is negative.
        let w = World::new(T0 * 1_000_000, 5 * 3600 + 1800);
        w.rtc_error.set((5 * 3600 + 1800) * 1_000_000);
        let (mut r, mut s) = pair(&w);
        hctosys(&mut r, &mut s, mode(Timescale::Local), &Adjtime::default(), &mut quiet()).unwrap();
        assert_eq!(w.calls(), vec![Call::KernelTz(-330), Call::SetTime(T0 + 1, 0)]);
    }

    #[test]
    fn hctosys_compensates_drift() {
        let w = World::new(T0 * 1_000_000, 0);
        let (mut r, mut s) = pair(&w);
        // Half a day since the last adjustment at -3 s/day: 1.5 s to take off.
        let adj = Adjtime { drift: -3.0, last_adjust: T0 + 1 - 43_200, not_adjusted: 0.0, last_calibration: 0, scale: None };
        hctosys(&mut r, &mut s, mode(Timescale::Utc), &adj, &mut quiet()).unwrap();
        assert_eq!(w.calls(), vec![Call::KernelTz(0), Call::SetTime(T0 - 1, 500_000)]);
    }

    #[test]
    fn a_stopped_or_invalid_clock_is_an_error_not_a_time() {
        let mut w = World::new(T0 * 1_000_000, 0);
        w.rtc_stopped = true;
        let (mut r, mut s) = pair(&w);
        let err = hctosys(&mut r, &mut s, mode(Timescale::Utc), &Adjtime::default(), &mut quiet()).unwrap_err();
        assert!(err.contains("timed out"), "{}", err);
        assert!(w.calls().is_empty(), "{:?}", w.calls());

        struct Junk;
        impl Rtc for Junk {
            fn read(&mut self) -> io::Result<Civil> {
                Ok(Civil { year: 2026, month: 2, day: 31, hour: 0, min: 0, sec: 0 })
            }
            fn write(&mut self, _: &Civil) -> io::Result<()> {
                Ok(())
            }
        }
        let w = World::new(T0 * 1_000_000, 0);
        let mut s = w.clone();
        let err = show(&mut Junk, &mut s, mode(Timescale::Utc), None, &mut quiet()).unwrap_err();
        assert!(err.contains("invalid time"), "{}", err);

        struct Broken;
        impl Rtc for Broken {
            fn read(&mut self) -> io::Result<Civil> {
                Err(io::Error::from_raw_os_error(25))
            }
            fn write(&mut self, _: &Civil) -> io::Result<()> {
                Err(io::Error::from_raw_os_error(13))
            }
        }
        let err = show(&mut Broken, &mut s, mode(Timescale::Utc), None, &mut quiet()).unwrap_err();
        assert!(err.starts_with("cannot read the Hardware Clock: "), "{}", err);
        let err = systohc(&mut Broken, &mut s, mode(Timescale::Utc), &mut quiet()).unwrap_err();
        assert!(err.starts_with("cannot set the Hardware Clock: "), "{}", err);
        assert!(w.calls().is_empty());
    }

    #[test]
    fn systz_informs_the_kernel_and_touches_no_clock() {
        struct NoClock;
        // systz takes no clock at all; this shows the call list is complete.
        let _ = NoClock;
        for (scale, offset, expect) in [
            (Timescale::Utc, 0, vec![Call::KernelTz(0)]),
            (Timescale::Utc, -8 * 3600, vec![Call::KernelTz(0), Call::KernelTz(480)]),
            (Timescale::Utc, 19_800, vec![Call::KernelTz(0), Call::KernelTz(-330)]),
            (Timescale::Local, -8 * 3600, vec![Call::KernelTz(480)]),
            (Timescale::Local, 19_800, vec![Call::KernelTz(-330)]),
            (Timescale::Local, 0, vec![Call::KernelTz(0)]),
        ] {
            let w = World::new(T0 * 1_000_000, offset);
            let mut s = w.clone();
            systz(&mut s, mode(scale), &mut quiet()).unwrap();
            assert_eq!(w.calls(), expect, "{:?} {}", scale, offset);
        }
    }

    #[test]
    fn systohc_writes_the_second_as_it_begins() {
        // 0.25 s into a second, a clock that wants no delay: wait for the
        // next second and write it then.
        let w = World::new(T0 * 1_000_000 + 250_000, 0);
        let (mut r, mut s) = pair(&w);
        let written = systohc(&mut r, &mut s, mode(Timescale::Utc), &mut quiet()).unwrap();
        assert_eq!(written, T0 + 1);
        assert_eq!(w.calls(), vec![Call::RtcWrite(Civil::from_utc(T0 + 1), (T0 + 1) * 1_000_000)]);
        // Afterwards both clocks agree.
        assert_eq!(w.rtc_error.get(), w.sys_error.get());

        // A PC CMOS clock (delay 0.5): written half a second into the second.
        let w = World::new(T0 * 1_000_000 + 250_000, 0);
        let (mut r, mut s) = pair(&w);
        let m = Mode { scale: Timescale::Utc, test: false, delay: 0.5 };
        assert_eq!(systohc(&mut r, &mut s, m, &mut quiet()).unwrap(), T0);
        assert_eq!(w.calls(), vec![Call::RtcWrite(Civil::from_utc(T0), T0 * 1_000_000 + 500_000)]);
        // Past the half second: the next one.
        let w = World::new(T0 * 1_000_000 + 750_000, 0);
        let (mut r, mut s) = pair(&w);
        assert_eq!(systohc(&mut r, &mut s, m, &mut quiet()).unwrap(), T0 + 1);
        assert_eq!(w.calls(), vec![Call::RtcWrite(Civil::from_utc(T0 + 1), (T0 + 1) * 1_000_000 + 500_000)]);

        // Local timescale: the clock is given local fields.
        let w = World::new(T0 * 1_000_000, -8 * 3600);
        let (mut r, mut s) = pair(&w);
        systohc(&mut r, &mut s, mode(Timescale::Local), &mut quiet()).unwrap();
        assert_eq!(w.calls(), vec![Call::RtcWrite(Civil::from_utc(T0 - 8 * 3600), T0 * 1_000_000)]);
    }

    #[test]
    fn systohc_then_hctosys_is_a_round_trip() {
        for (scale, offset) in [(Timescale::Utc, 0), (Timescale::Utc, 3600), (Timescale::Local, -8 * 3600), (Timescale::Local, 19_800)] {
            let w = World::new(T0 * 1_000_000 + 123_456, offset);
            w.rtc_error.set(-777_000_000);
            let (mut r, mut s) = pair(&w);
            systohc(&mut r, &mut s, mode(scale), &mut quiet()).unwrap();
            // The system clock is then lost ...
            w.sys_error.set(5_000_000_000);
            // ... and restored from the hardware clock.
            hctosys(&mut r, &mut s, mode(scale), &Adjtime::default(), &mut quiet()).unwrap();
            assert!(w.sys_error.get().abs() <= TICK_STEP_MICROS as i64, "{:?} {}: {}", scale, offset, w.sys_error.get());
        }
    }

    #[test]
    fn set_writes_the_given_local_time() {
        // Zone UTC-8, the user asks for 10:11:12 local.
        let w = World::new(T0 * 1_000_000, -8 * 3600);
        let (mut r, mut s) = pair(&w);
        let when = parse_date(&w, "2026-12-18 10:11:12").unwrap();
        assert_eq!(when, 1_797_617_472); // the reference: "Set RTC to 1797617472"
        set(&mut r, &mut s, mode(Timescale::Utc), when, &mut quiet()).unwrap();
        // The reference: "Setting Hardware Clock to 18:11:12".
        assert_eq!(w.calls(), vec![Call::RtcWrite(Civil { year: 2026, month: 12, day: 18, hour: 18, min: 11, sec: 12 }, T0 * 1_000_000)]);
        w.calls.borrow_mut().clear();
        set(&mut r, &mut s, mode(Timescale::Local), when, &mut quiet()).unwrap();
        assert_eq!(w.calls()[0], Call::RtcWrite(Civil { year: 2026, month: 12, day: 18, hour: 10, min: 11, sec: 12 }, w.sys_micros()));
    }

    #[test]
    fn date_forms() {
        let w = World::new(T0 * 1_000_000, 0);
        let at = |s: &str| parse_date(&w, s);
        assert_eq!(at("2026-12-18 10:11:12"), Some(1_797_588_672));
        assert_eq!(at("2026-12-18T10:11:12"), Some(1_797_588_672));
        assert_eq!(at("2026-12-18 10:11:12.75"), Some(1_797_588_672));
        assert_eq!(at("2026-12-18 10:11"), Some(1_797_588_660));
        assert_eq!(at("2026-12-18"), Some(1_797_552_000));
        // A time alone means today (T0 is 2026-12-19).
        assert_eq!(at("16:45"), Some(1_797_698_700));
        assert_eq!(at("16:45:30"), Some(1_797_698_730));
        assert_eq!(at(" 2026-12-18 "), Some(1_797_552_000));
        for bad in [
            "garbage", "", "2026-13-45 99:99:99", "2026-02-30", "2026-12-18 24:00:00", "2026-12-18 10:60", "2026-12-18 10:11:60",
            "12/18/2026", "2026-12", "2026-12-18-01", "26-12-18", "tomorrow", "+5 minutes", "2026-12-18 10", "10:11:12:13",
            "2026-12-18 10:11:12.", "2026-12-18 10:11:12.x", "2026-12-18 10:1", "-2026-12-18", "2026-12-18 +1:00",
        ] {
            assert_eq!(at(bad), None, "{:?}", bad);
        }
    }

    #[test]
    fn test_mode_changes_nothing() {
        let m = |scale| Mode { scale, test: true, delay: 0.5 };
        let w = World::new(T0 * 1_000_000 + 600_000, -8 * 3600);
        let before = w.true_micros.get();
        let (mut r, mut s) = pair(&w);
        let mut lines = Vec::new();
        let mut log = |l: String| lines.push(l);
        systz(&mut s, m(Timescale::Local), &mut log).unwrap();
        systz(&mut s, m(Timescale::Utc), &mut log).unwrap();
        systohc(&mut r, &mut s, m(Timescale::Utc), &mut log).unwrap();
        set(&mut r, &mut s, m(Timescale::Local), T0, &mut log).unwrap();
        // No call that changes a clock or the kernel, and no waiting for a
        // write that will not happen.
        assert!(w.calls().is_empty(), "{:?}", w.calls());
        assert_eq!(w.true_micros.get(), before);
        hctosys(&mut r, &mut s, m(Timescale::Utc), &Adjtime::default(), &mut log).unwrap();
        assert!(w.calls().is_empty(), "{:?}", w.calls());
        // What would have happened is said.
        let all = lines.join("\n");
        assert!(all.contains("Calling settimeofday(NULL, 480) to tell the kernel the Hardware Clock is on local time"), "{}", all);
        assert!(all.contains("Calling settimeofday(NULL, 0) to tell the kernel the Hardware Clock is on UTC."), "{}", all);
        assert!(all.contains("Calling settimeofday(NULL, 480) to set the kernel timezone."), "{}", all);
        assert!(all.contains("Setting Hardware Clock to "), "{}", all);
        assert!(all.contains(", NULL) to set the System time."), "{}", all);
    }
}
