//! Command-line option scanner shared by every binary in the crate.
//!
//! It follows the conventions the manual pages of the replaced tools
//! describe (and that their users rely on):
//!
//!   - short options may be clustered (`-Fn`) and may carry their
//!     argument attached (`-c3`) or as the next word (`-c 3`);
//!   - long options take `--name=value` or, when the argument is
//!     required, `--name value`; a unique prefix of a long name is
//!     accepted;
//!   - an *optional* argument must be attached (`-n/run/netns/x`,
//!     `--net=/run/netns/x`); a following word is never consumed;
//!   - scanning stops at `--` or at the first word that is not an
//!     option, so a command line that follows is left untouched.
//!
//! Every malformed option is an error. Nothing is ever skipped: a tool
//! that silently ignores an option it does not understand ends up doing
//! something other than what was asked.

use std::fmt;

/// Whether an option takes an argument.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Arg {
    /// The option is a flag.
    None,
    /// The option needs an argument (attached or the next word).
    Required,
    /// The option may carry an attached argument.
    Optional,
}

/// One accepted option. `id` is what the scanner hands back; several
/// specs may share an id (aliases).
#[derive(Clone, Copy, Debug)]
pub struct Spec {
    pub id: u32,
    pub short: Option<char>,
    pub long: Option<&'static str>,
    pub arg: Arg,
}

/// Shorthand constructor used by the option tables of the binaries.
pub const fn spec(id: u32, short: Option<char>, long: Option<&'static str>, arg: Arg) -> Spec {
    Spec { id, short, long, arg }
}

/// A scanned option: its id, how the user spelled it (for messages) and
/// its argument, if any.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Found {
    pub id: u32,
    pub spelled: String,
    pub value: Option<String>,
}

/// Why scanning stopped with an error.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum OptError {
    UnknownLong(String),
    UnknownShort(char),
    Ambiguous(String, Vec<String>),
    MissingShort(char),
    MissingLong(String),
    UnexpectedValue(String),
}

impl fmt::Display for OptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OptError::UnknownLong(s) => write!(f, "unrecognized option '{}'", s),
            OptError::UnknownShort(c) => write!(f, "invalid option -- '{}'", c),
            OptError::Ambiguous(s, c) => {
                write!(f, "option '{}' is ambiguous; possibilities:", s)?;
                for name in c {
                    write!(f, " '--{}'", name)?;
                }
                Ok(())
            }
            OptError::MissingShort(c) => write!(f, "option requires an argument -- '{}'", c),
            OptError::MissingLong(s) => write!(f, "option '{}' requires an argument", s),
            OptError::UnexpectedValue(s) => write!(f, "option '{}' doesn't allow an argument", s),
        }
    }
}

/// The scanner. Call [`Scanner::next`] until it returns `Ok(None)`, then
/// take what is left with [`Scanner::rest`].
pub struct Scanner<'a> {
    args: &'a [String],
    specs: &'a [Spec],
    /// Index of the word being looked at.
    idx: usize,
    /// Byte offset inside a short-option cluster (0 = not inside one).
    sub: usize,
    /// Scanning ended at a `--` word.
    dashes: bool,
}

impl<'a> Scanner<'a> {
    pub fn new(args: &'a [String], specs: &'a [Spec]) -> Self {
        Scanner { args, specs, idx: 0, sub: 0, dashes: false }
    }

    /// True when scanning ended at `--`: everything in [`Scanner::rest`]
    /// is then an operand, whatever it looks like.
    pub fn ended_by_dashes(&self) -> bool {
        self.dashes
    }

