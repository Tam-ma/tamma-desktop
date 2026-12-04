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

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tamma_core::ErrorCode;
use tamma_git::secret_hook::{self, HookMode, InstallOutcome, Store};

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

    /// Puts the hook in `project_id`'s folder, or takes it out, as its switches say.
    pub fn sync(&self, project_id: &str, folder: &Path) -> tamma_git::Result<()> {
        let _one = self.guard();
        let mut store = self.load()?;
        self.sync_one(&mut store, project_id, folder);
        store.save(&self.store_path)
    }

    fn sync_one(&self, store: &mut Store, project_id: &str, folder: &Path) {
        let enabled = store.effective(project_id);
        let entry = store.projects.entry(project_id.to_owned()).or_default();
        entry.reason = None;
        if !enabled {
            entry.state = Some(Self::take_out(entry).to_owned());
            return;
        }
        let Some(cli) = &self.cli else {
            entry.state = Some("refused".into());
            entry.reason = Some(secret_hook::Refusal::CliUnavailable.code().into());
            return;
        };
        let Ok(git) = tamma_git::Git::system() else {
            entry.state = Some("no-git".into());
            return;
        };
        match secret_hook::install(&git, folder, cli, entry.install.as_ref()) {
            Ok(InstallOutcome::Installed(record) | InstallOutcome::Unchanged(record)) => {
                // The repository moved its hook somewhere else: take the old one out.
                if let Some(old) = entry.install.take() {
                    if old.hook_path != record.hook_path {
                        let _ = secret_hook::remove(&old);
                    }
                }
                entry.state = Some(
                    match record.mode {
                        HookMode::Created => "installed",
                        HookMode::Chained => "chained",
                    }
                    .into(),
                );
                entry.install = Some(record);
            }
            // What was installed earlier stays recorded, so it can still be removed.
            Ok(InstallOutcome::Refused(refusal)) => {
                entry.state = Some("refused".into());
                entry.reason = Some(refusal.code().into());
            }
            Err(e) if e.stable_code() == Some(tamma_git::error::NOT_A_REPOSITORY_CODE) => {
                entry.state = Some("no-git".into());
            }
            Err(_) => entry.state = Some("failed".into()),
        }
        tracing::debug!(
            state = entry.state.as_deref().unwrap_or(""),
            reason = entry.reason.as_deref().unwrap_or(""),
            "pre-commit secret check synced"
        );
    }

    /// Removes what Tamma installed; `off`, or `failed` when it couldn't (kept to try again).
    fn take_out(entry: &mut secret_hook::ProjectHook) -> &'static str {
        let Some(record) = &entry.install else {
            return "off";
        };
        match secret_hook::remove(record) {
            Ok(_) => {
                entry.install = None;
                "off"
            }
            Err(_) => "failed",
        }
    }

    /// `project.remove`: the hook comes out and the project's entry is dropped.
    pub fn forget(&self, project_id: &str) -> tamma_git::Result<()> {
        let _one = self.guard();
        let mut store = self.load()?;
        let Some(mut entry) = store.projects.remove(project_id) else {
            return Ok(());
        };
        if Self::take_out(&mut entry) == "failed" {
            store.projects.insert(project_id.to_owned(), entry);
        }
        store.save(&self.store_path)
    }

    /// Every registered project, as the daemon opens them; entries of projects that are no
    /// longer registered are removed.
    pub fn sweep(&self, projects: &[(String, PathBuf)]) -> tamma_git::Result<()> {
        let _one = self.guard();
        let mut store = self.load()?;
        let gone: Vec<String> = store
            .projects
            .keys()
            .filter(|id| !projects.iter().any(|(p, _)| p == *id))
            .cloned()
            .collect();
        for id in gone {
            if let Some(mut entry) = store.projects.remove(&id) {
                if Self::take_out(&mut entry) == "failed" {
                    store.projects.insert(id, entry);
                }
            }
        }
        for (id, folder) in projects {
            self.sync_one(&mut store, id, folder);
        }
        store.save(&self.store_path)
    }

    /// The global switch and each project's state: codes only, never a path.
    pub fn status(&self) -> tamma_git::Result<Value> {
        let store = self.load()?;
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
        Ok(json!({"enabled": store.enabled, "projects": projects}))
    }

    /// The global switch; every registered project follows (unless it has its own).
    pub fn set_global(
        &self,
        enabled: bool,
        projects: &[(String, PathBuf)],
    ) -> tamma_git::Result<()> {
        {
            let _one = self.guard();
            let mut store = self.load()?;
            store.enabled = enabled;
            store.save(&self.store_path)?;
        }
        self.sweep(projects)
    }

    /// One project's own switch (`None` follows the global one again).
    pub fn set_project(
        &self,
        project_id: &str,
        folder: &Path,
        enabled: Option<bool>,
    ) -> tamma_git::Result<()> {
        let _one = self.guard();
        let mut store = self.load()?;
        store
            .projects
            .entry(project_id.to_owned())
            .or_default()
            .enabled = enabled;
        self.sync_one(&mut store, project_id, folder);
        store.save(&self.store_path)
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
            let projects = registered(&state)?;
            hooks.set_global(enabled, &projects).map_err(failed)?;
            hooks.status().map_err(failed)
        }
        "project.secret_hook.set" => {
            only_keys(&raw, &["project_id", "enabled"])?;
            let id = raw["project_id"]
                .as_str()
                .filter(|v| !v.trim().is_empty())
                .ok_or_else(|| RpcError::new(ErrorCode::InvalidParams, "project_id is required"))?;
            let enabled = match &raw["enabled"] {
                Value::Bool(b) => Some(*b),
                Value::Null => None,
                _ => {
                    return Err(RpcError::new(
                        ErrorCode::InvalidParams,
                        "enabled must be true, false or null",
                    ))
                }
            };
            let (_, folder) = registered(&state)?
                .into_iter()
                .find(|(p, _)| p == id)
                .ok_or_else(|| RpcError::new(ErrorCode::NotFound, "Unknown project"))?;
            hooks.set_project(id, &folder, enabled).map_err(failed)?;
            hooks.status().map_err(failed)
        }
        _ => Err(RpcError::new(ErrorCode::MethodNotFound, "unknown method")),
    })
    .await
    .map_err(|_| RpcError::new(ErrorCode::Internal, "pre-commit check task failed"))?
}

