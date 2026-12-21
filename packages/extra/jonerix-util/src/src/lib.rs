//! jonerix-util — permissive (MIT) clean-room replacements for five
//! util-linux commands: lscpu, hwclock, ionice, nsenter and chsh.
//! Behaviour comes from the kernel UAPI headers, the /proc and /sys
//! pseudo-filesystems, the published man pages, and the observed output
//! of the real binaries on reference hosts. No upstream source code
//! consulted.
//!
//! This library holds what the binaries share and what can be tested
//! without a device: raw syscall wrappers, the option scanner, /proc and
//! /sys parsing, CPU topology, hardware-clock arithmetic, and passwd-file
//! locking. Keeping everything in one crate avoids a dependency graph
//! while still giving each binary its own entry point.

// Every unsafe *operation* inside an unsafe *fn* must be wrapped in its
// own `unsafe {}` block with its own SAFETY comment, preventing "unsafe
// creep" where an unsafe fn implicitly authorises all of its body.
#![deny(unsafe_op_in_unsafe_fn)]
#![allow(dead_code)]

pub mod clock;
pub mod opts;
pub mod proc;
pub mod pwfile;
pub mod sysfs;
pub mod syscall;
pub mod table;
pub mod topo;

use std::ffi::CString;
use std::io;
use std::os::unix::io::RawFd;

// ── ValidFd newtype -------------------------------------------------------

/// A file descriptor that is guaranteed to be non-negative (i.e. a real,
/// open fd as returned by a successful open(2) call).
///
/// Invariant: the inner `RawFd` is >= 0.
///
/// `ValidFd` is deliberately NOT `Copy`/`Clone` to discourage accidental
/// double-close.  Use [`ValidFd::as_raw`] to read the fd value.
#[derive(Debug)]
pub struct ValidFd(RawFd);

impl ValidFd {
    /// Wrap a raw fd.  Returns `None` if `fd < 0`.
    ///
    /// The caller must ensure `fd` is a valid, open file descriptor owned
    /// by the current process.  This function only checks the sign — it
    /// does not validate that the fd is actually open.
    pub fn new(fd: RawFd) -> Option<Self> {
        if fd < 0 { None } else { Some(Self(fd)) }
    }

    /// Return the underlying raw fd value (always >= 0).
    pub fn as_raw(&self) -> RawFd { self.0 }
}

impl Drop for ValidFd {
    fn drop(&mut self) {
        // SAFETY:
        //   - `self.0` is >= 0 by the invariant maintained by `ValidFd::new`.
        //   - This is the only place the fd is closed: `ValidFd` is not
        //     `Clone`/`Copy`, so there can be at most one owner.
        //   - We ignore the return value: EINTR on close(2) means the fd
        //     is already closed on Linux (unlike POSIX), so retrying would
        //     cause a use-after-close bug.
        unsafe { syscall::close(self.0); }
    }
}

// ── open_rdonly -----------------------------------------------------------

/// Thin wrapper around libc-free open(2): avoids pulling `libc` crate
/// by using the `nix`-free direct syscall path. Returns a `ValidFd` on
/// success or an `io::Error` on failure.
pub fn open_rdonly(path: &str) -> io::Result<ValidFd> {
    let c = CString::new(path)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"))?;

    // Flags: O_RDONLY (0x0) | O_CLOEXEC (0x80000).
    //   O_RDONLY = 0       — open for reading only, no write permission needed.
    //   O_CLOEXEC = 0x80000 — close fd on execve(2) to avoid leaking into
    //                          child processes.  Equivalent to FD_CLOEXEC via
    //                          fcntl(2) but set atomically at open time.
    //   mode = 0           — ignored for O_RDONLY opens (no file is created).
    //
    // SAFETY:
    //   - `c.as_ptr()` is a non-null, NUL-terminated pointer valid for the
    //     entire `unsafe` block; `CString` guarantees this.  The string is
    //     not dropped until after `open` returns because `c` is still in scope.
    //   - 0x80000 is O_CLOEXEC on Linux x86_64/aarch64 (from
    //     include/uapi/asm-generic/fcntl.h). The two constants combined
    //     form a valid `open(2)` flags argument.
    //   - mode=0 is safe: the kernel ignores `mode` when O_CREAT is absent.
    let fd = unsafe { syscall::open(c.as_ptr(), 0 | 0x80000, 0) };

    // Convert the signed fd or error code into the appropriate Result type.
    // `ValidFd::new` will always succeed here because we check fd >= 0 first,
    // but the Option->Result conversion makes that invariant explicit.
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(ValidFd::new(fd).expect("fd >= 0 just verified"))
    }
}

/// The text of an OS error without Rust's " (os error N)" suffix, for
/// messages in the style of the tools this crate replaces.
pub fn plain(e: &io::Error) -> String {
    let s = e.to_string();
    match s.rfind(" (os error ") {
        Some(i) if s.ends_with(')') => s[..i].to_string(),
        _ => s,
    }
}

/// [`plain`] text of the calling thread's last OS error (errno).
pub fn last_error() -> String {
    plain(&io::Error::last_os_error())
}

/// Small helper that strips trailing whitespace/newline from a string.
pub fn chomp(s: &str) -> &str {
    s.trim_end_matches(|c: char| c == '\n' || c == '\r' || c == ' ' || c == '\t')
}
