//! Free space on the disks Tamma's work lives on (#200), and the Free space flow.
//!
//! The disks are the ones holding Tamma's folder, each tracked project, and the build folders
//! (Tamma's own shared ones and the cargo target or build folder the environment names). Each
//! disk is listed once with every role it plays. Low free space on any of them becomes the
//! health finding `DISK_SPACE_LOW`, which carries the Free space action: the size per category
//! (worktrees, build caches, run data, logs) from the last measurement and the steps of
//! [`tamma_core::disk_full::FREE_SPACE_FLOW`]. Which rows to clear is the caller's choice.
//!
//! Nothing here names a path: a disk is its roles and its sizes, so the finding can be
//! recorded as an event.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;
use serde_json::{json, Value};

use super::Report;

/// Below this much free space a disk is low.
pub(crate) const LOW_FREE_BYTES: u64 = 10 * 1024 * 1024 * 1024;

/// The finding's code.
pub(crate) const FINDING_CODE: &str = "DISK_SPACE_LOW";

/// What a folder is to Tamma, which says what its disk is called.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Role {
    /// Tamma's own folder: the event store, run data, logs and worktrees.
    Tamma,
    /// A tracked project's folder.
    Project,
    /// A build folder: Tamma's shared ones, or the one the environment names.
    Build,
}

/// The folders whose disks are checked, with their roles.
pub(crate) type Places = Arc<dyn Fn() -> Vec<(Role, PathBuf)> + Send + Sync>;

/// A disk's size and free space, read from the system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Space {
    pub total: u64,
    pub available: u64,
}

/// The size and free space (for this user) of the disk holding `path`.
#[cfg(unix)]
pub(crate) fn space(path: &Path) -> std::io::Result<Space> {
    let st = rustix::fs::statvfs(path)?;
    Ok(Space {
        total: st.f_blocks.saturating_mul(st.f_frsize),
        available: st.f_bavail.saturating_mul(st.f_frsize),
    })
}

/// The size and free space (for this user) of the disk holding `path`.
#[cfg(windows)]
#[allow(unsafe_code)]
pub(crate) fn space(path: &Path) -> std::io::Result<Space> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let (mut available, mut total, mut free) = (0u64, 0u64, 0u64);
    // SAFETY: `wide` is a NUL-terminated UTF-16 string that outlives the call, and the three
    // out-pointers are valid, distinct `u64`s.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, &mut total, &mut free) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(Space { total, available })
}

/// Which disk `path` is on: equal keys, same disk.
#[cfg(unix)]
fn disk_key(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|m| m.dev())
}

/// Which disk `path` is on: its drive or share, whatever its case.
#[cfg(windows)]
fn disk_key(path: &Path) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    let canon = tamma_core::paths::canonicalize(path).ok()?;
    let prefix = canon.components().next()?;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    prefix
        .as_os_str()
        .to_string_lossy()
        .to_lowercase()
        .hash(&mut h);
    Some(h.finish())
}

/// One disk: what it holds for Tamma and how much room is left. No path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Disk {
    pub roles: Vec<Role>,
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub low: bool,
}

/// The disks holding `places`, each once, with every role it plays. A folder that doesn't exist
/// or can't be read is left out.
pub(crate) fn disks(places: &[(Role, PathBuf)], low_below: u64) -> Vec<Disk> {
    let mut out: Vec<(u64, Disk)> = Vec::new();
    for (role, path) in places {
        let Some(key) = disk_key(path) else {
            continue;
        };
        if let Some((_, d)) = out.iter_mut().find(|(k, _)| *k == key) {
            if !d.roles.contains(role) {
                d.roles.push(*role);
                d.roles.sort();
            }
            continue;
        }
        let Ok(s) = space(path) else {
            continue;
        };
        out.push((
            key,
            Disk {
                roles: vec![*role],
                total_bytes: s.total,
                available_bytes: s.available,
                low: s.available < low_below,
            },
        ));
    }
    out.into_iter().map(|(_, d)| d).collect()
}

/// The places the daemon checks: Tamma's folder, every tracked project, Tamma's own shared
/// build folders, and the cargo target or build folder the environment names (`CARGO_TARGET_DIR`,
/// `CARGO_BUILD_TARGET_DIR`, or the fixed part of `CARGO_BUILD_BUILD_DIR`). Reading free space
/// changes nothing, so a folder other tools share is fine to look at.
pub(crate) fn places(root: &Path, projects: &[PathBuf]) -> Vec<(Role, PathBuf)> {
    let mut out = vec![(Role::Tamma, root.to_path_buf())];
    out.extend(projects.iter().map(|p| (Role::Project, p.clone())));
    out.push((Role::Build, super::caches::owned_dir(root)));
    for var in [
        "CARGO_TARGET_DIR",
        "CARGO_BUILD_TARGET_DIR",
        "CARGO_BUILD_BUILD_DIR",
    ] {
        if let Some(v) = std::env::var_os(var).filter(|v| !v.is_empty()) {
            let v = v.to_string_lossy();
            // `build-dir` is a template (`/x/{workspace-path-hash}`): its fixed part.
            let fixed = v.split('{').next().unwrap_or_default();
            if !fixed.is_empty() {
                out.push((Role::Build, PathBuf::from(fixed)));
            }
        }
    }
    out
}

