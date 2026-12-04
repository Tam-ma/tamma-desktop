//! The orchestrator's own checkout. Its chat turn, and the project thread's turns, never run in
//! the person's project folder: each project gets one managed, detached worktree, made once
//! (from the fetched remote default when there is one).
//!
//! One turn at a time uses it: a turn takes an exclusive lease, and other turns wait their turn
//! in order. Holding the lease, a turn first moves the checkout to the latest remote default
//! when it holds no edits.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use sha2::{Digest, Sha256};

/// A first-come, first-served lock: tickets are served in the order they were taken.
#[derive(Debug, Default)]
struct Lease {
    state: Mutex<(u64, u64)>, // (next ticket, now serving)
    turn: Condvar,
}

impl Lease {
    fn take(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let ticket = s.0;
        s.0 += 1;
        while s.1 != ticket {
            s = self.turn.wait(s).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn give_back(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.1 += 1;
        self.turn.notify_all();
    }
}

/// Each orch worktree's lease, keyed by the workspace's state root and the orch id (so two
/// workspaces, such as parallel tests or two daemons' states, never share a lease).
type Leases = Mutex<HashMap<String, Arc<Lease>>>;

fn leases() -> &'static Leases {
    static LEASES: OnceLock<Leases> = OnceLock::new();
    LEASES.get_or_init(Leases::default)
}

/// The registry key of a project's orch worktree (a project id may hold any printable text).
pub fn checkout_id(project: &str) -> String {
    let digest = Sha256::digest(project.as_bytes());
    let hex: String = digest.iter().take(12).map(|b| format!("{b:02x}")).collect();
    format!("orc-{hex}")
}

/// One turn's exclusive hold on the orch worktree, released when dropped. `path` is `None`
/// when no checkout can be made (no workspace service, not a Git folder, no commit yet, or Git
/// failed): the turn then runs without a folder, never in the project folder. `scratch_dir` is
/// a private per-turn temp folder (`0700` on Unix) created inside the worktree's scratch area
/// and removed when this guard drops.
#[derive(Debug)]
pub struct OrcWorkdir {
    pub path: Option<PathBuf>,
    pub scratch_dir: Option<PathBuf>,
    scratch_parent: Option<PathBuf>,
    scratch_name: Option<String>,
    lease: Option<Arc<Lease>>,
}

impl Drop for OrcWorkdir {
    fn drop(&mut self) {
        let _ = self.scratch_dir.take();
        if let (Some(parent), Some(name)) = (self.scratch_parent.take(), self.scratch_name.take()) {
            if std::fs::symlink_metadata(&parent).is_ok_and(|m| m.file_type().is_dir())
                && tamma_core::paths::canonicalize(&parent).is_ok_and(|c| c == parent)
            {
                let dir = parent.join(&name);
                if std::fs::symlink_metadata(&dir).is_ok_and(|m| m.file_type().is_dir())
                    && tamma_core::paths::canonicalize(&dir).is_ok_and(|c| c == dir)
                {
                    let _ = std::fs::remove_dir_all(&dir);
                }
            }
        }
        if let Some(lease) = &self.lease {
            lease.give_back();
        }
    }
}

/// Creates a private (`0700` on Unix) per-turn temp subdir inside `parent`, verifying that
/// neither `parent` nor the created directory is a symlink and that `0o700` permissions hold.
fn create_turn_temp_subdir(parent: &Path) -> Option<(PathBuf, PathBuf, String)> {
    if !std::fs::symlink_metadata(parent).is_ok_and(|m| m.file_type().is_dir()) {
        return None;
    }
    let canon_parent = tamma_core::paths::canonicalize(parent).ok()?;
    let name = format!("turn-{}", uuid::Uuid::now_v7());
    let dir = canon_parent.join(&name);
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&dir).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).is_err() {
            let _ = std::fs::remove_dir(&dir);
            return None;
        }
        let ok_mode = std::fs::symlink_metadata(&dir)
            .is_ok_and(|m| m.file_type().is_dir() && (m.permissions().mode() & 0o777) == 0o700);
        if !ok_mode {
            let _ = std::fs::remove_dir(&dir);
            return None;
        }
    }
    let canon_dir = tamma_core::paths::canonicalize(&dir).ok()?;
    if canon_dir != dir {
        return None;
    }
    Some((canon_dir, canon_parent, name))
}

/// Waits for the project's orch worktree, then finds or makes it (refreshing it when clean)
/// and holds it for one turn.
pub fn acquire(ws: Option<&tamma_git::Workspace>, project: &str, root: &Path) -> OrcWorkdir {
    let Some(ws) = ws else {
        return OrcWorkdir {
            path: None,
            scratch_dir: None,
            scratch_parent: None,
            scratch_name: None,
            lease: None,
        };
    };
    let id = checkout_id(project);
    let lease = leases()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(format!("{}\0{id}", ws.root().display()))
        .or_default()
        .clone();
    lease.take();
    // From here the lease is released on every path when `held` drops.
    let mut held = OrcWorkdir {
        path: None,
        scratch_dir: None,
        scratch_parent: None,
        scratch_name: None,
        lease: Some(lease),
    };
    let existing = ws.list(Some(root)).ok().and_then(|l| {
        l.into_iter()
            .find(|w| w.workflow_id == id && w.mode == tamma_git::CheckoutMode::Detached)
    });
    let rec = match existing {
        Some(rec) => {
            let _ = ws.refresh_detached_from_origin(&rec.worktree_id);
            rec
        }
        None => match ws.create(&tamma_git::CreateRequest {
            repo_path: root.to_owned(),
            workflow_id: id,
            base_ref: "HEAD".into(),
            mode: tamma_git::CheckoutMode::Detached,
            start_from_origin: true,
        }) {
            Ok(rec) => rec,
            Err(_) => return held,
        },
    };
    held.path = ws.active_path(&rec.worktree_id).ok();
    if let Some((dir, parent, name)) = ws
        .scratch_dir(&rec.worktree_id)
        .ok()
        .and_then(|base| create_turn_temp_subdir(&base))
    {
        held.scratch_dir = Some(dir);
        held.scratch_parent = Some(parent);
        held.scratch_name = Some(name);
    }
    held
}
