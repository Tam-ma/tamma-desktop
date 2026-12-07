//! Audited Win32 shim: keeps this process's standard handles out of programs it starts that
//! didn't ask for them.
//!
//! Windows hands a new process every handle the parent marked inheritable, whatever its own
//! stdio is. A `tamma` command whose output is a pipe (`$s = tamma status --json`, a script, a
//! test) and that starts the daemon would give the daemon that pipe too, and the reader would
//! wait for the daemon to exit before it saw the end of the output.

#![allow(unsafe_code)]

use std::os::windows::io::AsRawHandle;

use windows_sys::Win32::Foundation::{SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT};

/// Clears the inherit flag on this process's stdin, stdout and stderr. A child whose `Stdio`
/// says `inherit` still gets them: the standard library duplicates them for that child. Only
/// implicit inheritance stops.
pub fn stop_implicit_inheritance() {
    let handles = [
        std::io::stdin().as_raw_handle(),
        std::io::stdout().as_raw_handle(),
        std::io::stderr().as_raw_handle(),
    ];
    for handle in handles {
        if handle.is_null() {
            continue;
        }
        // SAFETY: `handle` is one of this process's standard handles, which stay open for the
        // life of the process. SetHandleInformation only changes the handle's flags, and on a
        // handle that isn't a kernel object (a detached console) it fails without effect.
        unsafe { SetHandleInformation(handle as HANDLE, HANDLE_FLAG_INHERIT, 0) };
    }
}