/// The size per category the Free space flow shows, from a measured report: `worktrees`,
/// `build_caches` (rebuildable), `package_caches`, `run_data` (scratch, run evidence and the
/// sandbox's leftovers) and `logs`.
pub(crate) fn breakdown(report: &Report) -> Value {
    let section = |id: &str| {
        report
            .sections
            .iter()
            .find(|s| s.id == id)
            .map_or(0, |s| s.bytes)
    };
    let (mut rebuildable, mut package) = (0u64, 0u64);
    if let Some(s) = report
        .sections
        .iter()
        .find(|s| s.id == super::caches::SECTION)
    {
        for r in &s.rows {
            if super::caches::Category::parse(r.kind).is_some_and(|c| c.package_global()) {
                package = package.saturating_add(r.bytes);
            } else {
                rebuildable = rebuildable.saturating_add(r.bytes);
            }
        }
    }
    json!({
        "worktrees": section("worktrees"),
        "build_caches": rebuildable,
        "package_caches": package,
        "run_data": section("scratch")
            .saturating_add(section("evidence"))
            .saturating_add(section("sandbox")),
        "logs": section("logs"),
        "measured_at": report.measured_at,
    })
}

/// The Free space action a low-space finding carries: the flow's steps, the clears it offers
/// and the size per category (`null` until a measurement has finished). No path.
pub(crate) fn free_space_action(disks: &[Disk], report: Option<&Report>) -> Value {
    json!({
        "id": "free_space",
        "label": "Free space",
        "flow": tamma_core::disk_full::FREE_SPACE_FLOW,
        "clears": [
            super::caches::CLEAR_REBUILDABLE,
            "storage.clear.worktree",
            "storage.clear.scratch",
            "storage.clear.logs",
        ],
        "disks": disks,
        "breakdown": report.map(breakdown),
    })
}

/// Rounded GB, for the finding's words.
fn gb(bytes: u64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let g = bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    format!("{g:.1} GB")
}

/// The words of a low-space finding: how much is free on which kind of disk.
pub(crate) fn low_detail(disks: &[Disk]) -> Option<String> {
    let low: Vec<String> = disks
        .iter()
        .filter(|d| d.low)
        .map(|d| {
            let roles: Vec<&str> = d
                .roles
                .iter()
                .map(|r| match r {
                    Role::Tamma => "Tamma's",
                    Role::Project => "the project",
                    Role::Build => "the build",
                })
                .collect();
            format!(
                "{} free on {} disk",
                gb(d.available_bytes),
                roles.join(" and ")
            )
        })
        .collect();
    (!low.is_empty()).then(|| format!("free space is low: {}", low.join("; ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_disk_has_a_size_and_free_space() {
        let dir = tempfile::tempdir().unwrap();
        let s = space(dir.path()).unwrap();
        assert!(s.total > 0);
        assert!(s.available <= s.total);
    }

    #[test]
    fn one_disk_is_listed_once_with_every_role_and_no_path() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let places = vec![
            (Role::Tamma, a.clone()),
            (Role::Project, b.clone()),
            (Role::Build, a.clone()),
            (Role::Project, dir.path().join("missing")),
        ];
        let found = disks(&places, 0);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(
            found[0].roles,
            vec![Role::Tamma, Role::Project, Role::Build]
        );
        assert!(!found[0].low, "nothing is low below 0 bytes");
        let text = serde_json::to_string(&found).unwrap();
        assert!(!text.contains(&*dir.path().to_string_lossy()), "{text}");

        // Every disk is low below a threshold larger than any disk.
        let low = disks(&places, u64::MAX);
        assert!(low[0].low);
        let detail = low_detail(&low).unwrap();
        assert!(detail.starts_with("free space is low: "), "{detail}");
        assert!(
            detail.contains("Tamma's and the project and the build disk"),
            "{detail}"
        );
        assert!(low_detail(&found).is_none());
    }

    #[test]
    fn the_free_space_action_names_the_flow_and_the_clears() {
        let action = free_space_action(&[], None);
        assert_eq!(action["label"], "Free space");
        assert_eq!(
            action["flow"],
            json!(["measure", "show", "confirm", "clear", "re-measure"])
        );
        assert_eq!(action["clears"][0], "cache.clear.rebuildable");
        assert!(action["breakdown"].is_null());
    }
}
