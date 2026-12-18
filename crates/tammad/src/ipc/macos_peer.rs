//! Audited macOS `libproc` parent-PID lookup for peer ancestry checks.
//!
//! Uses Darwin's kernel-backed `proc_pidinfo(PROC_PIDTBSDINFO)` instead of spawning setuid
//! `/bin/ps`, so agent ancestry enforcement keeps working inside macOS Seatbelt (`sandbox-exec`)
//! and other `no_new_privs` environments where setuid execution fails with `EPERM`.
//!
//! One of the audited modules in `tammad` that call platform FFI; every other module inherits
//! `#![deny(unsafe_code)]` from the crate root.

#![allow(unsafe_code)]

use std::ffi::{c_int, c_void};
use std::mem::{size_of, MaybeUninit};

/// Returns the parent PID of `pid` from Darwin's `PROC_PIDTBSDINFO`, or `None` if `pid` is
/// invalid, has exited, or cannot be queried.
pub(crate) fn ppid(pid: u32) -> Option<u32> {
    let pid_i = i32::try_from(pid).ok()?;
    if pid_i <= 0 {
        return None;
    }
    let mut bsd = MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let bsd_sz = c_int::try_from(size_of::<libc::proc_bsdinfo>()).ok()?;
    // SAFETY: `bsd` is valid writable memory of size `bsd_sz` for `PROC_PIDTBSDINFO`.
    let ret = unsafe {
        libc::proc_pidinfo(
            pid_i,
            libc::PROC_PIDTBSDINFO,
            0,
            bsd.as_mut_ptr().cast::<c_void>(),
            bsd_sz,
        )
    };
    if ret < bsd_sz {
        return None;
    }
    // SAFETY: `proc_pidinfo` wrote a complete `proc_bsdinfo` struct (`ret >= bsd_sz`).
    let bsd = unsafe { bsd.assume_init() };
    Some(bsd.pbi_ppid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_process_ppid_matches_getppid() {
        // SAFETY: `getppid` is an always-safe POSIX syscall with no pointer arguments.
        let expected = u32::try_from(unsafe { libc::getppid() }).unwrap();
        assert_eq!(ppid(std::process::id()), Some(expected));
    }

    #[test]
    fn invalid_pids_return_none() {
        assert_eq!(ppid(0), None);
        assert_eq!(ppid(u32::MAX), None);
    }
}
