//! Audited macOS `TMPDIR` sanitization for `tammad`.
//!
//! When Tamma Desktop (an app bundle without macOS TCC Removable Volumes or folder grants) is
//! launched with `TMPDIR` pointing into a TCC-protected path (for example `/Volumes/...`,
//! `/Network/...`, `~/Desktop`, `~/Documents`, `~/Downloads`, or `~/Library/CloudStorage`),
//! macOS attributes `tammad`'s filesystem syscalls to the app bundle and `sandboxd` blocks
//! indefinitely inside `tcc_send_request_authorization() IPC` on the first `tempfile::tempdir()`
//! or `std::env::temp_dir()` write.
//!
//! At startup (while single-threaded), `tammad` checks `TMPDIR` purely lexically — never calling
//! `stat`/`canonicalize` on the suspect path — and replaces a TCC-protected `TMPDIR` with
//! Darwin's local boot-volume per-user temporary directory (`confstr(_CS_DARWIN_USER_TEMP_DIR)`),
//! falling back to `/tmp`.
//!
//! One of the audited modules in `tammad` that call platform FFI; every other module inherits
//! `#![deny(unsafe_code)]` from the crate root.

#![allow(unsafe_code)]

use std::ffi::{c_char, OsStr, OsString};
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use tamma_core::paths::{
    is_macos_tcc_protected_tmpdir, keep_tmpdir_enabled, parse_tmpdir_replacement_source,
    KEEP_TMPDIR_ENV, TMPDIR_REPLACED_SOURCE_ENV,
};

/// Maximum buffer size accepted from `confstr(_CS_DARWIN_USER_TEMP_DIR)`.
const MAX_CONFSTR_BYTES: usize = 4096;

/// Queries Darwin's per-user boot-volume temporary directory via
/// `confstr(_CS_DARWIN_USER_TEMP_DIR)` (typically `/var/folders/<xx>/<id>/T/`).
pub fn darwin_user_temp_dir() -> Option<PathBuf> {
    // SAFETY: `confstr` with a null pointer and length 0 queries the required buffer size.
    let needed = unsafe { libc::confstr(libc::_CS_DARWIN_USER_TEMP_DIR, std::ptr::null_mut(), 0) };
    if needed <= 1 || needed > MAX_CONFSTR_BYTES {
        return None;
    }
    let mut buf = vec![0u8; needed];
    // SAFETY: `buf` is valid writable memory of length `buf.len()` bytes.
    let written = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            buf.as_mut_ptr().cast::<c_char>(),
            buf.len(),
        )
    };
    if written <= 1 || written > buf.len() {
        return None;
    }
    let end = buf[..written]
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(written);
    if end == 0 {
        return None;
    }
    buf.truncate(end);
    let path = PathBuf::from(OsString::from_vec(buf));
    path.is_absolute().then_some(path)
}

/// Returns a safe local macOS temp directory (`(source, path)`) when `current` is set to a
/// macOS TCC-protected location and `keep_tmpdir` (`TAMMA_KEEP_TMPDIR`) is not enabled, or `None`
/// when `current` should be left untouched.
pub fn replacement_tmpdir(
    current: Option<&OsStr>,
    home: Option<&Path>,
    keep_tmpdir: Option<&OsStr>,
) -> Option<(&'static str, PathBuf)> {
    if keep_tmpdir_enabled(keep_tmpdir) {
        return None;
    }
    let raw = current.filter(|v| !v.is_empty())?;
    if !is_macos_tcc_protected_tmpdir(Path::new(raw), home) {
        return None;
    }
    if let Some(dir) = darwin_user_temp_dir().filter(|p| !is_macos_tcc_protected_tmpdir(p, home)) {
        return Some(("darwin_user_temp_dir", dir));
    }
    Some(("system_tmp", PathBuf::from("/tmp")))
}

/// Who performed a macOS `TMPDIR` replacement and which local fallback was chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TmpdirReplacement {
    pub replaced_by: &'static str,
    pub source: &'static str,
}

