// Copyright (c) 2026 Jon-Erik G. Storm, Inc., a California Corporation,
// doing business as LAVA GOAT SOFTWARE. All rights reserved.
// SPDX-License-Identifier: MIT

//! INDEX freshness: the newest signed INDEX accepted from each mirror.
//!
//! The INDEX signature says who wrote an INDEX, not when: an old INDEX and
//! its signature stay valid for ever, so a mirror (or anyone on the path to
//! it) could answer with last year's pair and hold a machine on packages
//! with known holes.  The generator writes `[meta] timestamp =
//! "YYYY-MM-DDTHH:MM:SSZ"` into every INDEX, inside the signed bytes.  jpkg
//! records, per mirror URL, the newest timestamp it has accepted, and
//! refuses an INDEX older than the newest mark held by any mirror of the
//! list in use.
//!
//! # State file
//!
//! `<root>/var/db/jpkg/index-state`, TOML, one table per mirror:
//!
//! ```toml
//! [[mirror]]
//! url = "https://github.com/stormj-UH/jonerix/releases/download/packages"
//! timestamp = "2026-10-21T20:41:15Z"
//! ```
//!
//! It lives in the package database directory of the root being operated
//! on, not in the cache: clearing `/var/cache/jpkg` must not clear it.
//! Readers and writers serialise on `index-state.lock` (flock); the file is
//! replaced by rename, so a reader never sees half of it.
//!
//! # Cases
//!
//! * The mirror list in use is one repository.  Its mirrors (from
//!   `mirrors.conf`, `repos.conf`, the default, or every URL of
//!   `JPKG_MIRROR`) are compared together: an INDEX from any of them that
//!   is older than the newest mark of any of them is refused ([`judge`]).
//!   A primary that fails or refuses therefore never lets an older INDEX
//!   in through a secondary.
//! * Marks of URLs that are not in the list in use are ignored.  A release
//!   tag pinned once with `JPKG_MIRROR` (`jpkg conform`) keeps its own mark
//!   and never holds back, or warns about, the rolling repository, whose
//!   INDEX is normally published a little before the tag's.
//! * No mark for any mirror of the list (fresh root, list replaced, state
//!   file deleted): the first signed INDEX is accepted and recorded.
//! * Clock: the comparison is between two signed timestamps and never
//!   involves this machine's clock.  The clock is only used to warn about
//!   an INDEX older than [`max_age_days`]; a wrong clock can cause or hide
//!   that warning, nothing else.
//! * A state file that cannot be parsed is moved to `index-state.corrupt`,
//!   a warning says so, and the run continues with no record: that one
//!   update is not protected.  Updates are never blocked by a damaged file.
//! * `JPKG_ALLOW_INDEX_ROLLBACK=1` accepts an older INDEX and lowers the
//!   marks of the list in use to it ([`IndexState::lower`]), so that the
//!   next run accepts the same INDEX without the override.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use nix::fcntl::{Flock, FlockArg};
use serde::{Deserialize, Serialize};

/// Name of the state file inside the package database directory.
pub const STATE_FILE: &str = "index-state";
/// Lock file guarding read-modify-write of the state file.
pub const LOCK_FILE: &str = "index-state.lock";
/// Where an unparsable state file is moved.
pub const CORRUPT_FILE: &str = "index-state.corrupt";
/// Default age, in days, above which an accepted INDEX draws a warning.
/// The rolling repository is re-signed with every published package; a
/// release-tag mirror is frozen by design and will, correctly, be reported
/// as old.
pub const DEFAULT_MAX_AGE_DAYS: u64 = 120;

/// `JPKG_ALLOW_INDEX_ROLLBACK=1`: accept an INDEX older than the recorded one.
pub fn rollback_allowed_by_env() -> bool {
    std::env::var("JPKG_ALLOW_INDEX_ROLLBACK").as_deref() == Ok("1")
}

