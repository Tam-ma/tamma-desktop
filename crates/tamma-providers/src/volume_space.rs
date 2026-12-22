//! A volume's free space on Windows, for the machine-load gate (`tamma_workflows::machine`):
//! `GetDiskFreeSpaceExW` on the folder itself, never a list of every mount.
#![allow(unsafe_code)]

use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

/// `(free for this user, total)` bytes of the volume holding `path`.
pub fn of(path: &Path) -> std::io::Result<(u64, u64)> {
    // A share's root (`\\server\share`) must end in a backslash; any folder may.
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.last() != Some(&u16::from(b'\\')) {
        wide.push(u16::from(b'\\'));
    }
    wide.push(0);
    let (mut available, mut total, mut free) = (0u64, 0u64, 0u64);
    // SAFETY: `wide` is a NUL-terminated UTF-16 string that outlives the call, and the three
    // out-pointers are valid, distinct `u64`s.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, &mut total, &mut free) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok((available, total))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_folder_gives_its_volume_and_a_missing_one_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let (free, total) = super::of(dir.path()).unwrap();
        assert!(free > 0 && free <= total, "{free} of {total}");
        assert!(super::of(&dir.path().join("not-there")).is_err());
    }
}
