//! Small audited Win32 helpers shared by the Windows backend modules.

#![allow(unsafe_code)]

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{FromRawHandle, OwnedHandle};

use windows_sys::Win32::Foundation::{GetLastError, HANDLE, INVALID_HANDLE_VALUE};

use crate::SandboxError;

/// UTF-16 without a terminator.
pub(crate) fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().collect()
}

/// UTF-16 with a NUL terminator; refuses inner NULs.
pub(crate) fn wide_z(s: &OsStr) -> Result<Vec<u16>, SandboxError> {
    let mut v = wide(s);
    if v.contains(&0) {
        return Err(SandboxError::Refused("path_nul"));
    }
    v.push(0);
    Ok(v)
}

/// The calling thread's last Win32 error as a [`SandboxError::Os`].
pub(crate) fn last_error(op: &'static str) -> SandboxError {
    // SAFETY: reads thread-local state only.
    let code = unsafe { GetLastError() };
    SandboxError::Os { op, code }
}

/// Takes ownership of a handle a Win32 call just returned. `None` for NULL and
/// `INVALID_HANDLE_VALUE`.
pub(crate) fn own(h: HANDLE) -> Option<OwnedHandle> {
    if h.is_null() || h == INVALID_HANDLE_VALUE {
        return None;
    }
    // SAFETY: the caller passes a handle it just received and owns exclusively.
    Some(unsafe { OwnedHandle::from_raw_handle(h) })
}

/// A buffer for variable-length Win32 structures, 8-byte aligned.
#[derive(Debug)]
pub(crate) struct AlignedBuf(Vec<u64>);

impl AlignedBuf {
    pub(crate) fn new(bytes: usize) -> Self {
        AlignedBuf(vec![0u64; bytes.div_ceil(8).max(1)])
    }

    pub(crate) fn as_mut_ptr(&mut self) -> *mut core::ffi::c_void {
        self.0.as_mut_ptr().cast()
    }

    pub(crate) fn as_ptr(&self) -> *const core::ffi::c_void {
        self.0.as_ptr().cast()
    }

    pub(crate) fn len_bytes(&self) -> usize {
        self.0.len() * 8
    }
}