/// Age limit for the staleness warning: `JPKG_INDEX_MAX_AGE_DAYS` (a
/// number of days; 0 turns the warning off), else [`DEFAULT_MAX_AGE_DAYS`].
pub fn max_age_days() -> u64 {
    match std::env::var("JPKG_INDEX_MAX_AGE_DAYS") {
        Ok(v) => v.trim().parse::<u64>().unwrap_or(DEFAULT_MAX_AGE_DAYS),
        Err(_) => DEFAULT_MAX_AGE_DAYS,
    }
}

/// Parse a timestamp in exactly the form the generator writes,
/// `YYYY-MM-DDTHH:MM:SSZ`, into seconds since the Unix epoch.  Anything
/// else is `None`.  Because the form is fixed-width and zero-padded, two
/// valid timestamps compare chronologically as plain strings.
pub fn parse_timestamp(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() != 20 {
        return None;
    }
    let digits = |r: std::ops::Range<usize>| -> Option<i64> {
        let part = &b[r];
        if !part.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(part).ok()?.parse::<i64>().ok()
    };
    if b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' || b[19] != b'Z' {
        return None;
    }
    let (y, mo, d) = (digits(0..4)?, digits(5..7)?, digits(8..10)?);
    let (h, mi, sec) = (digits(11..13)?, digits(14..16)?, digits(17..19)?);
    if y < 1970 || !(1..=12).contains(&mo) || h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let month_len = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if d < 1 || d > month_len[(mo - 1) as usize] {
        return None;
    }
    // Days since 1970-01-01 (civil-from-days, Gregorian).
    let yy = if mo <= 2 { y - 1 } else { y };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let doy = (153 * (if mo > 2 { mo - 3 } else { mo + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + h * 3_600 + mi * 60 + sec)
}

/// The key a mirror is recorded under: its URL without surrounding white
/// space and without trailing slashes.
pub fn mirror_key(url: &str) -> String {
    url.trim().trim_end_matches('/').to_owned()
}

/// Whole days between `timestamp` and `now` (seconds since the epoch);
/// negative when the timestamp is ahead of the clock.
pub fn age_days(timestamp: &str, now: i64) -> Option<i64> {
    parse_timestamp(timestamp).map(|t| (now - t).div_euclid(86_400))
}

/// Seconds since the epoch according to this machine.
pub fn now_epoch() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Outcome of comparing an offered INDEX with the marks of the mirror list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Not older than any mark of the list, and newer than the mirror's own
    /// mark (or it has none): accept and record.
    Advance,
    /// Not older than any mark of the list and equal to the mirror's own
    /// mark: accept, nothing to record.
    Same,
    /// Older than the mark `seen`, which `from` holds (the offering mirror
    /// itself or another mirror of the list).
    Rollback { seen: String, from: String },
}