/// After a project change: install in a new (or newly Git) project, remove from a removed one.
pub(crate) fn after_project_change(
    state: &Arc<ServerState>,
    method: &str,
    result: &Value,
    removed: Option<String>,
) {
    let Some(hooks) = state.secret_hooks.clone() else {
        return;
    };
    match method {
        "project.add" | "project.git_init" => {
            let Some(id) = result["project_id"].as_str().map(str::to_owned) else {
                return;
            };
            let state = state.clone();
            tokio::task::spawn_blocking(move || {
                let Ok(projects) = registered(&state) else {
                    return;
                };
                if let Some((_, folder)) = projects.into_iter().find(|(p, _)| *p == id) {
                    if let Err(e) = hooks.sync(&id, &folder) {
                        tracing::warn!(
                            code = e.stable_code().unwrap_or("io"),
                            "pre-commit secret check was not installed"
                        );
                    }
                }
            });
        }
        "project.remove" => {
            let Some(id) = removed else {
                return;
            };
            tokio::task::spawn_blocking(move || {
                if let Err(e) = hooks.forget(&id) {
                    tracing::warn!(
                        code = e.stable_code().unwrap_or("io"),
                        "pre-commit secret check was not removed"
                    );
                }
            });
        }
        _ => {}
    }
}

/// At start: every registered project gets (or keeps, or loses) the hook.
pub(crate) fn open_projects(state: &Arc<ServerState>) {
    let Some(hooks) = state.secret_hooks.clone() else {
        return;
    };
    let state = state.clone();
    tokio::task::spawn_blocking(move || {
        let Ok(projects) = registered(&state) else {
            return;
        };
        if let Err(e) = hooks.sweep(&projects) {
            tracing::warn!(
                code = e.stable_code().unwrap_or("io"),
                "pre-commit secret checks were not synced"
            );
        }
    });
}
