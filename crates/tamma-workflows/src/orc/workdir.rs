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
    _scratch_guard: Option<tamma_core::private_dir::PrivateDirGuard>,
    lease: Option<Arc<Lease>>,
}

impl Drop for OrcWorkdir {
    fn drop(&mut self) {
        let _ = self.scratch_dir.take();
        // Drop the fd-anchored guard BEFORE releasing the orch worktree lease so the next turn
        // never observes this turn's temp dir mid-teardown.
        let _ = self._scratch_guard.take();
        if let Some(lease) = &self.lease {
            lease.give_back();
        }
    }
}

/// Creates a private (`0700` on Unix) per-turn temp subdir inside `parent`, anchored to `parent`'s
/// open directory fd so `Drop` unlinks it without re-resolving ancestor paths.
fn create_turn_temp_subdir(parent: &Path) -> Option<tamma_core::private_dir::PrivateDirGuard> {
    let name = format!("turn-{}", uuid::Uuid::now_v7());
    tamma_core::private_dir::PrivateDirGuard::create_new(parent, &name).ok()
}

/// Waits for the project's orch worktree, then finds or makes it (refreshing it when clean)
/// and holds it for one turn.
pub fn acquire(ws: Option<&tamma_git::Workspace>, project: &str, root: &Path) -> OrcWorkdir {
    let Some(ws) = ws else {
        return OrcWorkdir {
            path: None,
            scratch_dir: None,
            _scratch_guard: None,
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
        _scratch_guard: None,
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
    if let Some(guard) = ws
        .scratch_dir(&rec.worktree_id)
        .ok()
        .and_then(|base| create_turn_temp_subdir(&base))
    {
        held.scratch_dir = Some(guard.path().to_path_buf());
        held._scratch_guard = Some(guard);
    }
    held
}
