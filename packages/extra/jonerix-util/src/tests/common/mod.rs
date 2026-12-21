//! Helpers shared by the integration tests that run the built binaries.
#![allow(dead_code)]

use std::process::{Command, Output, Stdio};

/// What a run of one of the binaries produced.
pub struct Run {
    pub code: Option<i32>,
    pub signal: Option<i32>,
    pub out: String,
    pub err: String,
}

impl Run {
    pub fn from(o: Output) -> Run {
        use std::os::unix::process::ExitStatusExt;
        Run {
            code: o.status.code(),
            signal: o.status.signal(),
            out: String::from_utf8_lossy(&o.stdout).into_owned(),
            err: String::from_utf8_lossy(&o.stderr).into_owned(),
        }
    }

    pub fn describe(&self) -> String {
        format!("code={:?} signal={:?}\nstdout: {}\nstderr: {}", self.code, self.signal, self.out, self.err)
    }
}

/// Run `exe` with `args`, stdin closed, a clean environment plus `env`.
pub fn run_env(exe: &str, args: &[&str], env: &[(&str, &str)]) -> Run {
    let mut c = Command::new(exe);
    c.args(args).stdin(Stdio::null()).env_clear().env("PATH", "/bin:/usr/bin:/sbin:/usr/sbin");
    for (k, v) in env {
        c.env(k, v);
    }
    Run::from(c.output().unwrap_or_else(|e| panic!("cannot run {}: {}", exe, e)))
}

pub fn run(exe: &str, args: &[&str]) -> Run {
    run_env(exe, args, &[])
}

/// True when the tests run as root.
pub fn is_root() -> bool {
    extern "C" {
        fn geteuid() -> u32;
    }
    // SAFETY: geteuid() has no arguments and cannot fail.
    unsafe { geteuid() == 0 }
}

/// A scratch directory under the system temporary directory, removed on drop.
pub struct Scratch(pub std::path::PathBuf);

impl Scratch {
    pub fn new(tag: &str) -> Scratch {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "jxutil-{}-{}-{}",
            tag,
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create scratch directory");
        Scratch(dir)
    }

    pub fn path(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().into_owned()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