/// Compare `offered` (already validated with [`parse_timestamp`]), offered
/// by `mirror`, with the marks of `mirror` and of every mirror in `group`
/// (the list in use; `mirror` is normally one of them).  Marks of other
/// URLs play no part.
pub fn judge(state: &IndexState, group: &[String], mirror: &str, offered: &str) -> Verdict {
    if let Some((from, newest)) = state.newest_of(group, mirror) {
        if offered < newest {
            return Verdict::Rollback { seen: newest.to_owned(), from: from.to_owned() };
        }
    }
    // Here every mark of the list, the mirror's own included, is at most
    // `offered`.
    match state.mark(mirror) {
        Some(own) if own == offered => Verdict::Same,
        _ => Verdict::Advance,
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct StateFile {
    #[serde(default)]
    mirror: Vec<MarkEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MarkEntry {
    url: String,
    timestamp: String,
}

/// How [`IndexState::load`] found the state file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Loaded {
    /// No state file: nothing recorded yet.
    Missing,
    /// Read and parsed.
    Ok,
    /// Present but unusable; the reason.  The returned state is empty.
    Corrupt(String),
}

/// The per-mirror marks of one root.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct IndexState {
    marks: BTreeMap<String, String>,
}

impl IndexState {
    /// Read `dir/index-state`.  Never fails: a missing file is an empty
    /// state, an unreadable or unparsable one is an empty state plus
    /// [`Loaded::Corrupt`].  An entry whose timestamp is not in the exact
    /// form is dropped (and makes the file count as corrupt), so a mark is
    /// always safe to compare as a string.
    pub fn load(dir: &Path) -> (Self, Loaded) {
        let path = dir.join(STATE_FILE);
        let text = match fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return (Self::default(), Loaded::Missing),
            Err(e) => return (Self::default(), Loaded::Corrupt(format!("cannot read: {e}"))),
        };
        let parsed: StateFile = match toml::from_str(&text) {
            Ok(p) => p,
            Err(e) => {
                let first = e.to_string().lines().next().unwrap_or("").to_owned();
                return (Self::default(), Loaded::Corrupt(format!("cannot parse: {first}")));
            }
        };
        let mut marks = BTreeMap::new();
        for m in parsed.mirror {
            if parse_timestamp(&m.timestamp).is_none() {
                return (
                    Self::default(),
                    Loaded::Corrupt(format!("mark for {} is not a timestamp: {:?}", m.url, m.timestamp)),
                );
            }
            let key = mirror_key(&m.url);
            // A duplicated URL keeps its newest mark.
            match marks.get(&key) {
                Some(have) if *have >= m.timestamp => {}
                _ => {
                    marks.insert(key, m.timestamp);
                }
            }
        }
        (Self { marks }, Loaded::Ok)
    }

    /// The mark recorded for `mirror`, if any.
    pub fn mark(&self, mirror: &str) -> Option<&str> {
        self.marks.get(&mirror_key(mirror)).map(String::as_str)
    }

    /// Number of mirrors with a mark.
    pub fn len(&self) -> usize {
        self.marks.len()
    }

    /// True when no mirror has a mark.
    pub fn is_empty(&self) -> bool {
        self.marks.is_empty()
    }

    /// Record `timestamp` for `mirror` (raises or lowers the mark).
    pub fn set(&mut self, mirror: &str, timestamp: &str) {
        self.marks.insert(mirror_key(mirror), timestamp.to_owned());
    }

    /// The newest mark held by `mirror` or by any mirror in `group`, with
    /// the URL that holds it.  URLs outside the two are not looked at.
    pub fn newest_of(&self, group: &[String], mirror: &str) -> Option<(&str, &str)> {
        let mut wanted: Vec<String> = group.iter().map(|u| mirror_key(u)).collect();
        wanted.push(mirror_key(mirror));
        self.marks
            .iter()
            .filter(|(u, _)| wanted.iter().any(|w| w == *u))
            .max_by(|a, b| a.1.cmp(b.1))
            .map(|(u, t)| (u.as_str(), t.as_str()))
    }

    /// Accept `timestamp` from `mirror` on purpose although it is older than
    /// a mark of the list (`JPKG_ALLOW_INDEX_ROLLBACK=1`): every mark of
    /// `mirror` and of the mirrors in `group` that is newer is lowered to
    /// it, and `mirror` is recorded at it.  Marks of other URLs are kept.
    pub fn lower(&mut self, group: &[String], mirror: &str, timestamp: &str) {
        for url in group.iter().map(|u| mirror_key(u)) {
            if let Some(have) = self.marks.get_mut(&url) {
                if have.as_str() > timestamp {
                    *have = timestamp.to_owned();
                }
            }
        }
        self.set(mirror, timestamp);
    }

    /// Write the state to `dir/index-state`: a randomly named temporary
    /// file in `dir`, mode 0644, renamed into place.
    pub fn save(&self, dir: &Path) -> io::Result<()> {
        let file = StateFile {
            mirror: self
                .marks
                .iter()
                .map(|(url, timestamp)| MarkEntry { url: url.clone(), timestamp: timestamp.clone() })
                .collect(),
        };
        let body = toml::to_string(&file).map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;
        let text = format!(
            "# jpkg: newest signed INDEX accepted from each mirror.  jpkg refuses an\n\
             # INDEX older than any mark of the mirror list in use\n\
             # (JPKG_ALLOW_INDEX_ROLLBACK=1 overrides).\n\
             {body}"
        );
        let mut tmp = tempfile::Builder::new()
            .prefix(".index-state.")
            .suffix(".tmp")
            .tempfile_in(dir)?;
        tmp.write_all(text.as_bytes())?;
        tmp.as_file().set_permissions(fs::Permissions::from_mode(0o644))?;
        tmp.as_file().sync_all()?;
        tmp.persist(dir.join(STATE_FILE)).map_err(|e| e.error)?;
        Ok(())
    }
}

