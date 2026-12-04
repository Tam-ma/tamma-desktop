//! The default-on pre-commit hook that blocks secret files in the person's own commits
//! (`tamma_git::secret_hook`), installed in every local project's top repository.
//!
//! * **When.** On `project.add`, on `project.git_init`, and when the daemon opens its projects
//!   at start (which also rewrites the hook when the bundled `tamma` moved after an update).
//!   `project.remove` removes it. Only registered Tamma projects, never another repository.
//! * **Switches.** `secret_hook.set {enabled}` is "Block secret files in my own commits" for
//!   every project (default on); `project.secret_hook.set {project_id, enabled}` overrides it
//!   for one project (`null` follows the global switch again). Turning either off removes only
//!   what Tamma added. Both are the person's (a Desktop session): an agent can't turn the check
//!   off.
//! * **Privacy.** `secret_hook.status` answers states and reason codes only; the hook paths
//!   stay in `<state root>/hooks/pre-commit.json` on this computer. Logs carry codes only.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tamma_core::ErrorCode;
use tamma_git::secret_hook::{self, HookMode, InstallOutcome, ProjectHook, Refusal, Store};
use tamma_git::{Git, RepoIdentity};

use super::router::ServerState;
use super::rpc::RpcError;

pub(crate) fn handles(method: &str) -> bool {
    matches!(
        method,
        "secret_hook.status" | "secret_hook.set" | "project.secret_hook.set"
    )
}

/// Installs, refreshes and removes the hook; one change at a time.
#[derive(Debug)]
pub struct SecretHooks {
    store_path: PathBuf,
    /// The bundled `tamma` the hook runs; `None` installs nothing (reason `cli-unavailable`).
    cli: Option<PathBuf>,
    lock: Mutex<()>,
}

impl SecretHooks {
    pub fn new(state_root: &Path, cli: Option<PathBuf>) -> SecretHooks {
        SecretHooks {
            store_path: Store::path(state_root),
            cli,
            lock: Mutex::new(()),
        }
    }

    fn guard(&self) -> std::sync::MutexGuard<'_, ()> {
        self.lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn load(&self) -> tamma_git::Result<Store> {
        Store::load(&self.store_path)
    }

    /// Process the current registry and the settings together. Old install records are
    /// retained until every enabled checkout has had a chance to claim the common hook.
    fn reconcile(&self, store: &mut Store, projects: Vec<(String, PathBuf)>) {
        let projects: BTreeMap<_, _> = projects.into_iter().collect();
        let mut old = BTreeMap::new();
        let mut previous = BTreeMap::new();
        for (id, entry) in &mut store.projects {
            if let Some(record) = entry.install.take() {
                previous.insert(id.clone(), record.clone());
                old.entry(record.hook_path.clone())
                    .or_insert((id.clone(), record));
            }
        }
        store.projects.retain(|id, _| projects.contains_key(id));
        let git = Git::system().ok();
        let mut claimed = BTreeSet::new();
        for (id, folder) in projects {
            let enabled = store.effective(&id);
            let entry = store.projects.entry(id.clone()).or_default();
            entry.reason = None;
            if !enabled {
                entry.state = Some("off".into());
                continue;
            }
            let found = git.as_ref().and_then(|git| {
                let top = tamma_core::paths::canonicalize(&folder).ok()?;
                let repo = RepoIdentity::discover(git, &top).ok()?;
                Some((git, top, repo))
            });
            let Some((git, top, identity)) = found else {
                if let Some(record) = previous.remove(&id) {
                    claimed.insert(record.hook_path.clone());
                    entry.install = Some(record);
                }
                entry.state = Some("no-git".into());
                continue;
            };
            if identity.toplevel != top {
                if let Some(record) = previous.remove(&id) {
                    claimed.insert(record.hook_path.clone());
                    entry.install = Some(record);
                }
                Self::refuse(entry, Refusal::NotRepoTop);
                continue;
            }
            let path = tamma_core::paths::simplified(&identity.common_dir).join("hooks/pre-commit");
            claimed.insert(path.clone());
            // A refused or failed refresh still owns the previous record for eventual removal.
            entry.install = old.get(&path).map(|(_, record)| record.clone());
            let Some(cli) = &self.cli else {
                Self::refuse(entry, Refusal::CliUnavailable);
                continue;
            };
            match secret_hook::install(git, &top, cli, entry.install.as_ref()) {
                Ok(InstallOutcome::Installed(record) | InstallOutcome::Unchanged(record)) => {
                    entry.state = Some(
                        match record.mode {
                            HookMode::Created => "installed",
                            HookMode::Chained => "chained",
                        }
                        .into(),
                    );
                    entry.install = Some(record.clone());
                    old.insert(path, (id, record));
                }
                Ok(InstallOutcome::Refused(reason)) => Self::refuse(entry, reason),
                Err(_) => entry.state = Some("failed".into()),
            }
        }
        for (path, (id, record)) in old {
            if !claimed.contains(&path) && secret_hook::remove(&record).is_err() {
                let entry = store.projects.entry(id).or_default();
                if entry.install.is_none() {
                    entry.install = Some(record);
                    entry.state = Some("failed".into());
                }
            }
        }
    }

    fn refuse(entry: &mut ProjectHook, reason: Refusal) {
        entry.state = Some("refused".into());
        entry.reason = Some(reason.code().into());
    }

    /// The global switch and each project's state: codes only, never a path.
    pub fn status(&self) -> tamma_git::Result<Value> {
        let _one = self.guard();
        self.load().map(|store| Self::status_of(&store))
    }

