//! Validated browser profile registry under `<state_root>/browser-profiles/<profileId>/`.
//!
//! * `default` and `work` (and any other validated persistent id) keep their engine data
//!   directory across restarts.
//! * `ephemeral` opens a fresh disposable directory under `.ephemeral/` that is deleted when
//!   the last handle closes (and swept at startup if a crash left one behind).
//! * Directories are owner-only (`0700` on Unix); ids are validated, symlinked or escaping
//!   paths are refused, and open / close / delete are serialized by one lock.
//! * The Reading Room never resolves to a profile: its id is reserved and it has no directory.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::audit::lock;
use crate::error::{codes, CuError, ErrorKind, Result};

/// Directory name under the state root.
pub const PROFILES_DIR: &str = "browser-profiles";
/// Built-in persistent profiles.
pub const BUILTIN_PERSISTENT: &[&str] = &["default", "work"];
/// The disposable profile id.
pub const EPHEMERAL: &str = "ephemeral";
/// Reserved: the Reading Room is never a browser profile.
pub const READING_ROOM: &str = "reading-room";
const EPHEMERAL_DIR: &str = ".ephemeral";
const METADATA_FILE: &str = "profile.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileKind {
    Persistent,
    Ephemeral,
}

/// Per-engine store binding recorded under the profile root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileMetadata {
    pub profile_id: String,
    pub kind: ProfileKind,
    /// macOS: identifier of the OS-managed persistent `WKWebsiteDataStore`.
    pub wk_data_store_identifier: String,
    /// Windows: WebView2 `user_data_folder` (relative to the profile root).
    pub webview2_user_data_folder: String,
    /// Linux: WebKitGTK `WebsiteDataManager` base directory (relative to the profile root).
    pub webkitgtk_data_dir: String,
}

/// An open profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProfileHandle {
    pub profile_id: String,
    pub kind: ProfileKind,
    pub dir: PathBuf,
    /// Unique per open; an ephemeral handle owns its directory.
    pub open_id: String,
}

/// Listing entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProfileInfo {
    pub profile_id: String,
    pub kind: ProfileKind,
    pub exists: bool,
    pub open_count: usize,
}

#[derive(Debug, Default)]
struct RegistryState {
    /// profile id -> open handle ids (persistent); ephemeral handles are keyed by open id.
    open: HashMap<String, Vec<String>>,
    ephemeral: HashMap<String, PathBuf>,
}

/// The registry.
#[derive(Debug)]
pub struct ProfileRegistry {
    root: PathBuf,
    state: Mutex<RegistryState>,
}

/// Validates a profile id: 1-64 of `[a-z0-9_-]`, starting alphanumeric, not reserved.
pub fn validate_profile_id(id: &str) -> Result<()> {
    let ok = !id.is_empty()
        && id.len() <= 64
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
    if id == READING_ROOM {
        return Err(CuError::forbidden(
            codes::READING_ROOM_ISOLATED,
            "the Reading Room is a nonpersistent opaque-origin viewer and never uses a browser profile",
        ));
    }
    if !ok {
        return Err(CuError::new(
            ErrorKind::Invalid,
            codes::PROFILE_INVALID,
            "profile ids are 1-64 lowercase letters, digits, '-' or '_' starting with a letter or digit",
        ));
    }
    Ok(())
}