/// Move an unparsable state file out of the way (best effort) so that the
/// next save starts clean and the damaged file can still be inspected.
pub fn set_aside_corrupt(dir: &Path) -> Option<PathBuf> {
    let to = dir.join(CORRUPT_FILE);
    fs::rename(dir.join(STATE_FILE), &to).ok().map(|()| to)
}

/// Exclusive lock on the state of one root, held until dropped.
pub struct StateLock {
    _flock: Flock<File>,
}

/// Take the lock, waiting for another jpkg that holds it (it is held only
/// while one INDEX is compared, cached and recorded).  Creates `dir`.
pub fn lock(dir: &Path) -> io::Result<StateLock> {
    fs::create_dir_all(dir)?;
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o644)
        .open(dir.join(LOCK_FILE))?;
    match Flock::lock(file, FlockArg::LockExclusive) {
        Ok(flock) => Ok(StateLock { _flock: flock }),
        Err((_file, errno)) => Err(io::Error::from_raw_os_error(errno as i32)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn timestamps_parse_only_in_the_exact_form() {
        assert_eq!(parse_timestamp("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_timestamp("2000-03-01T00:00:00Z"), Some(951_868_800));
        assert_eq!(parse_timestamp("2026-10-21T20:41:15Z"), Some(1_792_615_275));
        assert_eq!(parse_timestamp("2024-02-29T23:59:59Z"), Some(1_709_251_199));
        for bad in [
            "",
            "2026-10-21",
            "2026-10-21T20:41:15",
            "2026-10-21T20:41:15+00:00",
            "2026-10-21 20:41:15Z",
            "2026-10-21t20:41:15z",
            "2026-13-01T00:00:00Z",
            "2026-02-29T00:00:00Z",
            "2026-00-10T00:00:00Z",
            "2026-01-00T00:00:00Z",
            "2026-01-01T24:00:00Z",
            "2026-01-01T00:60:00Z",
            "1969-12-31T23:59:59Z",
            "9999-99-99T99:99:99Z",
            "+026-10-21T20:41:15Z",
            "2026-10-21T20:41:15Z ",
            "2026-1-21T020:41:15Z",
        ] {
            assert_eq!(parse_timestamp(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn valid_timestamps_order_as_strings() {
        let ordered = [
            "2026-01-01T00:00:00Z",
            "2026-01-01T00:00:01Z",
            "2026-01-02T00:00:00Z",
            "2026-10-21T20:41:15Z",
            "2026-10-21T20:42:06Z",
            "2027-01-01T00:00:00Z",
        ];
        for w in ordered.windows(2) {
            assert!(w[0] < w[1]);
            assert!(parse_timestamp(w[0]).unwrap() < parse_timestamp(w[1]).unwrap());
        }
    }

    #[test]
    fn judge_accepts_newer_and_equal_and_refuses_older() {
        let t1 = "2026-01-01T00:00:00Z";
        let t2 = "2026-12-01T00:00:00Z";
        let m = "https://m.example/p";
        let mut s = IndexState::default();
        assert_eq!(judge(&s, &[], m, t1), Verdict::Advance);
        s.set(m, t1);
        assert_eq!(judge(&s, &[], m, t2), Verdict::Advance);
        s.set(m, t2);
        assert_eq!(judge(&s, &[], m, t2), Verdict::Same);
        assert_eq!(judge(&s, &[], m, t1), Verdict::Rollback { seen: t2.to_owned(), from: m.to_owned() });
    }

    #[test]
    fn judge_compares_every_mirror_of_the_list_and_nothing_else() {
        let (old, mid, new) = ("2026-01-01T00:00:00Z", "2026-06-01T00:00:00Z", "2026-12-01T00:00:00Z");
        let (a, b, tag) = ("https://a.example/p", "https://b.example/p", "https://a.example/v1.2.5");
        let list = vec![a.to_owned(), b.to_owned()];
        let mut s = IndexState::default();
        s.set(a, mid);
        s.set(tag, new);
        // B has no mark of its own, but A (same list) has accepted a newer one.
        assert_eq!(judge(&s, &list, b, old), Verdict::Rollback { seen: mid.to_owned(), from: a.to_owned() });
        // Equal to the newest mark of the list: accepted and recorded for B.
        assert_eq!(judge(&s, &list, b, mid), Verdict::Advance);
        // The tag is not in the list: its newer mark plays no part.
        assert_eq!(judge(&s, &list, a, mid), Verdict::Same);
        // A list of one (a JPKG_MIRROR pin) compares with its own mark only.
        assert_eq!(judge(&s, &[tag.to_owned()], tag, mid), Verdict::Rollback { seen: new.to_owned(), from: tag.to_owned() });
        assert_eq!(judge(&s, &[b.to_owned()], b, old), Verdict::Advance);
        // A trailing slash names the same mirror.
        assert_eq!(judge(&s, &[format!("{a}/")], b, old), Verdict::Rollback { seen: mid.to_owned(), from: a.to_owned() });
    }

    #[test]
    fn lowering_touches_only_the_list_in_use() {
        let (old, new) = ("2026-01-01T00:00:00Z", "2026-12-01T00:00:00Z");
        let (a, b, tag) = ("https://a.example/p", "https://b.example/p", "https://a.example/v1.2.5");
        let list = vec![a.to_owned(), b.to_owned()];
        let mut s = IndexState::default();
        s.set(a, new);
        s.set(tag, new);
        s.lower(&list, b, old);
        assert_eq!(s.mark(a), Some(old));
        assert_eq!(s.mark(b), Some(old));
        assert_eq!(s.mark(tag), Some(new), "a URL outside the list keeps its mark");
        // The same INDEX is now accepted without the override.
        assert_eq!(judge(&s, &list, b, old), Verdict::Same);
        assert_eq!(judge(&s, &list, a, old), Verdict::Same);
    }

    #[test]
    fn state_round_trips_and_keys_ignore_a_trailing_slash() {
        let dir = tempdir().unwrap();
        let (empty, how) = IndexState::load(dir.path());
        assert_eq!(how, Loaded::Missing);
        assert_eq!(empty.mark("https://m.example/p"), None);

        let mut s = IndexState::default();
        s.set("https://m.example/p/", "2026-10-21T20:41:15Z");
        s.set("https://m.example/tag", "2026-10-21T20:42:06Z");
        s.save(dir.path()).unwrap();
        let mode = fs::metadata(dir.path().join(STATE_FILE)).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o644);

        let (back, how) = IndexState::load(dir.path());
        assert_eq!(how, Loaded::Ok);
        assert_eq!(back, s);
        assert_eq!(back.mark("https://m.example/p"), Some("2026-10-21T20:41:15Z"));
        assert_eq!(back.mark(" https://m.example/p// "), Some("2026-10-21T20:41:15Z"));
        assert_eq!(back.mark("https://m.example/other"), None);
        assert_eq!(
            back.newest_of(&["https://m.example/tag".to_owned()], "https://m.example/p"),
            Some(("https://m.example/tag", "2026-10-21T20:42:06Z"))
        );
        assert_eq!(back.newest_of(&[], "https://m.example/p"), Some(("https://m.example/p", "2026-10-21T20:41:15Z")));
        assert_eq!(IndexState::default().newest_of(&[], "x"), None);
        // No temporary file is left next to the state.
        let names: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec![STATE_FILE.to_owned()]);
    }

    #[test]
    fn corrupt_state_loads_empty_and_can_be_set_aside() {
        let dir = tempdir().unwrap();
        for garbage in [
            &b"\x00\xff\xfe not toml"[..],
            b"[[mirror]]\nurl = 3\n",
            b"[[mirror]]\nurl = \"https://m\"\ntimestamp = \"tomorrow\"\n",
            b"[[mirror]]\nurl = \"https://m\"\ntimestamp = \"9999-99-99T99:99:99Z\"\n",
        ] {
            fs::write(dir.path().join(STATE_FILE), garbage).unwrap();
            let (s, how) = IndexState::load(dir.path());
            assert!(matches!(how, Loaded::Corrupt(_)), "{how:?}");
            assert_eq!(s, IndexState::default());
        }
        let moved = set_aside_corrupt(dir.path()).expect("moved");
        assert_eq!(moved, dir.path().join(CORRUPT_FILE));
        assert!(!dir.path().join(STATE_FILE).exists());
        assert_eq!(IndexState::load(dir.path()).1, Loaded::Missing);
        // A directory where the file should be: unreadable, still no panic.
        fs::create_dir(dir.path().join(STATE_FILE)).unwrap();
        assert!(matches!(IndexState::load(dir.path()).1, Loaded::Corrupt(_)));
    }

    #[test]
    fn duplicate_urls_keep_the_newest_mark() {
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join(STATE_FILE),
            "[[mirror]]\nurl = \"https://m/\"\ntimestamp = \"2026-05-01T00:00:00Z\"\n\
             [[mirror]]\nurl = \"https://m\"\ntimestamp = \"2026-03-01T00:00:00Z\"\n",
        )
        .unwrap();
        let (s, how) = IndexState::load(dir.path());
        assert_eq!(how, Loaded::Ok);
        assert_eq!(s.mark("https://m"), Some("2026-05-01T00:00:00Z"));
    }

    #[test]
    fn age_is_counted_in_whole_days_and_can_be_negative() {
        let now = parse_timestamp("2026-12-18T12:00:00Z").unwrap();
        assert_eq!(age_days("2026-10-21T20:41:15Z", now), Some(57));
        assert_eq!(age_days("2026-12-18T12:00:00Z", now), Some(0));
        assert_eq!(age_days("2026-12-19T12:00:01Z", now), Some(-2));
        assert_eq!(age_days("garbage", now), None);
    }

    #[test]
    fn lock_serialises_writers() {
        // Eight threads each raise the mark of their own mirror and of a
        // shared one under the lock; no update may be lost.
        let dir = tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let mut handles = Vec::new();
        for i in 0..8u32 {
            let path = path.clone();
            handles.push(std::thread::spawn(move || {
                for round in 0..5u32 {
                    let _guard = lock(&path).unwrap();
                    let (mut s, how) = IndexState::load(&path);
                    assert!(!matches!(how, Loaded::Corrupt(_)), "{how:?}");
                    let ts = format!("2026-01-{:02}T00:00:{:02}Z", i + 1, round);
                    s.set(&format!("https://mirror-{i}.example"), &ts);
                    let shared = format!("2026-02-{:02}T00:00:{:02}Z", i + 1, round);
                    if judge(&s, &[], "https://shared.example", &shared) == Verdict::Advance {
                        s.set("https://shared.example", &shared);
                    }
                    s.save(&path).unwrap();
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let (s, how) = IndexState::load(&path);
        assert_eq!(how, Loaded::Ok);
        for i in 0..8u32 {
            assert_eq!(
                s.mark(&format!("https://mirror-{i}.example")),
                Some(format!("2026-01-{:02}T00:00:04Z", i + 1).as_str())
            );
        }
        assert_eq!(s.mark("https://shared.example"), Some("2026-02-08T00:00:04Z"));
    }
}