    /// The words after the last option (the operands or the command).
    pub fn rest(&self) -> &'a [String] {
        &self.args[self.idx.min(self.args.len())..]
    }

    /// Scan the next option.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Result<Option<Found>, OptError> {
        if self.sub == 0 {
            let Some(word) = self.args.get(self.idx) else { return Ok(None) };
            if word == "--" {
                self.idx += 1;
                self.dashes = true;
                return Ok(None);
            }
            if let Some(body) = word.strip_prefix("--") {
                self.idx += 1;
                return self.long(body).map(Some);
            }
            if word.len() < 2 || !word.starts_with('-') {
                // An operand (a lone "-" is one too): stop here.
                return Ok(None);
            }
            self.sub = 1;
        }
        self.short().map(Some)
    }

    fn long(&mut self, body: &str) -> Result<Found, OptError> {
        let (name, value) = match body.split_once('=') {
            Some((n, v)) => (n, Some(v.to_string())),
            None => (body, None),
        };
        let spelled = format!("--{}", name);
        let spec = self.find_long(name, &spelled)?;
        let spelled = format!("--{}", spec.long.unwrap_or(name));
        let value = match (spec.arg, value) {
            (Arg::None, Some(_)) => return Err(OptError::UnexpectedValue(spelled)),
            (Arg::None, None) => None,
            (Arg::Optional, v) => v,
            (Arg::Required, Some(v)) => Some(v),
            (Arg::Required, None) => match self.args.get(self.idx) {
                Some(v) => {
                    self.idx += 1;
                    Some(v.clone())
                }
                None => return Err(OptError::MissingLong(spelled)),
            },
        };
        Ok(Found { id: spec.id, spelled, value })
    }

    fn find_long(&self, name: &str, spelled: &str) -> Result<Spec, OptError> {
        if name.is_empty() {
            return Err(OptError::UnknownLong(spelled.to_string()));
        }
        if let Some(s) = self.specs.iter().find(|s| s.long == Some(name)) {
            return Ok(*s);
        }
        let hits: Vec<&Spec> = self
            .specs
            .iter()
            .filter(|s| s.long.is_some_and(|l| l.starts_with(name)))
            .collect();
        match hits.len() {
            0 => Err(OptError::UnknownLong(spelled.to_string())),
            1 => Ok(*hits[0]),
            _ => {
                // Aliases of one option are not an ambiguity.
                let first = hits[0];
                if hits.iter().all(|s| s.id == first.id && s.arg == first.arg) {
                    return Ok(*first);
                }
                let names = hits.iter().filter_map(|s| s.long).map(str::to_string).collect();
                Err(OptError::Ambiguous(spelled.to_string(), names))
            }
        }
    }

    fn short(&mut self) -> Result<Found, OptError> {
        let word = &self.args[self.idx];
        let c = word[self.sub..].chars().next().expect("inside a cluster");
        let after = self.sub + c.len_utf8();
        let Some(spec) = self.specs.iter().find(|s| s.short == Some(c)).copied() else {
            return Err(OptError::UnknownShort(c));
        };
        let spelled = format!("-{}", c);
        let attached = &word[after..];
        let value = match spec.arg {
            Arg::None => {
                if attached.is_empty() {
                    self.idx += 1;
                    self.sub = 0;
                } else {
                    self.sub = after;
                }
                None
            }
            Arg::Optional => {
                self.idx += 1;
                self.sub = 0;
                if attached.is_empty() { None } else { Some(attached.to_string()) }
            }
            Arg::Required => {
                self.idx += 1;
                self.sub = 0;
                if !attached.is_empty() {
                    Some(attached.to_string())
                } else {
                    match self.args.get(self.idx) {
                        Some(v) => {
                            self.idx += 1;
                            Some(v.clone())
                        }
                        None => return Err(OptError::MissingShort(c)),
                    }
                }
            }
        };
        Ok(Found { id: spec.id, spelled, value })
    }
}

