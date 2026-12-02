//! Audited Win32 shim: a path's 8.3 short form (`C:\PROGRA~1\…`), so a separate Antigravity
//! account's `BROWSER` can name this program without a space
//! (`tamma_providers::drivers::antigravity_login::pick_browser_path`).
//!
//! One of the two modules in `tammad` that use `unsafe` (with `ipc::win_peer`): every other
//! module inherits `#![deny(unsafe_code)]` from the crate root.

#![allow(unsafe_code)]

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;

/// The 8.3 short form of an existing `path`. With short names off on its volume, Windows gives
/// the long path back unchanged; `None` when the call fails.
pub fn short_path(path: &Path) -> Option<PathBuf> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    if wide[..wide.len() - 1].contains(&0) {
        return None;
    }
    // SAFETY: `wide` is a NUL-terminated UTF-16 string that outlives the call; a null output
    // buffer with a size of 0 only asks for the size needed (in u16s, with the NUL).
    let needed = unsafe { GetShortPathNameW(wide.as_ptr(), std::ptr::null_mut(), 0) };
    if needed == 0 || needed > 32_768 {
        return None;
    }
    let mut buf = vec![0u16; needed as usize];
    // SAFETY: `buf` holds `needed` u16s and `needed` is passed as its size; Windows writes at
    // most that many, NUL included, and returns the length written without the NUL.
    let written = unsafe { GetShortPathNameW(wide.as_ptr(), buf.as_mut_ptr(), needed) };
    if written == 0 || written >= needed {
        return None;
    }
    buf.truncate(written as usize);
    Some(PathBuf::from(OsString::from_wide(&buf)))
}
