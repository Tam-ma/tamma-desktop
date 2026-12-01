//! Audited Win32 peer-PID and process-ancestry shim for Named Pipe connections.
//!
//! This is the only module in `tammad` that uses `unsafe`: every other module inherits
//! `#![deny(unsafe_code)]` from the crate root.

#![allow(unsafe_code)]

use std::collections::HashMap;
use std::os::windows::io::AsRawHandle;

use tokio::net::windows::named_pipe::NamedPipeServer;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Pipes::GetNamedPipeClientProcessId;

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
    let ok = unsafe { GetNamedPipeClientProcessId(pipe.as_raw_handle() as HANDLE, &mut pid) };
    (ok != 0 && pid != 0).then_some(pid)
}

/// Snapshots the Windows process table as `pid -> parent_pid`.
pub(crate) fn process_parents() -> Option<HashMap<u32, u32>> {
    // SAFETY: `CreateToolhelp32Snapshot` with `TH32CS_SNAPPROCESS` takes no pointers and returns
    // either a valid snapshot handle or `INVALID_HANDLE_VALUE`.
    let snap = OwnedHandle::from_raw(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) })?;
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..PROCESSENTRY32W::default()
    };
    let mut parents = HashMap::new();
    // SAFETY: `snap.raw()` is a live toolhelp snapshot handle and `entry.dwSize` is initialized
    // to `size_of::<PROCESSENTRY32W>()`.
    let mut ok = unsafe { Process32FirstW(snap.raw(), &mut entry) };
    while ok != 0 {
        parents.insert(entry.th32ProcessID, entry.th32ParentProcessID);
        // SAFETY: same live snapshot handle and valid initialized `PROCESSENTRY32W`.
        ok = unsafe { Process32NextW(snap.raw(), &mut entry) };
    }
    Some(parents)
}