/// Replaces this process's `TMPDIR` when it points into a macOS TCC-protected location, unless
/// `TAMMA_KEEP_TMPDIR=1` is set. Also consumes any closed replacement-source notice passed from
/// Tamma Desktop via [`TMPDIR_REPLACED_SOURCE_ENV`] so Finder/Dock launches still record the swap
/// in `tammad.jsonl`. Must be called once from `main` / daemon entry while the process is still
/// single-threaded.
pub fn sanitize_process_tmpdir() -> Option<TmpdirReplacement> {
    let desktop_notice =
        parse_tmpdir_replacement_source(std::env::var_os(TMPDIR_REPLACED_SOURCE_ENV).as_deref());
    std::env::remove_var(TMPDIR_REPLACED_SOURCE_ENV);

    let current = std::env::var_os("TMPDIR");
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let keep = std::env::var_os(KEEP_TMPDIR_ENV);
    if let Some((source, replacement)) =
        replacement_tmpdir(current.as_deref(), home.as_deref(), keep.as_deref())
    {
        std::env::set_var("TMPDIR", &replacement);
        return Some(TmpdirReplacement {
            replaced_by: "daemon",
            source,
        });
    }
    desktop_notice.map(|source| TmpdirReplacement {
        replaced_by: "desktop",
        source,
    })
}

/// Logs the `TMPDIR` replacement after daemon logging is initialized (without logging any personal
/// path).
pub fn log_replacement(replacement: TmpdirReplacement) {
    tracing::info!(
        replaced_by = replacement.replaced_by,
        source = replacement.source,
        opt_out = KEEP_TMPDIR_ENV,
        "replaced TCC-protected TMPDIR with local macOS user temp directory"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn darwin_user_temp_dir_returns_local_non_tcc_directory() {
        let dir = darwin_user_temp_dir().expect("DARWIN_USER_TEMP_DIR on macOS");
        assert!(dir.is_absolute(), "expected absolute path, got {dir:?}");
        assert!(dir.is_dir(), "expected existing directory, got {dir:?}");
        assert!(
            !is_macos_tcc_protected_tmpdir(&dir, None),
            "DARWIN_USER_TEMP_DIR must not be classified as TCC-protected: {dir:?}"
        );
    }

    #[test]
    fn replaces_removable_volume_tmpdir_without_touching_it() {
        let (source, replacement) = replacement_tmpdir(
            Some(OsStr::new("/Volumes/Big/tmp-exact-numbers")),
            Some(Path::new("/home/example")),
            None,
        )
        .expect("removable volume TMPDIR must be replaced");
        assert_eq!(source, "darwin_user_temp_dir");
        assert!(replacement.is_absolute());
        assert!(!is_macos_tcc_protected_tmpdir(
            &replacement,
            Some(Path::new("/home/example"))
        ));
    }

    #[test]
    fn respects_keep_tmpdir_opt_out() {
        assert_eq!(
            replacement_tmpdir(
                Some(OsStr::new("/Volumes/Big/tmp-exact-numbers")),
                Some(Path::new("/home/example")),
                Some(OsStr::new("1")),
            ),
            None
        );
        assert!(replacement_tmpdir(
            Some(OsStr::new("/Volumes/Big/tmp-exact-numbers")),
            Some(Path::new("/home/example")),
            Some(OsStr::new("0")),
        )
        .is_some());
    }

    #[test]
    fn keeps_non_tcc_tmpdir_unchanged() {
        assert_eq!(
            replacement_tmpdir(
                Some(OsStr::new("/var/folders/5q/abc/T/")),
                Some(Path::new("/home/example")),
                None,
            ),
            None
        );
        assert_eq!(
            replacement_tmpdir(
                Some(OsStr::new("/tmp/tamma-test")),
                Some(Path::new("/home/example")),
                None,
            ),
            None
        );
        assert_eq!(
            replacement_tmpdir(None, Some(Path::new("/home/example")), None),
            None
        );
    }
}
