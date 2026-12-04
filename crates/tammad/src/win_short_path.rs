//! Audited Win32 shim: a path's 8.3 short form (`C:\PROGRA~1\…`), so a separate Antigravity
//! account's `BROWSER` can name this program without a space
//! (`tamma_providers::drivers::antigravity_login::pick_browser_path`); and a path's long form,
//! so the tool lookup checks `FNM_MU~1` as `fnm_multishells`
//! (`tamma_core::tool_path::install_long_path_expander`).
//!
//! One of the two modules in `tammad` that use `unsafe` (with `ipc::win_peer`): every other
//! module inherits `#![deny(unsafe_code)]` from the crate root.

#![allow(unsafe_code)]

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use windows_sys::Win32::Storage::FileSystem::{GetLongPathNameW, GetShortPathNameW};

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

/// An existing `path` with each short (8.3) name expanded to its long name; `None` when the
/// call fails (the path is gone, or can't be read).
pub fn long_path(path: &Path) -> Option<PathBuf> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    if wide[..wide.len() - 1].contains(&0) {
        return None;
    }
    // SAFETY: as in `short_path`: a NUL-terminated input, and a size query with no buffer.
    let needed = unsafe { GetLongPathNameW(wide.as_ptr(), std::ptr::null_mut(), 0) };
    if needed == 0 || needed > 32_768 {
        return None;
    }
    let mut buf = vec![0u16; needed as usize];
    // SAFETY: `buf` holds `needed` u16s and `needed` is passed as its size; Windows writes at
    // most that many, NUL included, and returns the length written without the NUL.
    let written = unsafe { GetLongPathNameW(wide.as_ptr(), buf.as_mut_ptr(), needed) };
    if written == 0 || written >= needed {
        return None;
    }
    buf.truncate(written as usize);
    Some(PathBuf::from(OsString::from_wide(&buf)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_name_expands_to_the_long_one() {
        let tmp = tempfile::tempdir().unwrap();
        let long = tmp.path().join("fnm_multishells");
        std::fs::create_dir_all(&long).unwrap();
        let expanded = long_path(&long).unwrap();
        assert!(expanded.ends_with("fnm_multishells"));
        // Short names may be off on the test machine's volume; when on, they expand back.
        if let Some(short) = short_path(&long).filter(|s| s != &long) {
            assert!(long_path(&short).unwrap().ends_with("fnm_multishells"));
        }
        assert_eq!(long_path(&tmp.path().join("gone")), None);
    }
}