    fn status_of(store: &Store) -> Value {
        let projects: serde_json::Map<String, Value> = store
            .projects
            .iter()
            .map(|(id, p)| {
                (
                    id.clone(),
                    json!({
                        "project": p.enabled,
                        "enabled": store.effective(id),
                        "state": p.state,
                        "reason": p.reason,
                    }),
                )
            })
            .collect();
        json!({"enabled": store.enabled, "projects": projects})
    }

    fn update(
        &self,
        state: &ServerState,
        change: impl FnOnce(&mut Store, &[(String, PathBuf)]) -> Result<(), RpcError>,
    ) -> Result<Value, RpcError> {
        let _one = self.guard();
        let projects = registered(state)?;
        let mut store = self.load().map_err(failed)?;
        change(&mut store, &projects)?;
        self.reconcile(&mut store, projects);
        store.save(&self.store_path).map_err(failed)?;
        Ok(Self::status_of(&store))
    }
}

/// Registered projects as `(id, folder)`.
fn registered(state: &ServerState) -> Result<Vec<(String, PathBuf)>, RpcError> {
    let threads = state
        .threads
        .as_ref()
        .ok_or_else(|| RpcError::new(ErrorCode::Internal, "projects are unavailable"))?;
    threads
        .project_folders()
        .map(|rows| {
            rows.into_iter()
                .map(|(id, _, path)| (id, PathBuf::from(path)))
                .collect()
        })
        .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))
}

fn failed(e: tamma_git::GitError) -> RpcError {
    tracing::warn!(
        code = e.stable_code().unwrap_or("io"),
        "pre-commit secret check settings failed"
    );
    RpcError::new(
        ErrorCode::Internal,
        "Tamma couldn't update its pre-commit check settings",
    )
}

fn only_keys(raw: &Value, keys: &[&str]) -> Result<(), RpcError> {
    match raw {
        Value::Null => Ok(()),
        Value::Object(m) if m.keys().all(|k| keys.contains(&k.as_str())) => Ok(()),
        _ => Err(RpcError::new(
            ErrorCode::InvalidParams,
            format!("only {} may be given", keys.join(" and ")),
        )),
    }
}

pub(crate) async fn dispatch(
    state: &Arc<ServerState>,
    method: &str,
    raw: Option<Value>,
) -> Result<Value, RpcError> {
    let hooks = state
        .secret_hooks
        .clone()
        .ok_or_else(|| RpcError::new(ErrorCode::Internal, "the pre-commit check is unavailable"))?;
    let raw = raw.unwrap_or(Value::Null);
    let state = state.clone();
    let method = method.to_owned();
    tokio::task::spawn_blocking(move || match method.as_str() {
        "secret_hook.status" => {
            only_keys(&raw, &[])?;
            hooks.status().map_err(failed)
        }
        "secret_hook.set" => {
            only_keys(&raw, &["enabled"])?;
            let enabled = raw["enabled"].as_bool().ok_or_else(|| {
                RpcError::new(ErrorCode::InvalidParams, "enabled must be true or false")
            })?;
            hooks.update(&state, |store, _| {
                store.enabled = enabled;
                Ok(())
            })
        }
        "project.secret_hook.set" => {
            only_keys(&raw, &["project_id", "enabled"])?;
            let id = raw["project_id"]
                .as_str()
                .filter(|v| !v.trim().is_empty())
                .ok_or_else(|| RpcError::new(ErrorCode::InvalidParams, "project_id is required"))?;
            let enabled = match raw.get("enabled") {
                Some(Value::Bool(b)) => Some(*b),
                Some(Value::Null) => None,
                _ => {
                    return Err(RpcError::new(
                        ErrorCode::InvalidParams,
                        "enabled must be true, false or null",
                    ))
                }
            };
            hooks.update(&state, |store, projects| {
                if !projects.iter().any(|(project, _)| project == id) {
                    return Err(RpcError::new(ErrorCode::NotFound, "Unknown project"));
                }
                store.projects.entry(id.to_owned()).or_default().enabled = enabled;
                Ok(())
            })
        }
        _ => Err(RpcError::new(ErrorCode::MethodNotFound, "unknown method")),
    })
    .await
    .map_err(|_| RpcError::new(ErrorCode::Internal, "pre-commit check task failed"))?
}

/// Reconcile all registered projects on open and after a project is added, initialized
/// or removed. Re-read the registry under the lock so background jobs can't replay stale lists.
pub(crate) fn sync_projects(state: &Arc<ServerState>) {
    let Some(hooks) = state.secret_hooks.clone() else {
        return;
    };
    let state = state.clone();
    tokio::task::spawn_blocking(move || {
        if hooks.update(&state, |_, _| Ok(())).is_err() {
            tracing::warn!("pre-commit secret checks were not synced");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn status_waits_for_the_store_writer() -> tamma_git::Result<()> {
        let dir = tempfile::tempdir()?;
        let hooks = SecretHooks::new(dir.path(), None);
        let writing = hooks.guard();
        std::thread::scope(|scope| {
            let (started, ready) = mpsc::channel();
            let (finished, result) = mpsc::channel();
            let service = &hooks;
            scope.spawn(move || {
                let _ = started.send(());
                let _ = finished.send(service.status());
            });
            assert!(ready.recv_timeout(Duration::from_secs(2)).is_ok());
            let early = result.recv_timeout(Duration::from_millis(100));
            let store = Store {
                enabled: false,
                ..Store::default()
            };
            store.save(&hooks.store_path)?;
            drop(writing);
            assert!(matches!(early, Err(mpsc::RecvTimeoutError::Timeout)));
            if let Ok(Ok(status)) = result.recv_timeout(Duration::from_secs(2)) {
                assert_eq!(status["enabled"], false);
            } else {
                panic!("status did not publish the settings after the write");
            }
            Ok(())
        })
    }
}
