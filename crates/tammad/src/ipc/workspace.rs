//! `worktree.*` JSON-RPC methods (D2-3).
//!
//! Git work runs on blocking threads under the per-repository lock owned by
//! [`tamma_git::Workspace`]. Lifecycle facts are appended to the event store as bounded
//! `WORKTREE.*` / `CHECKPOINT.*` events (refs, OIDs and attribution status — never file
//! contents).

use std::path::PathBuf;
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{json, Value};
use tamma_core::{ErrorCode, EventType, NewEvent};
use tamma_git::diff::{DiffCursor, Layout};
use tamma_git::{
    CheckoutMode, CreateRequest, DiffRequest, GitError, IntegrationMode, RemoveOptions,
    RestoreRequest, TurnCheckpoint, Workspace, WorktreeRecord,
};
use tamma_store::{AppendRequest, Store};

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
    let Ok(ty) = EventType::parse(event_type) else {
        return;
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
    if let Err(e) = store.append(AppendRequest::events(vec![event])) {
        tracing::warn!(error = %e, event_type, "failed to record lifecycle event");
    }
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

fn checkpoint_payload(cp: &TurnCheckpoint) -> Value {
    json!({
        "checkpoint_id": cp.checkpoint_id,
        "worktree_id": cp.worktree_id,
        "run_id": cp.run_id,
        "turn_id": cp.turn_id,
        "state": cp.state,
        "before": {"head": cp.before.head, "tree": cp.before.tree, "commit": cp.before.commit},
        "after": cp.after.as_ref().map(|a| json!({"head": a.head, "tree": a.tree, "commit": a.commit})),
        "incoming_boundaries": cp.boundaries.iter().map(|b| json!({
            "target_ref": b.target_ref, "target_oid": b.target_oid, "conflicted": b.conflicted,
            "pre": b.pre.commit, "post": b.post.commit,
        })).collect::<Vec<_>>(),
        "attribution": cp.attribution,
        "skipped_files": cp.after.as_ref().unwrap_or(&cp.before).skipped.len(),
    })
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
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListParams {
    #[serde(default)]
    repo_path: Option<PathBuf>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoveParams {
    worktree_id: String,
    #[serde(default)]
    force: bool,
    #[serde(default)]
    expected_generation: Option<u64>,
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
        "worktree.list" => {
            let p: ListParams = params(raw)?;
            let list = on_workspace(state, move |ws| ws.list(p.repo_path.as_deref())).await?;
            Ok(json!({"worktrees": list}))
        }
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

async fn create(state: &Arc<ServerState>, p: CreateParams) -> Result<Value, RpcError> {
    let req = CreateRequest {
        repo_path: p.repo_path,
        workflow_id: p.workflow_id,
        base_ref: p.base_ref,
        mode: p.mode,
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
    let opts = RemoveOptions {
        force: p.force,
        expected_generation: p.expected_generation,
    };
    let result = on_workspace(state, move |ws| ws.remove(&id, &opts)).await;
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
                checkpoint_payload(cp),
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
