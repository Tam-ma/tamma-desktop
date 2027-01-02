//! `worktree.*` JSON-RPC methods (D2-3).
//!
//! Git work runs on blocking threads under the per-repository lock owned by
//! [`tamma_git::Workspace`]. Lifecycle facts are appended to the event store as bounded
//! `WORKTREE.*` / `CHECKPOINT.*` events (refs, OIDs and attribution status — never file
//! contents).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tamma_core::{ErrorCode, EventType, NewEvent};
use tamma_git::diff::{DiffCursor, Layout};
use tamma_git::{
    CheckoutMode, CreateRequest, DepsRetryResult, DiffRequest, GitError, IntegrationMode,
    RepoIdentity, RestoreRequest, TurnCheckpoint, Workspace, WorktreeRecord,
};
use tamma_store::{AppendRequest, Store};
use tamma_workflows::orch_tools::PersonRemoval;

use super::router::{params, ServerState};
use super::rpc::RpcError;

pub(crate) fn git_error(e: GitError) -> RpcError {
    let message = if e.is_client_facing() {
        e.to_string()
    } else {
        tracing::error!(error = %e, "workspace failure");
        "internal workspace error".to_owned()
    };
    let err = RpcError::new(e.code(), message);
    match e.data() {
        Some(data) => err.with_data(data),
        None => err,
    }
}

async fn on_workspace<T, F>(state: &Arc<ServerState>, f: F) -> Result<T, RpcError>
where
    T: Send + 'static,
    F: FnOnce(&Workspace) -> Result<T, GitError> + Send + 'static,
{
    let ws = state.workspace.clone().ok_or_else(|| {
        RpcError::new(
            ErrorCode::Internal,
            "Git workspaces are unavailable: system git was not found at daemon start",
        )
    })?;
    match tokio::task::spawn_blocking(move || f(&ws)).await {
        Ok(r) => r.map_err(git_error),
        Err(_) => Err(RpcError::new(ErrorCode::Internal, "workspace task failed")),
    }
}

/// Appends one bounded lifecycle event; failures are logged, never surfaced to the caller
/// (the Git effect already happened and the registry is authoritative for it).
pub(crate) fn record(store: &Store, event_type: &str, payload: Value, tags: &[(&str, &str)]) {
    if let Err(e) = try_record(store, event_type, payload, tags) {
        tracing::warn!(error = %e, event_type, "failed to record lifecycle event");
    }
}

/// [`record`], saying whether the store took the event. An event type the store does not know
/// is skipped (`Ok`), as `record` skips it.
pub(crate) fn try_record(
    store: &Store,
    event_type: &str,
    payload: Value,
    tags: &[(&str, &str)],
) -> Result<(), String> {
    try_record_as(store, None, event_type, payload, tags)
}

/// [`try_record`] as `command`: the store keeps the command's receipt, and the same command
/// appended again is not stored twice.
pub(crate) fn try_record_as(
    store: &Store,
    command: Option<tamma_store::CommandIdentity>,
    event_type: &str,
    payload: Value,
    tags: &[(&str, &str)],
) -> Result<(), String> {
    let Ok(ty) = EventType::parse(event_type) else {
        return Ok(());
    };
    let mut event = NewEvent::new(ty, payload);
    for (k, v) in tags {
        if v.is_empty() {
            continue;
        }
        match event.clone().with_tag(k, v) {
            Ok(e) => event = e,
            Err(e) => tracing::debug!(error = %e, "skipping invalid tag"),
        }
    }
    let mut request = AppendRequest::events(vec![event]);
    request.command = command;
    store.append(request).map(|_| ()).map_err(|e| e.to_string())
}

