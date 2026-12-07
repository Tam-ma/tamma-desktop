//! Whether this process's Windows token is elevated (`GetTokenInformation(TokenElevation)`), for
//! [`crate::cli_install::running_elevated`]. The token is read directly: no helper program that
//! could be missing or blocked. The only Win32 FFI in this crate besides `run_ports`.
#![allow(unsafe_code)]

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// Whether this process's token is elevated; an error when the token can't be read.
pub(crate) fn token_elevated() -> std::io::Result<bool> {
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: `GetCurrentProcess` returns a pseudo-handle that needs no closing, and `token` is
    // a valid place for the opened handle.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut written = 0u32;
    // SAFETY: `token` was opened with TOKEN_QUERY above; the buffer is a `TOKEN_ELEVATION` of
    // the size passed, and `written` is a valid `u32`.
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            (&raw mut elevation).cast(),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut written,
        )
    };
    let read_error = (ok == 0).then(std::io::Error::last_os_error);
    // SAFETY: `token` is a handle this function opened and closes exactly once.
    unsafe { CloseHandle(token) };
    match read_error {
        Some(e) => Err(e),
        None => Ok(elevation.TokenIsElevated != 0),
    }
}
