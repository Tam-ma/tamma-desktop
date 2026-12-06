//! Owner-only folders and files.
//!
//! On Unix every folder is `0700` and every file `0600`, set at creation through the mode
//! argument so the umask does not matter. Opening B tightens anything looser and refuses
//! anything owned by another user ([`ContextError::UnsafeOwner`]).
//!
//! On Windows the equivalent is the state root's place in the user's profile: `context/` is
//! created inside it and inherits its owner-only access list, the same rule `StateRoot` uses for
//! `tamma.db`. B adds no access list of its own there, so these checks only refuse links.

use std::fs::{File, OpenOptions};
use std::path::Path;

use crate::error::{ContextError, Result};

/// Who must own everything under `context/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Owner {
    #[cfg(unix)]
    uid: u32,
}

impl Owner {
    #[cfg(unix)]
    pub(crate) fn new(uid: Option<u32>) -> Self {
        Owner {
            uid: uid.unwrap_or_else(|| rustix::process::geteuid().as_raw()),
        }
    }

    /// Windows has no uid; the profile's access list is the owner check (see the module docs).
    #[cfg(not(unix))]
    pub(crate) fn new(_uid: Option<u32>) -> Self {
        Owner {}
    }
}

/// Options that create a file owner-only and never follow a link at the last path step: a
/// link swapped in for a segment, the index or a blob fails to open instead of redirecting the
/// write (`O_NOFOLLOW`; on Windows, `FILE_FLAG_OPEN_REPARSE_POINT` opens the link itself).
pub(crate) fn private_options() -> OpenOptions {
    let mut opts = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    opts
}

/// Creates `path` as an owner-only folder if needed, then checks it. A folder it creates has its
/// parent synced: the new entry lives there, and without the sync a power loss could keep an
/// index commit or a `.seg` unlink while losing the folder that holds the bytes they rely on.
pub(crate) fn ensure_dir(path: &Path, owner: Owner) -> Result<()> {
    #[allow(unused_mut)]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(path) {
        Ok(()) => sync_dir(&path.join(".."))?,
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e.into()),
        Err(_) => {}
    }
    check(path, owner, true)
}

/// Checks one entry: a plain folder (`dir`) or file, owned by `owner`, no looser than owner-only.
/// A looser mode is tightened.
pub(crate) fn check(path: &Path, owner: Owner, dir: bool) -> Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    let plain = if dir { meta.is_dir() } else { meta.is_file() };
    if !plain {
        return Err(ContextError::Unsafe(path.to_path_buf()));
    }
    tighten(path, &meta, owner, dir)
}

#[cfg(unix)]
fn tighten(path: &Path, meta: &std::fs::Metadata, owner: Owner, dir: bool) -> Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    if meta.uid() != owner.uid {
        return Err(ContextError::UnsafeOwner(path.to_path_buf()));
    }
    if meta.mode() & 0o077 != 0 {
        let mode = if dir { 0o700 } else { 0o600 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn tighten(_path: &Path, _meta: &std::fs::Metadata, _owner: Owner, _dir: bool) -> Result<()> {
    Ok(())
}

/// Checks a whole tree below `root` (not `root` itself).
pub(crate) fn check_tree(root: &Path, owner: Owner) -> Result<()> {
    for entry in std::fs::read_dir(root)? {
        let path = entry?.path();
        let is_dir = std::fs::symlink_metadata(&path)?.is_dir();
        check(&path, owner, is_dir)?;
        if is_dir {
            check_tree(&path, owner)?;
        }
    }
    Ok(())
}

/// Makes a rename or a new file in `dir` durable.
#[cfg(unix)]
pub(crate) fn sync_dir(dir: &Path) -> Result<()> {
    File::open(dir)?.sync_all()?;
    Ok(())
}

/// NTFS journals its folder entries; Windows cannot open a folder as a file to sync it.
#[cfg(not(unix))]
pub(crate) fn sync_dir(_dir: &Path) -> Result<()> {
    Ok(())
}

/// Writes `bytes` to a new owner-only file at `tmp`, syncs it, and renames it to `dir/name`.
pub(crate) fn write_atomic(tmp: &Path, dir: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut file: File = private_options().write(true).create_new(true).open(tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(tmp, dir.join(name))?;
    sync_dir(dir)
}