impl ProfileRegistry {
    /// Opens (creating) `<state_root>/browser-profiles` with owner-only permissions and sweeps
    /// ephemeral directories left behind by a crash.
    pub fn open(state_root: &Path) -> Result<Self> {
        let root = state_root.join(PROFILES_DIR);
        create_private_dir(&root)?;
        let eph = root.join(EPHEMERAL_DIR);
        if eph.exists() {
            reject_symlink(&eph)?;
            fs::remove_dir_all(&eph)?;
        }
        Ok(ProfileRegistry {
            root,
            state: Mutex::new(RegistryState::default()),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Resolves a persistent profile directory, refusing escapes.
    pub fn resolve(&self, id: &str) -> Result<PathBuf> {
        validate_profile_id(id)?;
        if id == EPHEMERAL {
            return Err(CuError::invalid(
                "`ephemeral` has no fixed directory; open it to get a disposable one",
            ));
        }
        let dir = self.root.join(id);
        if dir.exists() {
            reject_symlink(&dir)?;
            let canonical_root = fs::canonicalize(&self.root)?;
            let canonical = fs::canonicalize(&dir)?;
            if canonical.parent() != Some(canonical_root.as_path()) {
                return Err(CuError::forbidden(
                    codes::PATH_ESCAPE,
                    "profile directory escapes the profile root",
                ));
            }
        }
        Ok(dir)
    }

    /// Opens a profile. Persistent profiles may be shared by several sessions (refcounted);
    /// every `ephemeral` open gets its own fresh directory.
    pub fn open_profile(&self, id: &str) -> Result<ProfileHandle> {
        validate_profile_id(id)?;
        let open_id = uuid::Uuid::new_v4().to_string();
        let mut st = lock(&self.state);
        if id == EPHEMERAL {
            let eph_root = self.root.join(EPHEMERAL_DIR);
            create_private_dir(&eph_root)?;
            let dir = eph_root.join(&open_id);
            create_private_dir(&dir)?;
            write_metadata(&dir, EPHEMERAL, ProfileKind::Ephemeral)?;
            st.ephemeral.insert(open_id.clone(), dir.clone());
            return Ok(ProfileHandle {
                profile_id: EPHEMERAL.to_owned(),
                kind: ProfileKind::Ephemeral,
                dir,
                open_id,
            });
        }
        let dir = self.resolve(id)?;
        create_private_dir(&dir)?;
        verify_private(&dir)?;
        if !dir.join(METADATA_FILE).exists() {
            write_metadata(&dir, id, ProfileKind::Persistent)?;
        }
        st.open
            .entry(id.to_owned())
            .or_default()
            .push(open_id.clone());
        Ok(ProfileHandle {
            profile_id: id.to_owned(),
            kind: ProfileKind::Persistent,
            dir,
            open_id,
        })
    }

    /// Closes a handle; the last close of an ephemeral handle deletes its directory.
    pub fn close(&self, handle: &ProfileHandle) -> Result<bool> {
        let mut st = lock(&self.state);
        match handle.kind {
            ProfileKind::Ephemeral => {
                let Some(dir) = st.ephemeral.get(&handle.open_id).cloned() else {
                    return Ok(false);
                };
                if dir.exists() {
                    reject_symlink(&dir)?;
                    remove_dir_all_with_retry(&dir)?;
                }
                st.ephemeral.remove(&handle.open_id);
                Ok(true)
            }
            ProfileKind::Persistent => {
                let Some(opens) = st.open.get_mut(&handle.profile_id) else {
                    return Ok(false);
                };
                let before = opens.len();
                opens.retain(|o| *o != handle.open_id);
                let removed = opens.len() != before;
                if opens.is_empty() {
                    st.open.remove(&handle.profile_id);
                }
                Ok(removed)
            }
        }
    }

    /// Deletes a persistent profile's data. Refused while any session holds it open.
    pub fn delete(&self, id: &str) -> Result<bool> {
        let dir = self.resolve(id)?;
        let st = lock(&self.state);
        if st.open.get(id).is_some_and(|o| !o.is_empty()) {
            return Err(CuError::new(
                ErrorKind::Conflict,
                codes::PROFILE_IN_USE,
                "close every session using this profile before deleting it",
            ));
        }
        if !dir.exists() {
            return Ok(false);
        }
        fs::remove_dir_all(&dir)?;
        Ok(true)
    }

    /// Built-in and discovered profiles.
    pub fn list(&self) -> Result<Vec<ProfileInfo>> {
        let st = lock(&self.state);
        let mut ids: Vec<String> = BUILTIN_PERSISTENT.iter().map(|s| (*s).to_owned()).collect();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type()?.is_dir()
                && validate_profile_id(&name).is_ok()
                && name != EPHEMERAL
                && !ids.contains(&name)
            {
                ids.push(name);
            }
        }
        ids.sort();
        let mut out: Vec<ProfileInfo> = ids
            .into_iter()
            .map(|id| ProfileInfo {
                exists: self.root.join(&id).is_dir(),
                open_count: st.open.get(&id).map_or(0, Vec::len),
                kind: ProfileKind::Persistent,
                profile_id: id,
            })
            .collect();
        out.push(ProfileInfo {
            profile_id: EPHEMERAL.to_owned(),
            kind: ProfileKind::Ephemeral,
            exists: false,
            open_count: st.ephemeral.len(),
        });
        Ok(out)
    }

    /// Number of open handles (persistent + ephemeral).
    pub fn open_count(&self) -> usize {
        let st = lock(&self.state);
        st.open.values().map(Vec::len).sum::<usize>() + st.ephemeral.len()
    }
}

fn write_metadata(dir: &Path, id: &str, kind: ProfileKind) -> Result<()> {
    let meta = ProfileMetadata {
        profile_id: id.to_owned(),
        kind,
        wk_data_store_identifier: uuid::Uuid::new_v4().to_string(),
        webview2_user_data_folder: "webview2".to_owned(),
        webkitgtk_data_dir: "webkitgtk".to_owned(),
    };
    let bytes = serde_json::to_vec_pretty(&meta)
        .map_err(|_| CuError::internal("could not encode profile metadata"))?;
    fs::write(dir.join(METADATA_FILE), bytes)?;
    Ok(())
}

fn reject_symlink(path: &Path) -> Result<()> {
    if fs::symlink_metadata(path)?.file_type().is_symlink() {
        return Err(CuError::forbidden(
            codes::PATH_ESCAPE,
            "profile paths must not be symbolic links",
        ));
    }
    Ok(())
}

/// Removes an ephemeral profile directory, retrying briefly if browser helper processes are
/// still flushing final lock/cache files as they exit.
fn remove_dir_all_with_retry(dir: &Path) -> Result<()> {
    let mut last_err = None;
    for attempt in 0..8u32 {
        match fs::remove_dir_all(dir) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                std::thread::sleep(std::time::Duration::from_millis(
                    25 * u64::from(attempt + 1),
                ));
            }
        }
    }
    if !dir.exists() {
        return Ok(());
    }
    Err(last_err
        .map(Into::into)
        .unwrap_or_else(|| CuError::internal("failed to remove ephemeral profile directory")))
}

