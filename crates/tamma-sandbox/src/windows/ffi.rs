//! Small audited Win32 helpers shared by the Windows backend modules.

#![allow(unsafe_code)]

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{FromRawHandle, OwnedHandle};

use windows_sys::Win32::Foundation::{GetLastError, HANDLE, INVALID_HANDLE_VALUE};

/// A failed Win32 call: a closed operation name and the OS error number. Never a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OsError {
    pub op: &'static str,
    pub code: u32,
}

impl OsError {
    pub(crate) fn new(op: &'static str) -> Self {
        OsError { op, code: 0 }
    }
}

impl From<std::io::Error> for OsError {
    fn from(e: std::io::Error) -> Self {
        OsError {
            op: "io",
            code: e.raw_os_error().map_or(0, |c| c as u32),
        }
    }
}

/// UTF-16 without a terminator.
pub(crate) fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().collect()
}

/// UTF-16 with a NUL terminator; refuses inner NULs.
pub(crate) fn wide_z(s: &OsStr) -> Result<Vec<u16>, OsError> {
    let mut v = wide(s);
    if v.contains(&0) {
        return Err(OsError::new("path_nul"));
    }
    v.push(0);
    Ok(v)
}

/// The calling thread's last Win32 error.
pub(crate) fn last_error(op: &'static str) -> OsError {
    // SAFETY: reads thread-local state only.
    let code = unsafe { GetLastError() };
    OsError { op, code }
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

/// `%SystemRoot%` from the OS (`GetSystemWindowsDirectoryW`), never from the environment.
pub(crate) fn windows_dir() -> Result<std::path::PathBuf, OsError> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
    let mut buf = vec![0u16; 1024];
    // SAFETY: the buffer holds `buf.len()` UTF-16 units.
    let len = unsafe { GetSystemWindowsDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if len == 0 || len >= buf.len() {
        return Err(last_error("windows_dir"));
    }
    Ok(std::ffi::OsString::from_wide(&buf[..len]).into())
}

/// A known folder of the current user from the shell (`SHGetKnownFolderPath`), never from the
/// environment.
pub(crate) fn known_folder(id: &windows_sys::core::GUID) -> Result<std::path::PathBuf, OsError> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::SHGetKnownFolderPath;
    let mut p: windows_sys::core::PWSTR = std::ptr::null_mut();
    // SAFETY: `p` receives a CoTaskMem string we free below, success or not.
    let hr = unsafe { SHGetKnownFolderPath(id, 0, std::ptr::null_mut(), &mut p) };
    let out = if hr >= 0 && !p.is_null() {
        // SAFETY: a NUL-terminated string from the shell.
        let len = (0..).take_while(|&i| unsafe { *p.add(i) } != 0).count();
        // SAFETY: `len` units before the terminator.
        let s = unsafe { std::slice::from_raw_parts(p, len) };
        Ok(std::ffi::OsString::from_wide(s).into())
    } else {
        Err(OsError {
            op: "known_folder",
            code: hr as u32,
        })
    };
    // SAFETY: freeing NULL is allowed.
    unsafe { CoTaskMemFree(p as *const core::ffi::c_void) };
    out
}

/// The path an open handle really refers to (`GetFinalPathNameByHandleW`, `\\?\C:\...` form).
pub(crate) fn final_path(h: HANDLE) -> Result<std::path::PathBuf, OsError> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFinalPathNameByHandleW, FILE_NAME_NORMALIZED, VOLUME_NAME_DOS,
    };
    let mut buf = vec![0u16; 1024];
    loop {
        // SAFETY: the buffer holds `buf.len()` UTF-16 units.
        let len = unsafe {
            GetFinalPathNameByHandleW(
                h,
                buf.as_mut_ptr(),
                buf.len() as u32,
                FILE_NAME_NORMALIZED | VOLUME_NAME_DOS,
            )
        } as usize;
        if len == 0 {
            return Err(last_error("final_path"));
        }
        if len < buf.len() {
            return Ok(std::ffi::OsString::from_wide(&buf[..len]).into());
        }
        if len > 65_536 {
            return Err(OsError::new("final_path_long"));
        }
        buf.resize(len + 1, 0);
    }
}

/// A held named mutex (`Local\...`), released and closed on drop.
#[derive(Debug)]
pub(crate) struct HeldMutex(OwnedHandle);

impl HeldMutex {
    /// Waits up to `timeout_ms` for the mutex. An abandoned mutex (its holder died) counts as
    /// held: the state it guards is safe to redo.
    pub(crate) fn acquire(name: &str, timeout_ms: u32) -> Result<Self, OsError> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::{WAIT_ABANDONED, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
        let name = wide_z(OsStr::new(name))?;
        // SAFETY: NUL-terminated name, default security, not initially owned.
        let h = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        let h = own(h).ok_or_else(|| last_error("create_mutex"))?;
        // SAFETY: a mutex handle we own.
        let waited = unsafe { WaitForSingleObject(h.as_raw_handle(), timeout_ms) };
        if waited != WAIT_OBJECT_0 && waited != WAIT_ABANDONED {
            return Err(OsError::new("mutex_timeout"));
        }
        Ok(HeldMutex(h))
    }
}

impl Drop for HeldMutex {
    fn drop(&mut self) {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::Threading::ReleaseMutex;
        // SAFETY: held by this thread since `acquire`.
        unsafe { ReleaseMutex(self.0.as_raw_handle()) };
    }
}