async fn record_async(
    state: &Arc<ServerState>,
    ty: &'static str,
    payload: Value,
    tags: Vec<(&'static str, String)>,
) {
    let store = state.store.clone();
    let _ = tokio::task::spawn_blocking(move || {
        let tags: Vec<(&str, &str)> = tags.iter().map(|(k, v)| (*k, v.as_str())).collect();
        record(&store, ty, payload, &tags);
    })
    .await;
}

fn worktree_tags(w: &WorktreeRecord) -> Vec<(&'static str, String)> {
    vec![
        ("repoId", w.repo_id.clone()),
        ("workflowId", w.workflow_id.clone()),
        ("worktreeId", w.worktree_id.clone()),
    ]
}

fn checkpoint_tags(cp: &TurnCheckpoint, w: Option<&WorktreeRecord>) -> Vec<(&'static str, String)> {
    let mut tags = vec![
        ("worktreeId", cp.worktree_id.clone()),
        ("checkpointId", cp.checkpoint_id.clone()),
        ("turnId", cp.turn_id.clone()),
    ];
    if let Some(w) = w {
        tags.push(("repoId", w.repo_id.clone()));
        tags.push(("workflowId", w.workflow_id.clone()));
    }
    tags
}

fn to_value<T: serde::Serialize>(v: &T) -> Result<Value, RpcError> {
    serde_json::to_value(v).map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateParams {
    repo_path: PathBuf,
    workflow_id: String,
    base_ref: String,
    #[serde(default)]
    mode: CheckoutMode,
    #[serde(default)]
    start_from_origin: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListParams {
    #[serde(default)]
    repo_path: Option<PathBuf>,
    /// Also report dirty, ahead/behind and disk size. These cost a `git status`, a `rev-list`
    /// and a folder walk per worktree, so only the Settings list asks for them.
    #[serde(default)]
    include_status: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoveParams {
    worktree_id: String,
    #[serde(default)]
    force: bool,
    /// The token of the refusal that named what goes; `force` counts only with it.
    #[serde(default)]
    seen: Option<String>,
    #[serde(default)]
    expected_generation: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DepsRetryParams {
    worktree_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Begin,
    End,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckpointParams {
    worktree_id: String,
    phase: Phase,
    #[serde(default)]
    run_id: Option<String>,
    #[serde(default)]
    turn_id: Option<String>,
    #[serde(default)]
    checkpoint_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct IntegrateParams {
    checkpoint_id: String,
    target_ref: String,
    #[serde(default)]
    mode: IntegrationMode,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DiffParams {
    #[serde(default)]
    checkpoint_id: Option<String>,
    #[serde(default)]
    worktree_id: Option<String>,
    #[serde(default)]
    turn_id: Option<String>,
    #[serde(default)]
    cursor: Option<DiffCursor>,
    #[serde(default)]
    max_rows: Option<usize>,
    #[serde(default)]
    layout: Layout,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RestoreParams {
    checkpoint_id: String,
    expected_generation: u64,
    #[serde(default)]
    require_provider_rollback: bool,
    #[serde(default)]
    provider_rollback_supported: bool,
}

pub(crate) async fn dispatch(
    state: &Arc<ServerState>,
    method: &str,
    raw: Option<Value>,
) -> Result<Value, RpcError> {
    match method {
        "worktree.create" => create(state, params(raw)?).await,
        "worktree.list" => list(state, params(raw)?).await,
        "worktree.deps_retry" => deps_retry(state, params(raw)?).await,
        "worktree.remove" => remove(state, params(raw)?).await,
        "worktree.reconcile" => {
            let result = on_workspace(state, |ws| ws.reconcile()).await;
            let ty = if result.is_ok() {
                "WORKTREE.RECONCILE.SUCCEEDED"
            } else {
                "WORKTREE.RECONCILE.FAILED"
            };
            let payload = match &result {
                Ok(r) => to_value(r)?,
                Err(e) => json!({"error": e.message}),
            };
            record_async(state, ty, payload, Vec::new()).await;
            Ok(json!({"report": result?}))
        }
        "worktree.checkpoint" => checkpoint(state, params(raw)?).await,
        "worktree.integrate" => {
            let p: IntegrateParams = params(raw)?;
            let cp = on_workspace(state, move |ws| {
                ws.integrate(&p.checkpoint_id, &p.target_ref, p.mode)
            })
            .await?;
            Ok(json!({"checkpoint": cp}))
        }
        "worktree.diff" => {
            let p: DiffParams = params(raw)?;
            let page = on_workspace(state, move |ws| {
                let checkpoint_id = match (p.checkpoint_id, p.worktree_id, p.turn_id) {
                    (Some(id), _, _) => id,
                    (None, Some(w), Some(t)) => ws.checkpoint_for_turn(&w, &t)?.checkpoint_id,
                    _ => {
                        return Err(GitError::InvalidId(
                            "pass checkpoint_id, or worktree_id and turn_id".into(),
                        ))
                    }
                };
                ws.turn_diff(
                    &checkpoint_id,
                    &DiffRequest {
                        cursor: p.cursor,
                        max_rows: p.max_rows,
                        layout: p.layout,
                    },
                )
            })
            .await?;
            to_value(&page)
        }
        "worktree.restore" => restore(state, params(raw)?).await,
        other => Err(RpcError::new(
            ErrorCode::MethodNotFound,
            format!("unknown method `{other}`"),
        )),
    }
}

#[derive(Debug, Serialize)]
struct WorktreeListItem {
    #[serde(flatten)]
    record: WorktreeRecord,
    dirty: Option<bool>,
    ahead: Option<u64>,
    behind: Option<u64>,
    size_bytes: Option<u64>,
    size_approximate: Option<bool>,
    project_id: Option<String>,
    thread_id: Option<String>,
    run_id: Option<String>,
    pr_number: Option<u64>,
    pr_url: Option<String>,
}

async fn list(state: &Arc<ServerState>, p: ListParams) -> Result<Value, RpcError> {
    let threads = state.threads.clone();
    let workflows = state.workflows.clone();
    let connectors = state.connectors.clone();
    let items = on_workspace(state, move |ws| {
        let records = ws.list(p.repo_path.as_deref())?;
        if records.is_empty() {
            return Ok(Vec::new());
        }
        let mut repo_to_project: HashMap<String, String> = HashMap::new();
        if let Some(t) = &threads {
            if let Ok(folders) = t.project_folders() {
                for (id, _name, path) in folders {
                    if let Ok(identity) = RepoIdentity::discover(ws.git(), Path::new(&path)) {
                        repo_to_project.entry(identity.repo_id).or_insert(id);
                    }
                }
            }
        }
        let mut out = Vec::with_capacity(records.len());
        for record in records {
            let status = if p.include_status {
                ws.status(&record)
            } else {
                tamma_git::WorktreeStatus::default()
            };
            let thread_link = threads.as_ref().and_then(|t| {
                t.worktree_link(&record.worktree_id, &record.workflow_id)
                    .ok()
                    .flatten()
            });
            let mut workflow_link = workflows
                .as_ref()
                .and_then(|w| w.worktree_link(&record.workflow_id).ok().flatten());
            if workflow_link.is_none() {
                if let Some(root_wf) = thread_link
                    .as_ref()
                    .and_then(|t| t.root_workflow_id.as_deref())
                {
                    workflow_link = workflows
                        .as_ref()
                        .and_then(|w| w.worktree_link(root_wf).ok().flatten());
                }
            }

            let thread_id = thread_link.as_ref().map(|t| t.thread_id.clone());
            let run_id = workflow_link
                .as_ref()
                .map(|w| w.run_id.clone())
                .or_else(|| {
                    thread_link
                        .as_ref()
                        .and_then(|t| t.root_workflow_id.clone())
                });
            let project_id = thread_link
                .as_ref()
                .and_then(|t| t.project_id.clone())
                .or_else(|| workflow_link.as_ref().and_then(|w| w.project_id.clone()))
                .or_else(|| repo_to_project.get(&record.repo_id).cloned());

            let (mut pr_number, mut pr_url) = workflow_link
                .as_ref()
                .map(|w| (w.pr_number, w.pr_url.clone()))
                .unwrap_or((None, None));
            if pr_number.is_none() && pr_url.is_none() {
                if let (Some(c), Some(branch)) = (&connectors, record.branch.as_deref()) {
                    if let Ok(Some(pr)) = c.cached_pr_for_branch(branch) {
                        pr_number = Some(pr.number);
                        pr_url = (!pr.url.is_empty()).then_some(pr.url);
                    }
                }
            }

            out.push(WorktreeListItem {
                record,
                dirty: status.dirty,
                ahead: status.ahead,
                behind: status.behind,
                size_bytes: status.size_bytes,
                size_approximate: status.size_approximate,
                project_id,
                thread_id,
                run_id,
                pr_number,
                pr_url,
            });
        }
        Ok(out)
    })
    .await?;
    Ok(json!({"worktrees": items}))
}

async fn deps_retry(state: &Arc<ServerState>, p: DepsRetryParams) -> Result<Value, RpcError> {
    let id = p.worktree_id;
    match on_workspace(state, move |ws| ws.retry_deps_install(&id)).await? {
        DepsRetryResult::Started(deps) => Ok(json!({"deps": deps})),
        DepsRetryResult::PolicyRequired { action_id } => Err(RpcError::new(
            ErrorCode::Conflict,
            format!(
                "dependency install ({action_id}) requires approval under the current automation level"
            ),
        )
        .with_data(json!({
            "code": "DEPS.APPROVAL_REQUIRED",
            "action_id": action_id,
        }))),
    }
}

async fn create(state: &Arc<ServerState>, p: CreateParams) -> Result<Value, RpcError> {
    let req = CreateRequest {
        repo_path: p.repo_path,
        workflow_id: p.workflow_id,
        base_ref: p.base_ref,
        mode: p.mode,
        start_from_origin: p.start_from_origin,
    };
    record_async(
        state,
        "WORKTREE.CREATE.REQUESTED",
        json!({"workflow_id": req.workflow_id, "requested_base_ref": req.base_ref, "mode": req.mode}),
        vec![("workflowId", req.workflow_id.clone())],
    )
    .await;
    let workflow_id = req.workflow_id.clone();
    let requested = req.base_ref.clone();
    match on_workspace(state, move |ws| ws.create(&req)).await {
        Ok(rec) => {
            record_async(
                state,
                "WORKTREE.CREATE.SUCCEEDED",
                json!({
                    "worktree_id": rec.worktree_id,
                    "repo_id": rec.repo_id,
                    "workflow_id": rec.workflow_id,
                    "worktree_path": rec.worktree_path,
                    "branch": rec.branch,
                    "requested_base_ref": rec.requested_base_ref,
                    "resolved_base_ref": rec.resolved_base_ref,
                    "resolved_base_oid": rec.resolved_base_oid,
                    "generation": rec.generation,
                }),
                worktree_tags(&rec),
            )
            .await;
            Ok(json!({"worktree": rec}))
        }
        Err(e) => {
            record_async(
                state,
                "WORKTREE.CREATE.FAILED",
                json!({"workflow_id": workflow_id, "requested_base_ref": requested, "error": e.message}),
                vec![("workflowId", workflow_id.clone())],
            )
            .await;
            Err(e)
        }
    }
}

async fn remove(state: &Arc<ServerState>, p: RemoveParams) -> Result<Value, RpcError> {
    let id = p.worktree_id.clone();
    let before = {
        let id = id.clone();
        on_workspace(state, move |ws| ws.get(&id)).await?
    };
    let wf = state.workflows.clone().ok_or_else(|| {
        RpcError::new(
            ErrorCode::Internal,
            "Tamma can't tell whether a run still uses this working copy; nothing was removed",
        )
    })?;
    let result = on_workspace(state, move |ws| {
        wf.worktree_remove_by_person(ws, &id, p.force, p.seen.as_deref(), p.expected_generation)
    })
    .await
    .and_then(|removal| match removal {
        PersonRemoval::Removed(out) => Ok(out),
        PersonRemoval::RunNotFinished => Err(RpcError::new(
            ErrorCode::Conflict,
            "a run that is not finished still uses this working copy; nothing was removed",
        )
        .with_data(json!({"code": "WORKTREE.RUN_NOT_FINISHED"}))),
        // The names go to the person who called, never into the event below.
        PersonRemoval::Unsaved {
            unsaved,
            owner_known,
        } => Err(RpcError::new(
            ErrorCode::Conflict,
            if unsaved.unreadable {
                "this working copy can't be read, so nobody can say what would be lost; nothing was removed. Look at its folder first, then remove it yourself with `git worktree remove --force`"
            } else {
                "this working copy may hold unsaved work; nothing was removed. To remove it anyway, call again with `force` and `seen` set to this answer's token"
            },
        )
        .with_data(json!({
            "code": "WORKTREE.UNSAVED",
            "token": unsaved.token(),
            "files": unsaved.files,
            "commits": unsaved.commits,
            "loose_commits": unsaved.loose_commits,
            "repositories": unsaved.repositories,
            "ignored": unsaved.named_ignored(),
            "ignored_total": unsaved.ignored.len(),
            "unreadable": unsaved.unreadable,
            "owner_known": owner_known,
        }))),
    });
    let (ty, payload) = match &result {
        Ok(out) => ("WORKTREE.REMOVE.SUCCEEDED", to_value(out)?),
        Err(e) => (
            "WORKTREE.REMOVE.FAILED",
            json!({"worktree_id": before.worktree_id, "error": e.message}),
        ),
    };
    record_async(state, ty, payload, worktree_tags(&before)).await;
    Ok(json!({"removed": result?}))
}

async fn checkpoint(state: &Arc<ServerState>, p: CheckpointParams) -> Result<Value, RpcError> {
    let worktree_id = p.worktree_id.clone();
    let rec = {
        let id = worktree_id.clone();
        on_workspace(state, move |ws| ws.get(&id)).await?
    };
    let result = on_workspace(state, move |ws| match p.phase {
        Phase::Begin => {
            let run = p
                .run_id
                .ok_or_else(|| GitError::InvalidId("run_id is required to begin".into()))?;
            let turn = p
                .turn_id
                .ok_or_else(|| GitError::InvalidId("turn_id is required to begin".into()))?;
            ws.checkpoint_begin(&p.worktree_id, &run, &turn)
        }
        Phase::End => {
            let id = match (p.checkpoint_id, p.turn_id) {
                (Some(id), _) => id,
                (None, Some(turn)) => ws.checkpoint_for_turn(&p.worktree_id, &turn)?.checkpoint_id,
                (None, None) => {
                    return Err(GitError::InvalidId(
                        "checkpoint_id or turn_id is required to end".into(),
                    ))
                }
            };
            ws.checkpoint_end(&id)
        }
    })
    .await;
    match &result {
        Ok(cp) => {
            record_async(
                state,
                "CHECKPOINT.CAPTURE.SUCCEEDED",
                cp.event_payload(),
                checkpoint_tags(cp, Some(&rec)),
            )
            .await
        }
        Err(e) => {
            record_async(
                state,
                "CHECKPOINT.CAPTURE.FAILED",
                json!({"worktree_id": worktree_id, "error": e.message}),
                worktree_tags(&rec),
            )
            .await
        }
    }
    Ok(json!({"checkpoint": result?}))
}

async fn restore(state: &Arc<ServerState>, p: RestoreParams) -> Result<Value, RpcError> {
    let checkpoint_id = p.checkpoint_id.clone();
    let req = RestoreRequest {
        expected_generation: p.expected_generation,
        require_provider_rollback: p.require_provider_rollback,
        provider_rollback_supported: p.provider_rollback_supported,
    };
    let id = checkpoint_id.clone();
    let result = on_workspace(state, move |ws| ws.restore(&id, &req)).await;
    let (ty, payload) = match &result {
        Ok(out) => ("CHECKPOINT.RESTORE.SUCCEEDED", to_value(out)?),
        Err(e) => (
            "CHECKPOINT.RESTORE.FAILED",
            json!({"checkpoint_id": checkpoint_id, "error": e.message, "detail": e.data}),
        ),
    };
    record_async(
        state,
        ty,
        payload,
        vec![("checkpointId", checkpoint_id.clone())],
    )
    .await;
    Ok(json!({"restored": result?}))
}

#[cfg(all(test, unix))]
#[test]
fn an_unrepresentable_native_reconciliation_path_returns_an_rpc_error() {
    use std::os::unix::ffi::OsStringExt;
    let mut report = tamma_git::ReconcileReport::default();
    report
        .foreign_paths
        .push(std::ffi::OsString::from_vec(vec![0xff]).into());
    assert_eq!(
        to_value(&report).unwrap_err().kind(),
        Some(ErrorCode::Internal)
    );
    report.foreign_paths.clear();
    assert_eq!(to_value(&report).unwrap()["foreign_paths"], json!([]));
}
