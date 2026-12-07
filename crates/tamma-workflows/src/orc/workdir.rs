//! The orchestrator's own checkout. Its chat turn, and the project thread's turns, never run in
//! the person's project folder: each project gets one managed, detached worktree, made once
//! (from the fetched remote default when there is one).
//!
//! Turns share it and never wait for each other: a turn that waited would hold up the person's
//! next message, and with it a provider or model switch. Only the first turn in (no other turn
//! holds it) moves the checkout to the latest remote default, and only when it holds no edits, so
//! the checkout never moves under a running turn.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use sha2::{Digest, Sha256};

/// A shared hold: how many turns hold the worktree. `setup` serializes only finding, making and
/// refreshing the checkout (a few Git commands), never a whole turn.
#[derive(Debug, Default)]
struct Lease {
    holders: Mutex<usize>,
    setup: Mutex<()>,
}

impl Lease {
    /// Joins the holders; true when no other turn holds the worktree.
    fn take(&self) -> bool {
        let mut n = self.holders.lock().unwrap_or_else(|e| e.into_inner());
        *n += 1;
        *n == 1
    }

    fn give_back(&self) {
        let mut n = self.holders.lock().unwrap_or_else(|e| e.into_inner());
        *n = n.saturating_sub(1);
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

/// One turn's shared hold on the orch worktree, released when dropped. `path` is `None`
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

/// Finds or makes the project's orch worktree (refreshing it when clean and no other turn
/// holds it) and holds it for one turn, never waiting for another turn.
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
    let alone = lease.take();
    // From here the lease is released on every path when `held` drops.
    let mut held = OrcWorkdir {
        path: None,
        scratch_dir: None,
        _scratch_guard: None,
        lease: Some(lease.clone()),
    };
    let setup = lease.setup.lock().unwrap_or_else(|e| e.into_inner());
    let existing = ws.list(Some(root)).ok().and_then(|l| {
        l.into_iter()
            .find(|w| w.workflow_id == id && w.mode == tamma_git::CheckoutMode::Detached)
    });
    let rec = match existing {
        Some(rec) => {
            if alone {
                let _ = ws.refresh_detached_from_origin(&rec.worktree_id);
            }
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
    drop(setup);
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