/// Print a usage error the way the replaced tools do and return the
/// exit status to use (1).
pub fn usage_error(prog: &str, msg: &dyn fmt::Display) -> u8 {
    eprintln!("{}: {}", prog, msg);
    eprintln!("Try '{} --help' for more information.", prog);
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPECS: &[Spec] = &[
        spec(1, Some('t'), Some("target"), Arg::Required),
        spec(2, Some('n'), Some("net"), Arg::Optional),
        spec(3, Some('F'), Some("no-fork"), Arg::None),
        spec(4, Some('c'), Some("class"), Arg::Required),
        spec(5, None, Some("classdata"), Arg::Required),
        spec(6, None, Some("time"), Arg::Optional),
    ];

    fn words(s: &[&str]) -> Vec<String> {
        s.iter().map(|w| w.to_string()).collect()
    }

    fn scan(s: &[&str]) -> (Vec<(u32, Option<String>)>, Result<(), OptError>, Vec<String>) {
        let args = words(s);
        let mut sc = Scanner::new(&args, SPECS);
        let mut got = Vec::new();
        let res = loop {
            match sc.next() {
                Ok(Some(f)) => got.push((f.id, f.value)),
                Ok(None) => break Ok(()),
                Err(e) => break Err(e),
            }
        };
        (got, res, sc.rest().to_vec())
    }

    #[test]
    fn attached_and_separate_required_arguments() {
        for form in [&["-c3", "true"][..], &["-c", "3", "true"], &["--class=3", "true"], &["--class", "3", "true"]] {
            let (got, res, rest) = scan(form);
            assert_eq!(res, Ok(()), "{:?}", form);
            assert_eq!(got, vec![(4, Some("3".to_string()))], "{:?}", form);
            assert_eq!(rest, words(&["true"]), "{:?}", form);
        }
    }

    #[test]
    fn optional_argument_must_be_attached() {
        let (got, _, rest) = scan(&["-n", "/proc/1/ns/net", "id"]);
        assert_eq!(got, vec![(2, None)]);
        assert_eq!(rest, words(&["/proc/1/ns/net", "id"]));
        let (got, _, rest) = scan(&["-n/proc/1/ns/net", "id"]);
        assert_eq!(got, vec![(2, Some("/proc/1/ns/net".to_string()))]);
        assert_eq!(rest, words(&["id"]));
        let (got, _, _) = scan(&["--net=/x"]);
        assert_eq!(got, vec![(2, Some("/x".to_string()))]);
        let (got, _, _) = scan(&["--net="]);
        assert_eq!(got, vec![(2, Some(String::new()))]);
        let (got, _, rest) = scan(&["--net", "/x"]);
        assert_eq!(got, vec![(2, None)]);
        assert_eq!(rest, words(&["/x"]));
    }

    #[test]
    fn clusters() {
        let (got, res, rest) = scan(&["-Fn", "-t1", "cmd", "-x"]);
        assert_eq!(res, Ok(()));
        assert_eq!(got, vec![(3, None), (2, None), (1, Some("1".to_string()))]);
        assert_eq!(rest, words(&["cmd", "-x"]));
        // The rest of a cluster after an optional-argument option is its argument.
        let (got, _, _) = scan(&["-nF"]);
        assert_eq!(got, vec![(2, Some("F".to_string()))]);
        let (got, _, _) = scan(&["-Ft", "7"]);
        assert_eq!(got, vec![(3, None), (1, Some("7".to_string()))]);
    }

    #[test]
    fn stops_at_double_dash_and_first_operand() {
        let (got, _, rest) = scan(&["-F", "--", "-n", "x"]);
        assert_eq!(got, vec![(3, None)]);
        assert_eq!(rest, words(&["-n", "x"]));
        let args = words(&["-F", "--", "-n"]);
        let mut sc = Scanner::new(&args, SPECS);
        while sc.next().unwrap().is_some() {}
        assert!(sc.ended_by_dashes());
        let args = words(&["-F", "cmd"]);
        let mut sc = Scanner::new(&args, SPECS);
        while sc.next().unwrap().is_some() {}
        assert!(!sc.ended_by_dashes());
        let (got, _, rest) = scan(&["cmd", "-F"]);
        assert!(got.is_empty());
        assert_eq!(rest, words(&["cmd", "-F"]));
        let (_, _, rest) = scan(&["-", "-F"]);
        assert_eq!(rest, words(&["-", "-F"]));
    }

    #[test]
    fn long_prefixes() {
        let (got, res, _) = scan(&["--tar", "5", "--no"]);
        assert_eq!(res, Ok(()));
        assert_eq!(got, vec![(1, Some("5".to_string())), (3, None)]);
        // An exact name wins over a longer one it is a prefix of.
        let (got, res, _) = scan(&["--class", "2"]);
        assert_eq!(res, Ok(()));
        assert_eq!(got, vec![(4, Some("2".to_string()))]);
        let (_, res, _) = scan(&["--cl", "2"]);
        assert_eq!(
            res,
            Err(OptError::Ambiguous("--cl".into(), vec!["class".into(), "classdata".into()]))
        );
        let (_, res, _) = scan(&["--t", "2"]);
        assert!(matches!(res, Err(OptError::Ambiguous(_, _))));
    }

    #[test]
    fn errors() {
        assert_eq!(scan(&["--bogus"]).1, Err(OptError::UnknownLong("--bogus".into())));
        assert_eq!(scan(&["-x"]).1, Err(OptError::UnknownShort('x')));
        assert_eq!(scan(&["-Fx"]).1, Err(OptError::UnknownShort('x')));
        assert_eq!(scan(&["-t"]).1, Err(OptError::MissingShort('t')));
        assert_eq!(scan(&["--target"]).1, Err(OptError::MissingLong("--target".into())));
        assert_eq!(scan(&["--no-fork=1"]).1, Err(OptError::UnexpectedValue("--no-fork".into())));
        assert_eq!(scan(&["--=x"]).1, Err(OptError::UnknownLong("--".into())));
    }

    #[test]
    fn messages_match_the_conventional_wording() {
        assert_eq!(OptError::UnknownLong("--bogus".into()).to_string(), "unrecognized option '--bogus'");
        assert_eq!(OptError::UnknownShort('x').to_string(), "invalid option -- 'x'");
        assert_eq!(OptError::MissingShort('t').to_string(), "option requires an argument -- 't'");
        assert_eq!(
            OptError::Ambiguous("--cl".into(), vec!["classdata".into(), "class".into()]).to_string(),
            "option '--cl' is ambiguous; possibilities: '--classdata' '--class'"
        );
    }
}
