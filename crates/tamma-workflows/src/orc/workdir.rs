//! The orchestrator's own checkout. Its chat turn never runs in the person's project folder:
//! each project gets one managed, detached worktree, made once (from the fetched remote
//! default when there is one) and moved to the latest remote default before a turn, when no
//! other turn of that project is using it and it holds no edits.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use sha2::{Digest, Sha256};

/// Turns using each project's orch worktree right now (keyed by its workflow id).
type Users = Mutex<HashMap<String, Arc<Mutex<usize>>>>;

fn users() -> &'static Users {
    static USERS: OnceLock<Users> = OnceLock::new();
    USERS.get_or_init(Users::default)
}

/// The registry key of a project's orch worktree (a project id may hold any printable text).
pub fn checkout_id(project: &str) -> String {
    let digest = Sha256::digest(project.as_bytes());
    let hex: String = digest.iter().take(12).map(|b| format!("{b:02x}")).collect();
    format!("orc-{hex}")
}

/// One turn's hold on the orch worktree. `path` is `None` when no checkout can be made (no
/// workspace service, not a Git folder, or Git failed): the turn then runs without a folder.
#[derive(Debug)]
pub struct OrcWorkdir {
    pub path: Option<PathBuf>,
    users: Option<Arc<Mutex<usize>>>,
}

impl Drop for OrcWorkdir {
    fn drop(&mut self) {
        if let Some(users) = &self.users {
            let mut n = users.lock().unwrap_or_else(|e| e.into_inner());
            *n = n.saturating_sub(1);
        }
    }
}

/// Finds or makes the project's orch worktree and holds it for one turn.
pub fn acquire(ws: Option<&tamma_git::Workspace>, project: &str, root: &Path) -> OrcWorkdir {
    let none = OrcWorkdir {
        path: None,
        users: None,
    };
    let Some(ws) = ws else {
        return none;
    };
    let id = checkout_id(project);
    let slot = users()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(id.clone())
        .or_default()
        .clone();
    let mut n = slot.lock().unwrap_or_else(|e| e.into_inner());
    let existing = ws.list(Some(root)).ok().and_then(|l| {
        l.into_iter()
            .find(|w| w.workflow_id == id && w.mode == tamma_git::CheckoutMode::Detached)
    });
    let rec = match existing {
        Some(rec) => {
            if *n == 0 {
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
            Err(_) => return none,
        },
    };
    let Ok(path) = ws.active_path(&rec.worktree_id) else {
        return none;
    };
    *n += 1;
    drop(n);
    OrcWorkdir {
        path: Some(path),
        users: Some(slot),
    }
}
