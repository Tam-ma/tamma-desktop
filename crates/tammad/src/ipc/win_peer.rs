//! Audited Win32 peer-PID and process-ancestry shim for Named Pipe connections.
//!
//! One of the two modules in `tammad` that use `unsafe` (with `win_short_path`): every other
//! module inherits `#![deny(unsafe_code)]` from the crate root.

#![allow(unsafe_code)]

use std::collections::HashMap;
use std::os::windows::io::AsRawHandle;

use tokio::net::windows::named_pipe::NamedPipeServer;
use windows_sys::Win32::Foundation::{
    CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Pipes::GetNamedPipeClientProcessId;
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE,
};

use super::governance::SnapshotError;

const ERROR_NOT_ENOUGH_MEMORY: i32 = 8;
const ERROR_NO_MORE_FILES: i32 = 18;
const ERROR_BAD_LENGTH: i32 = 24;
const ERROR_INSUFFICIENT_BUFFER: i32 = 122;
const ERROR_PARTIAL_COPY: i32 = 299;

/// Classifies Win32 errors from Toolhelp32 snapshot/walk APIs.
///
/// `ERROR_BAD_LENGTH` is explicitly documented by Microsoft as retryable when the process table
/// changes during `CreateToolhelp32Snapshot`; the remaining codes are observed transient
/// conditions under heavy process churn.
fn is_transient_snapshot_error(code: Option<i32>) -> bool {
    matches!(
        code,
        Some(
            ERROR_BAD_LENGTH
                | ERROR_PARTIAL_COPY
                | ERROR_INSUFFICIENT_BUFFER
                | ERROR_NOT_ENOUGH_MEMORY
                | ERROR_NO_MORE_FILES
        )
    )
}

fn classify_os_error(code: Option<i32>) -> SnapshotError {
    if is_transient_snapshot_error(code) {
        SnapshotError::Transient(code)
    } else {
        SnapshotError::Permanent(code)
    }
}

fn classify_last_error() -> SnapshotError {
    classify_os_error(std::io::Error::last_os_error().raw_os_error())
}

struct OwnedHandle(HANDLE);

impl OwnedHandle {
    fn from_raw(handle: HANDLE) -> Option<Self> {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            None
        } else {
            Some(Self(handle))
        }
    }

    fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` was validated as non-null and non-INVALID_HANDLE_VALUE on construction
        // and is uniquely owned by this guard.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Returns the connecting client's OS process ID from kernel Named Pipe state.
pub(crate) fn client_pid(pipe: &NamedPipeServer) -> Option<u32> {
    let mut pid: u32 = 0;
    // SAFETY: `pipe` owns a valid, connected Named Pipe handle for the duration of this call,
    // and `&mut pid` is a valid writable pointer to a `u32`.
    let ok = unsafe { GetNamedPipeClientProcessId(pipe.as_raw_handle(), &mut pid) };
    (ok != 0 && pid != 0).then_some(pid)
}

/// Single attempt to snapshot the Windows process table as `pid -> parent_pid`.
///
/// Transient errors such as `ERROR_BAD_LENGTH` (documented by Microsoft as retryable when the
/// process table changes during snapshot creation) return [`SnapshotError::Transient`] so the
/// caller can retry a bounded number of times before failing closed.
pub(crate) fn try_process_parents() -> Result<HashMap<u32, u32>, SnapshotError> {
    // SAFETY: `CreateToolhelp32Snapshot` with `TH32CS_SNAPPROCESS` takes no pointers and returns
    // either a valid snapshot handle or `INVALID_HANDLE_VALUE`.
    let snap = OwnedHandle::from_raw(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) })
        .ok_or_else(classify_last_error)?;
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..PROCESSENTRY32W::default()
    };
    let mut parents = HashMap::new();
    // SAFETY: `snap.raw()` is a live toolhelp snapshot handle and `entry.dwSize` is initialized
    // to `size_of::<PROCESSENTRY32W>()`.
    let mut ok = unsafe { Process32FirstW(snap.raw(), &mut entry) };
    if ok == 0 {
        return Err(classify_last_error());
    }
    while ok != 0 {
        parents.insert(entry.th32ProcessID, entry.th32ParentProcessID);
        // SAFETY: same live snapshot handle and valid initialized `PROCESSENTRY32W`.
        ok = unsafe { Process32NextW(snap.raw(), &mut entry) };
    }
    let err = std::io::Error::last_os_error().raw_os_error();
    if err != Some(ERROR_NO_MORE_FILES) {
        return Err(classify_os_error(err));
    }
    Ok(parents)
}

/// Returns a live Windows process's creation timestamp (100ns ticks since 1601-01-01 UTC), if
/// readable. Used to detect recycled parent PIDs (a real parent cannot be created after its child).
pub(crate) fn process_creation_time(pid: u32) -> Option<u64> {
    if pid == 0 {
        return None;
    }
    // SAFETY: `OpenProcess` with `PROCESS_QUERY_LIMITED_INFORMATION` takes no pointers and
    // returns either a valid handle or NULL.
    let handle =
        OwnedHandle::from_raw(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) })?;
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut creation, mut exit, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: `handle.raw()` is a valid process handle and all four `FILETIME` pointers are
    // valid writable stack locals.
    let ok = unsafe {
        GetProcessTimes(
            handle.raw(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    if ok == 0 {
        return None;
    }
    Some((u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime))
}

/// A process held open by handle, so a recycled pid can never be mistaken for it: the handle
/// keeps the process object (and its pid) reserved until it is closed, and becomes signaled once
/// the process exits, however many other programs still hold handles to it.
pub(crate) struct ProcessWatch {
    handle: OwnedHandle,
    created: u64,
}

// SAFETY: a process handle is a kernel object reference; `WaitForSingleObject` and
// `CloseHandle` are safe to call on it from any thread.
unsafe impl Send for ProcessWatch {}
// SAFETY: as above; the only shared operation is a zero-timeout wait.
unsafe impl Sync for ProcessWatch {}

impl std::fmt::Debug for ProcessWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessWatch")
            .field("created", &self.created)
            .finish_non_exhaustive()
    }
}

impl ProcessWatch {
    /// Opens `pid` for waiting and reads its creation time through the same handle.
    pub(crate) fn open(pid: u32) -> Option<Self> {
        if pid == 0 {
            return None;
        }
        // SAFETY: `OpenProcess` takes no pointers and returns either a valid handle or NULL.
        let handle = OwnedHandle::from_raw(unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                pid,
            )
        })?;
        let zero = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut creation, mut exit, mut kernel, mut user) = (zero, zero, zero, zero);
        // SAFETY: `handle.raw()` is a valid process handle and all four `FILETIME` pointers are
        // valid writable stack locals.
        let ok = unsafe {
            GetProcessTimes(
                handle.raw(),
                &mut creation,
                &mut exit,
                &mut kernel,
                &mut user,
            )
        };
        if ok == 0 {
            return None;
        }
        let created =
            (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime);
        Some(ProcessWatch { handle, created })
    }

    /// The process's creation time (100ns ticks since 1601-01-01 UTC).
    pub(crate) fn created(&self) -> u64 {
        self.created
    }

    /// Whether the process is still running (its handle is not signaled).
    pub(crate) fn running(&self) -> bool {
        // SAFETY: `self.handle` is a valid process handle opened with `SYNCHRONIZE`; a zero
        // timeout only polls its state.
        unsafe { WaitForSingleObject(self.handle.raw(), 0) == WAIT_TIMEOUT }
    }
}

#[cfg(test)]
#[path = "tests/windows_process_watch.rs"]
mod tests;