/// Creates `dir` (and parents) and restricts it to the owner.
pub fn create_private_dir(dir: &Path) -> Result<()> {
    if dir.exists() {
        reject_symlink(dir)?;
    } else {
        fs::create_dir_all(dir)?;
    }
    restrict(dir)
}

#[cfg(unix)]
fn restrict(dir: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[cfg(not(unix))]
fn restrict(_dir: &Path) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn verify_private(dir: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(dir)?.permissions().mode();
    if mode & 0o077 != 0 {
        return Err(CuError::forbidden(
            codes::PROFILE_PERMISSIONS,
            "profile directory is accessible to other users",
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
fn verify_private(_dir: &Path) -> Result<()> {
    Ok(())
}

/// Permission bits of a directory (Unix), for tests and diagnostics.
#[cfg(unix)]
pub fn mode_of(dir: &Path) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(dir)
        .ok()
        .map(|m| m.permissions().mode() & 0o777)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn validates_ids_and_reserves_reading_room() {
        assert!(validate_profile_id("default").is_ok());
        assert!(validate_profile_id("qa_2").is_ok());
        for bad in ["", "../x", "a/b", "UPPER", ".hidden", "-x"] {
            assert!(validate_profile_id(bad).is_err(), "{bad}");
        }
        assert_eq!(
            validate_profile_id(READING_ROOM).unwrap_err().code,
            codes::READING_ROOM_ISOLATED
        );
    }

    #[test]
    fn persistent_survives_and_ephemeral_is_disposable() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = ProfileRegistry::open(tmp.path()).unwrap();
        let d = reg.open_profile("default").unwrap();
        fs::write(d.dir.join("cookies.json"), b"{}").unwrap();
        let e = reg.open_profile(EPHEMERAL).unwrap();
        assert_ne!(e.dir, d.dir);
        assert!(e.dir.exists());
        assert_eq!(reg.open_count(), 2);
        assert_eq!(
            reg.delete("default").unwrap_err().code,
            codes::PROFILE_IN_USE
        );
        reg.close(&d).unwrap();
        reg.close(&e).unwrap();
        assert!(!e.dir.exists());
        drop(reg);
        let reg = ProfileRegistry::open(tmp.path()).unwrap();
        assert!(reg
            .resolve("default")
            .unwrap()
            .join("cookies.json")
            .exists());
        #[cfg(unix)]
        assert_eq!(mode_of(&reg.resolve("default").unwrap()), Some(0o700));
        assert!(reg.delete("default").unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlink_escape() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let reg = ProfileRegistry::open(tmp.path()).unwrap();
        std::os::unix::fs::symlink(outside.path(), reg.root().join("evil")).unwrap();
        assert_eq!(
            reg.open_profile("evil").unwrap_err().code,
            codes::PATH_ESCAPE
        );
    }
}
