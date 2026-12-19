//! Atomic JSON persistence (write temp → fsync → rename → fsync dir).

use std::io::Write;
use std::path::Path;

use serde::Serialize;

use crate::error::HubError;

pub fn write_atomic(path: &Path, value: &impl Serialize) -> Result<(), HubError> {
    write_bytes_atomic(path, &serde_json::to_vec_pretty(value)?)
}

/// Writes `bytes` to `path` as [`write_atomic`] does: owner-only, all or nothing.
pub fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<(), HubError> {
    let dir = path
        .parent()
        .ok_or_else(|| HubError::internal("state path has no parent"))?;
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".state-{}.tmp", uuid::Uuid::new_v4()));
    {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    #[cfg(unix)]
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}
