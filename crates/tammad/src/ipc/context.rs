//! IPC handlers and daemon bridges for Store B (`tamma-context`):
//! - `context.search`  — FTS5 full-text search across one or all projects
//! - `context.recall`  — tiered multi-provider session/thread chain recovery
//! - `context.project` — incremental materialized projections (`context-snapshot`, `decisions`,
//!   `files-touched`, `timeline`, `summary`)
//! - `context.reindex` — rebuild FTS5 search index from immutable segment files on disk
//! - `context.threads` — list recorded context threads for a project

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{json, Value};
use tamma_context::{
    ContextError, ContextHandle, ProjectionKind, RecallQuery, SearchQuery, ThreadKey, TurnOutput,
};
use tamma_core::ErrorCode;
use tamma_providers::turns::{FinishedTurnSnapshot, TurnFinishedHook};
use tamma_workflows::error::{Result as WfResult, WorkflowError};
use tamma_workflows::tools::ContextSource;

use super::router::ServerState;
use super::rpc::RpcError;

pub(crate) fn handles(method: &str) -> bool {
    matches!(
        method,
        "context.search"
            | "context.recall"
            | "context.project"
            | "context.reindex"
            | "context.threads"
    )
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchParams {
    #[serde(default)]
    project_id: Option<String>,
    query: String,
    #[serde(default)]
    all_projects: bool,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecallParams {
    project_id: String,
    #[serde(default)]
    thread_key: Option<String>,
    #[serde(default = "default_true")]
    include_parent: bool,
    #[serde(default = "default_markdown")]
    format: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectParams {
    project_id: String,
    thread_key: String,
    kind: String,
    #[serde(default)]
    rebuild: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReindexParams {
    #[serde(default)]
    project_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ThreadsParams {
    project_id: String,
    #[serde(default)]
    limit: Option<usize>,
}

fn default_true() -> bool {
    true
}

fn default_markdown() -> String {
    "markdown".to_owned()
}

fn parse<T: serde::de::DeserializeOwned>(raw: Option<Value>) -> Result<T, RpcError> {
    serde_json::from_value(raw.unwrap_or_else(|| json!({})))
        .map_err(|e| RpcError::new(ErrorCode::InvalidParams, format!("invalid params: {e}")))
}

fn map_err(e: ContextError) -> RpcError {
    match e {
        ContextError::Invalid(m) => RpcError::new(ErrorCode::InvalidParams, m),
        ContextError::NotFound => RpcError::new(ErrorCode::NotFound, "context record not found"),
        ContextError::Busy => RpcError::new(ErrorCode::Overloaded, "context store busy"),
        other => RpcError::new(ErrorCode::Internal, other.to_string()),
    }
}

pub(crate) async fn dispatch(
    state: &Arc<ServerState>,
    method: &str,
    raw: Option<Value>,
) -> Result<Value, RpcError> {
    let ctx = state
        .context
        .as_ref()
        .ok_or_else(|| RpcError::new(ErrorCode::Internal, "context store unavailable"))?;
    match method {
        "context.search" => {
            let p: SearchParams = parse(raw)?;
            let query = p.query.trim().to_owned();
            if query.is_empty() {
                return Ok(json!({"hits": []}));
            }
            let project_id = if p.all_projects {
                None
            } else {
                let pid = p
                    .project_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        RpcError::new(
                            ErrorCode::InvalidParams,
                            "project_id is required unless all_projects is true",
                        )
                    })?;
                Some(pid.to_owned())
            };
            let hits = ctx
                .search(SearchQuery {
                    project_id,
                    query,
                    limit: p.limit.unwrap_or(20).clamp(1, 100),
                })
                .await
                .map_err(map_err)?;
            Ok(json!({ "hits": hits }))
        }
        "context.recall" => {
            let p: RecallParams = parse(raw)?;
            let res = ctx
                .recall(RecallQuery {
                    project_id: p.project_id,
                    thread_key: p.thread_key,
                    include_parent: p.include_parent,
                    format: p.format,
                })
                .await
                .map_err(map_err)?;
            serde_json::to_value(res).map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))
        }
        "context.project" => {
            let p: ProjectParams = parse(raw)?;
            let kind = ProjectionKind::parse(&p.kind).ok_or_else(|| {
                RpcError::new(
                    ErrorCode::InvalidParams,
                    "kind must be context-snapshot, decisions, files-touched, timeline, or summary",
                )
            })?;
            let key = parse_thread_key(&p.thread_key)?;
            ctx.project(&p.project_id, key, kind, p.rebuild)
                .await
                .map_err(map_err)
        }
        "context.reindex" => {
            let p: ReindexParams = parse(raw)?;
            let report = ctx
                .reindex(p.project_id.as_deref())
                .await
                .map_err(map_err)?;
            serde_json::to_value(report)
                .map_err(|e| RpcError::new(ErrorCode::Internal, e.to_string()))
        }
        "context.threads" => {
            let p: ThreadsParams = parse(raw)?;
            let threads = ctx
                .list_threads(&p.project_id, p.limit.unwrap_or(50).clamp(1, 200))
                .await
                .map_err(map_err)?;
            Ok(json!({ "threads": threads }))
        }
        _ => Err(RpcError::new(
            ErrorCode::InvalidParams,
            format!("unknown context method `{method}`"),
        )),
    }
}

fn parse_thread_key(raw: &str) -> Result<ThreadKey, RpcError> {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("t:") {
        Ok(ThreadKey::thread(rest))
    } else if let Some(rest) = trimmed.strip_prefix("w:") {
        if let Some((wf, stage)) = rest.split_once(':') {
            Ok(ThreadKey::stage(wf, stage))
        } else {
            Ok(ThreadKey::workflow(rest))
        }
    } else if !trimmed.is_empty() {
        Ok(ThreadKey::thread(trimmed))
    } else {
        Err(RpcError::new(
            ErrorCode::InvalidParams,
            "thread_key must not be empty",
        ))
    }
}

/// Bridges `ActiveTurnRegistry::finish` -> Store B (`tamma-context`) so every finished turn
/// across every provider is durably stored in append-only segments and indexed in FTS5.
pub(crate) fn turn_finished_hook(
    ctx: Arc<ContextHandle>,
    rt: tokio::runtime::Handle,
) -> TurnFinishedHook {
    Arc::new(move |snap: FinishedTurnSnapshot| {
        let ctx = ctx.clone();
        rt.spawn(async move {
            let key = match (&snap.sub_thread_id, &snap.stage_id) {
                (Some(sub), _) if !sub.is_empty() => ThreadKey::thread(sub),
                (_, Some(stage)) if !stage.is_empty() => {
                    ThreadKey::stage(&snap.workflow_id, stage)
                }
                _ => ThreadKey::workflow(&snap.workflow_id),
            };
            // Avoid duplicating `output` inside `result`: keep structured metadata only.
            let mut result_meta = snap.result;
            if let Some(obj) = result_meta.as_object_mut() {
                obj.remove("output");
                if let Some(nested) = obj.get_mut("result").and_then(Value::as_object_mut) {
                    nested.remove("output");
                }
            }
            let mut out = TurnOutput::new(
                snap.project_id.as_deref(),
                key,
                json!({
                    "prompt": snap.prompt,
                    "output": snap.output,
                    "status": snap.status,
                    "role": snap.role,
                    "tool_calls": snap.tool_calls,
                    "result": result_meta,
                }),
            );
            out.workflow_id = Some(snap.workflow_id);
            out.thread_id = snap.sub_thread_id;
            out.stage_id = snap.stage_id;
            out.turn_id = Some(snap.turn_id.clone());
            out.provider_instance_id = snap.provider_instance_id;
            out.model = snap.model;
            out.worktree = snap.cwd;
            if let Err(e) = ctx.submit_turn_output(out).await {
                tracing::debug!(turn_id = %snap.turn_id, error = %e, "could not store finished turn in context store");
            }
        });
    })
}

/// Read-only `Workflows` port serving `context.search`, `context.recall`, and handoff enrichment.
#[derive(Debug)]
pub(crate) struct DaemonContextSource {
    ctx: Arc<ContextHandle>,
    rt: tokio::runtime::Handle,
}

impl DaemonContextSource {
    pub(crate) fn new(ctx: Arc<ContextHandle>, rt: tokio::runtime::Handle) -> Self {
        Self { ctx, rt }
    }

    fn run_blocking<F>(&self, fut: F) -> F::Output
    where
        F: std::future::Future + Send,
        F::Output: Send,
    {
        match tokio::runtime::Handle::try_current() {
            Ok(handle)
                if matches!(
                    handle.runtime_flavor(),
                    tokio::runtime::RuntimeFlavor::MultiThread
                ) =>
            {
                tokio::task::block_in_place(|| self.rt.block_on(fut))
            }
            Ok(_) => std::thread::scope(|s| {
                s.spawn(|| self.rt.block_on(fut))
                    .join()
                    .unwrap_or_else(|e| std::panic::resume_unwind(e))
            }),
            Err(_) => self.rt.block_on(fut),
        }
    }
}

impl ContextSource for DaemonContextSource {
    fn search(&self, project_id: Option<&str>, query: &str, limit: usize) -> WfResult<Value> {
        let q = SearchQuery {
            project_id: project_id.map(str::to_owned),
            query: query.to_owned(),
            limit,
        };
        let hits = self
            .run_blocking(self.ctx.search(q))
            .map_err(|e| WorkflowError::internal(format!("context search failed: {e}")))?;
        Ok(json!({ "hits": hits }))
    }

    fn recall(
        &self,
        project_id: &str,
        thread_key: Option<&str>,
        include_parent: bool,
        format: &str,
    ) -> WfResult<Value> {
        let q = RecallQuery {
            project_id: project_id.to_owned(),
            thread_key: thread_key.map(str::to_owned),
            include_parent,
            format: format.to_owned(),
        };
        let res = self
            .run_blocking(self.ctx.recall(q))
            .map_err(|e| WorkflowError::internal(format!("context recall failed: {e}")))?;
        serde_json::to_value(res).map_err(|e| WorkflowError::internal(e.to_string()))
    }
}
