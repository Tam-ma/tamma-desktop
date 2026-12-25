//! Unified orchestrator tool schemas, closed refusal codes, and uniform pagination.
//!
//! Every orchestrator tool — both the core built-ins and the Story D15-7 parity tools —
//! declares a closed JSON Schema (`additionalProperties: false`) whose properties match its
//! handler's `#[serde(deny_unknown_fields)]` arguments struct, uses uniform
//! `cursor`/`limit`/`next_cursor` paging where paginated, derives `project_id` strictly from
//! [`crate::tools::ToolCaller`], and reports refusals exclusively via [`RefusalCode`].

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tamma_core::ErrorCode;

use crate::error::{Result, WorkflowError};

/// Closed set of machine-readable refusal codes returned by orchestrator tools.
///
/// Every tool refusal — whether from argument validation, governance gating, path/project
/// safety, missing dependency pin, or missing local binary — carries one of these codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RefusalCode {
    InvalidArguments,
    UnknownTool,
    PolicyDenied,
    ApprovalRequired,
    CallerNotAllowed,
    ProjectScopeViolation,
    PathTraversal,
    UnpinnedDependency,
    SecretDetected,
    NotFound,
    BinaryMissing,
    CommandFailed,
    UpstreamUnavailable,
    InvalidInput,
    Conflict,
    IoError,
}

/// Exhaustive list of all closed refusal codes.
pub const ALL_REFUSAL_CODES: &[RefusalCode] = &[
    RefusalCode::InvalidArguments,
    RefusalCode::UnknownTool,
    RefusalCode::PolicyDenied,
    RefusalCode::ApprovalRequired,
    RefusalCode::CallerNotAllowed,
    RefusalCode::ProjectScopeViolation,
    RefusalCode::PathTraversal,
    RefusalCode::UnpinnedDependency,
    RefusalCode::SecretDetected,
    RefusalCode::NotFound,
    RefusalCode::BinaryMissing,
    RefusalCode::CommandFailed,
    RefusalCode::UpstreamUnavailable,
    RefusalCode::InvalidInput,
    RefusalCode::Conflict,
    RefusalCode::IoError,
];

impl RefusalCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            RefusalCode::InvalidArguments => "INVALID_ARGUMENTS",
            RefusalCode::UnknownTool => "UNKNOWN_TOOL",
            RefusalCode::PolicyDenied => "POLICY_DENIED",
            RefusalCode::ApprovalRequired => "APPROVAL_REQUIRED",
            RefusalCode::CallerNotAllowed => "CALLER_NOT_ALLOWED",
            RefusalCode::ProjectScopeViolation => "PROJECT_SCOPE_VIOLATION",
            RefusalCode::PathTraversal => "PATH_TRAVERSAL",
            RefusalCode::UnpinnedDependency => "UNPINNED_DEPENDENCY",
            RefusalCode::SecretDetected => "SECRET_DETECTED",
            RefusalCode::NotFound => "NOT_FOUND",
            RefusalCode::BinaryMissing => "BINARY_MISSING",
            RefusalCode::CommandFailed => "COMMAND_FAILED",
            RefusalCode::UpstreamUnavailable => "UPSTREAM_UNAVAILABLE",
            RefusalCode::InvalidInput => "INVALID_INPUT",
            RefusalCode::Conflict => "CONFLICT",
            RefusalCode::IoError => "IO_ERROR",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        ALL_REFUSAL_CODES
            .iter()
            .copied()
            .find(|c| c.as_str() == raw)
    }
}

/// Builds a typed `WorkflowError` carrying a closed [`RefusalCode`].
pub fn coded_error(
    code: RefusalCode,
    rpc_code: ErrorCode,
    message: impl Into<String>,
) -> WorkflowError {
    WorkflowError::coded(rpc_code, code.as_str(), message)
}

/// Builds a standardized domain refusal payload carrying a closed [`RefusalCode`].
pub fn refused_response(
    tool: &str,
    action_id: &str,
    decision_id: &str,
    code: RefusalCode,
    reason: impl Into<String>,
    detail: Option<Value>,
) -> Value {
    let mut obj = Map::new();
    obj.insert("tool".into(), json!(tool));
    obj.insert("action_id".into(), json!(action_id));
    obj.insert("decision_id".into(), json!(decision_id));
    obj.insert("status".into(), json!("refused"));
    obj.insert("code".into(), json!(code.as_str()));
    obj.insert("reason".into(), json!(reason.into()));
    if let Some(d) = detail {
        obj.insert("detail".into(), d);
    }
    Value::Object(obj)
}

/// Logical grouping of orchestrator tools matching FLOW-CATALOG §6.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolGroup {
    GitWorktrees,
    ForgeCi,
    SearchDocs,
    SupportOps,
    CloudInfra,
    OneShotText,
    CoreBuiltin,
    OrcControl,
}

impl ToolGroup {
    pub const fn as_str(self) -> &'static str {
        match self {
            ToolGroup::GitWorktrees => "git_worktrees",
            ToolGroup::ForgeCi => "forge_ci",
            ToolGroup::SearchDocs => "search_docs",
            ToolGroup::SupportOps => "support_ops",
            ToolGroup::CloudInfra => "cloud_infra",
            ToolGroup::OneShotText => "one_shot_text",
            ToolGroup::CoreBuiltin => "core_builtin",
            ToolGroup::OrcControl => "orc_control",
        }
    }
}

/// One registered orchestrator tool contract.
#[derive(Clone, Copy)]
pub struct OrchToolSpec {
    pub name: &'static str,
    pub group: ToolGroup,
    /// Canonical v2 Action Matrix ID (`action-matrix-v2.toml`).
    pub action_id: &'static str,
    pub read_only: bool,
    pub paginated: bool,
    pub step: &'static str,
    pub description: &'static str,
    pub schema: fn() -> Value,
}

impl std::fmt::Debug for OrchToolSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OrchToolSpec")
            .field("name", &self.name)
            .field("group", &self.group)
            .field("action_id", &self.action_id)
            .field("read_only", &self.read_only)
            .field("paginated", &self.paginated)
            .field("step", &self.step)
            .finish()
    }
}

/// Default and maximum page sizes for paginated orchestrator tools.
pub const DEFAULT_PAGE_LIMIT: usize = 20;
pub const MAX_PAGE_LIMIT: usize = 100;

/// Validated uniform cursor/limit paging request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageRequest {
    pub offset: usize,
    pub limit: usize,
}

impl PageRequest {
    pub fn parse(cursor: Option<&str>, limit: Option<u64>, max_limit: usize) -> Result<Self> {
        let offset = match cursor.map(str::trim).filter(|s| !s.is_empty()) {
            None => 0,
            Some(raw) => {
                let num = raw.strip_prefix("offset:").unwrap_or(raw);
                num.parse::<usize>().map_err(|_| {
                    coded_error(
                        RefusalCode::InvalidArguments,
                        ErrorCode::InvalidParams,
                        format!("invalid pagination cursor `{raw}`"),
                    )
                })?
            }
        };
        let max_u64 = u64::try_from(max_limit).unwrap_or(100);
        let limit = match limit {
            None => DEFAULT_PAGE_LIMIT.min(max_limit),
            Some(n) if (1..=max_u64).contains(&n) => usize::try_from(n).unwrap_or(max_limit),
            Some(_) => {
                return Err(coded_error(
                    RefusalCode::InvalidArguments,
                    ErrorCode::InvalidParams,
                    format!("`limit` must be between 1 and {max_limit}"),
                ))
            }
        };
        Ok(PageRequest { offset, limit })
    }

    /// Slices `items` according to this page request and produces `(page_items, next_cursor)`.
    pub fn paginate<T: Clone>(&self, items: &[T]) -> (Vec<T>, Option<String>) {
        if self.offset >= items.len() {
            return (Vec::new(), None);
        }
        let end = (self.offset + self.limit).min(items.len());
        let page = items[self.offset..end].to_vec();
        let next_cursor = if end < items.len() {
            Some(format!("offset:{end}"))
        } else {
            None
        };
        (page, next_cursor)
    }
}

/// Helper to build a closed JSON Schema object (`additionalProperties: false`).
pub fn object_schema(properties: &[(&str, Value)], required: &[&str]) -> Value {
    let mut props = Map::new();
    for (k, v) in properties {
        props.insert((*k).to_owned(), v.clone());
    }
    let req: Vec<Value> = required.iter().map(|r| json!(r)).collect();
    json!({
        "type": "object",
        "properties": Value::Object(props),
        "required": req,
        "additionalProperties": false,
    })
}

pub fn str_prop(description: &str) -> Value {
    json!({"type": "string", "description": description})
}

pub fn enum_prop(values: &[&str], description: &str) -> Value {
    json!({"type": "string", "enum": values, "description": description})
}

pub fn bool_prop(description: &str) -> Value {
    json!({"type": "boolean", "description": description})
}

pub fn int_prop(min: i64, max: i64, description: &str) -> Value {
    json!({"type": "integer", "minimum": min, "maximum": max, "description": description})
}

pub fn num_prop(min: f64, max: f64, description: &str) -> Value {
    json!({"type": "number", "minimum": min, "maximum": max, "description": description})
}

pub fn str_array_prop(description: &str) -> Value {
    json!({"type": "array", "items": {"type": "string"}, "description": description})
}

pub fn cursor_prop() -> (&'static str, Value) {
    (
        "cursor",
        str_prop("Opaque pagination cursor returned as `next_cursor` by a previous page."),
    )
}

pub fn limit_prop(max: i64) -> (&'static str, Value) {
    (
        "limit",
        int_prop(1, max, "Maximum number of items to return in one page."),
    )
}

/// Validates a relative path stays strictly inside `root` (rejects absolute paths, `..`,
/// NUL bytes, and symlinks escaping `root`).
pub fn resolve_safe_relative_path(
    root: &std::path::Path,
    rel: &str,
) -> std::result::Result<std::path::PathBuf, (RefusalCode, String)> {
    let trimmed = rel.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err((
            RefusalCode::InvalidArguments,
            "path must be a non-empty relative path".into(),
        ));
    }
    let candidate = std::path::Path::new(trimmed);
    if candidate.is_absolute() {
        return Err((
            RefusalCode::PathTraversal,
            format!("absolute path `{trimmed}` is not allowed outside project root"),
        ));
    }
    for comp in candidate.components() {
        match comp {
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => {
                return Err((
                    RefusalCode::PathTraversal,
                    format!("path `{trimmed}` escapes project root"),
                ));
            }
            std::path::Component::CurDir | std::path::Component::Normal(_) => {}
        }
    }
    let canon_root = std::fs::canonicalize(root).map_err(|e| {
        (
            RefusalCode::IoError,
            format!("cannot resolve project root: {e}"),
        )
    })?;
    let joined = canon_root.join(candidate);
    if joined.exists() {
        let canon_target = std::fs::canonicalize(&joined).map_err(|e| {
            (
                RefusalCode::IoError,
                format!("cannot resolve path `{trimmed}`: {e}"),
            )
        })?;
        if !canon_target.starts_with(&canon_root) {
            return Err((
                RefusalCode::PathTraversal,
                format!("path `{trimmed}` resolves outside project root"),
            ));
        }
        Ok(canon_target)
    } else {
        Ok(joined)
    }
}

/// Validates a safe project directory segment (no separators, no `..`, stable id).
pub fn safe_project_dir(base: &std::path::Path, project_id: &str) -> Result<std::path::PathBuf> {
    crate::service::stable_id("project_id", project_id)?;
    if project_id.contains('/')
        || project_id.contains('\\')
        || project_id.contains("..")
        || project_id.contains('\0')
    {
        return Err(coded_error(
            RefusalCode::ProjectScopeViolation,
            ErrorCode::InvalidParams,
            "invalid project identifier",
        ));
    }
    Ok(base.join("projects").join(project_id))
}

/// Unified schemas for existing core built-in and orchestrator control tools so `orc.tools`
/// advertises a single consistent handler-schema contract across every tool.
pub fn existing_tool_schema(name: &str) -> Option<Value> {
    let s = match name {
        "workflow.list" => object_schema(
            &[
                ("status", str_prop("Optional workflow status filter.")),
                cursor_prop(),
                limit_prop(100),
            ],
            &[],
        ),
        "workflow.status" => object_schema(
            &[("workflow_id", str_prop("Workflow identifier to inspect."))],
            &["workflow_id"],
        ),
        "task.inbox" => object_schema(
            &[
                ("state", str_prop("Optional task state filter.")),
                cursor_prop(),
                limit_prop(100),
            ],
            &[],
        ),
        "document.lineage" => object_schema(
            &[
                ("document_id", str_prop("Optional document identifier.")),
                ("issue_id", str_prop("Optional issue identifier.")),
            ],
            &[],
        ),
        "schedule.list" => object_schema(&[cursor_prop(), limit_prop(100)], &[]),
        "governance.dial.get" => object_schema(&[], &[]),
        "provider.accounts" => object_schema(&[], &[]),
        "workflow.start" => object_schema(
            &[
                ("definition_id", str_prop("Catalog workflow definition id.")),
                ("brief", str_prop("Concise 1-2 sentence task brief.")),
                ("title", str_prop("Optional work title.")),
                ("issue_id", str_prop("Optional tracker issue id.")),
                ("dry_run", bool_prop("Preview without mutating when true.")),
                (
                    "checks_confirmed",
                    bool_prop("Whether the user confirmed check commands."),
                ),
                (
                    "test_command",
                    str_array_prop("Explicit test command argv."),
                ),
                (
                    "lint_command",
                    str_array_prop("Explicit lint command argv."),
                ),
                (
                    "input",
                    json!({"type": "object", "description": "Optional workflow input parameters."}),
                ),
                (
                    "context",
                    json!({"type": "object", "description": "Optional structured handoff context."}),
                ),
            ],
            &["definition_id"],
        ),
        "workflow.resume" => object_schema(
            &[
                ("workflow_id", str_prop("Workflow identifier to resume.")),
                ("reason", str_prop("Short resume reason.")),
                ("feedback", str_prop("Guidance on what to change.")),
                (
                    "context",
                    json!({"type": "object", "description": "Optional structured handoff context."}),
                ),
            ],
            &["workflow_id"],
        ),
        "workflow.cancel" => object_schema(
            &[
                ("workflow_id", str_prop("Workflow identifier to cancel.")),
                ("reason", str_prop("Optional cancellation reason.")),
            ],
            &["workflow_id"],
        ),
        "workflow.answer" => object_schema(
            &[
                (
                    "workflow_id",
                    str_prop("Workflow identifier awaiting an answer."),
                ),
                ("run_id", str_prop("Optional specific run identifier.")),
                ("choice", str_prop("Selected choice identifier.")),
                (
                    "answers",
                    json!({"type": "array", "description": "The person's own answers [{question_id, answer}], passed on with person_message_id."}),
                ),
                (
                    "assumptions",
                    json!({"type": "array", "description": "Your own choices, shown as Tamma's assumptions: [{about, chose, keeps_existing, why, ask_id?, changes?}]. keeps_existing is false when the choice changes what the system does today; ask_id names an open question it answers. Given with an answer or a change, never with approve."}),
                ),
                ("note", str_prop("Optional plain-language guidance.")),
                (
                    "person_message_id",
                    str_prop("Optional message_id of the person's own chat reply being passed on."),
                ),
            ],
            &["workflow_id"],
        ),
        "workflow.ask_person" => object_schema(
            &[
                (
                    "workflow_id",
                    str_prop("Workflow identifier to escalate to the user."),
                ),
                (
                    "retry_recommended",
                    bool_prop("Whether retrying or checking again is recommended."),
                ),
                ("diagnosis", str_prop("Short plain-language diagnosis.")),
            ],
            &["workflow_id"],
        ),
        "schedule.run_now" => object_schema(
            &[(
                "schedule_id",
                str_prop("Schedule identifier to trigger immediately."),
            )],
            &["schedule_id"],
        ),
        "project_list" => object_schema(&[cursor_prop(), limit_prop(100)], &[]),
        "project_create" => object_schema(
            &[
                ("title", str_prop("Human-readable project title.")),
                (
                    "workspaceRoot",
                    str_prop("Optional absolute workspace folder path."),
                ),
                (
                    "createWorkspaceRootIfMissing",
                    bool_prop("Create the folder if missing."),
                ),
                ("git", bool_prop("Initialize a Git repository when true.")),
            ],
            &["title"],
        ),
        "project_clone" => object_schema(
            &[
                ("repository", str_prop("Owner/repo slug to clone.")),
                ("remoteUrl", str_prop("Explicit Git remote URL.")),
                (
                    "destinationPath",
                    str_prop("Target directory to clone into."),
                ),
                ("provider", str_prop("Forge provider name.")),
                (
                    "protocol",
                    enum_prop(&["https", "ssh"], "Clone transport protocol."),
                ),
            ],
            &["destinationPath"],
        ),
        "thread_launch" => object_schema(
            &[
                (
                    "projectId",
                    str_prop("Target project id for cross-project hand-off."),
                ),
                ("title", str_prop("Short thread title.")),
                (
                    "message",
                    str_prop("Task instructions for the target project."),
                ),
                (
                    "workspaceStrategy",
                    json!({"type": "object", "description": "Worktree or root workspace strategy."}),
                ),
                ("fromIssue", str_prop("Originating issue reference.")),
                ("clientRequestId", str_prop("Idempotency key.")),
            ],
            &["projectId", "title", "message"],
        ),
        "thread_send" => object_schema(
            &[
                ("threadId", str_prop("Target thread id.")),
                ("message", str_prop("Message text.")),
                ("mode", enum_prop(&["auto", "queue"], "Delivery mode.")),
                (
                    "result",
                    json!({"type": "object", "description": "Optional structured handoff result."}),
                ),
                ("clientRequestId", str_prop("Idempotency key.")),
            ],
            &["threadId", "message"],
        ),
        "thread_read" => object_schema(
            &[
                ("threadId", str_prop("Target thread id.")),
                cursor_prop(),
                limit_prop(100),
            ],
            &["threadId"],
        ),
        "thread_wait" => object_schema(
            &[
                ("threadId", str_prop("Target thread id.")),
                (
                    "timeoutMs",
                    int_prop(0, 30_000, "Wait timeout in milliseconds."),
                ),
            ],
            &["threadId"],
        ),
        "issue.read" => object_schema(
            &[(
                "issue",
                str_prop("Issue reference (#123, owner/repo#123, URL, or ENG-12)."),
            )],
            &["issue"],
        ),
        "issue.update" => object_schema(
            &[
                ("issue", str_prop("Issue reference.")),
                (
                    "state",
                    enum_prop(&["open", "closed"], "Target issue state."),
                ),
                (
                    "labels_add",
                    json!({"type": ["string", "array"], "description": "Labels to add."}),
                ),
                (
                    "labels_remove",
                    json!({"type": ["string", "array"], "description": "Labels to remove."}),
                ),
                ("comment", str_prop("Optional comment body.")),
                (
                    "link_pr",
                    str_prop("Pull request reference or URL to link."),
                ),
                ("parent", str_prop("Parent issue reference.")),
                (
                    "clear_parent",
                    bool_prop("Clear the current parent issue link."),
                ),
                ("triaging", bool_prop("Mark or unmark issue as triaging.")),
                ("command_id", str_prop("Optional idempotency key.")),
            ],
            &["issue"],
        ),
        "issue.create" => object_schema(
            &[
                ("title", str_prop("Issue title.")),
                ("body", str_prop("Issue description body.")),
                (
                    "labels",
                    json!({"type": ["string", "array"], "description": "Labels to attach."}),
                ),
                ("parent", str_prop("Optional parent issue reference.")),
                (
                    "source_alert",
                    str_prop("Optional originating security alert reference."),
                ),
                ("command_id", str_prop("Optional idempotency key.")),
            ],
            &["title"],
        ),
        "issue.find" => object_schema(
            &[
                (
                    "kind",
                    enum_prop(&["ready", "untriaged"], "Issue queue kind to list."),
                ),
                limit_prop(50),
            ],
            &["kind"],
        ),
        "watch.file" => object_schema(
            &[
                ("path_glob", str_prop("Project-relative file glob pattern.")),
                ("label", str_prop("Optional display label.")),
            ],
            &["path_glob"],
        ),
        "watch.alert" => object_schema(
            &[
                (
                    "source",
                    enum_prop(&["issues", "security_alerts"], "Alert source kind."),
                ),
                (
                    "labels",
                    json!({"type": ["string", "array"], "description": "Labels filter."}),
                ),
                (
                    "state",
                    enum_prop(&["open", "closed", "all"], "Issue state filter."),
                ),
                ("repo", str_prop("Optional owner/name repository filter.")),
                (
                    "tracker",
                    enum_prop(&["github", "linear"], "Optional tracker filter."),
                ),
                (
                    "interval_minutes",
                    int_prop(1, 1440, "Polling interval in minutes."),
                ),
                ("label", str_prop("Optional display label.")),
                (
                    "start_work",
                    bool_prop("Start work automatically on matches (person only)."),
                ),
            ],
            &[],
        ),
        "wake.schedule" => object_schema(
            &[
                ("cron", str_prop("5-field cron expression.")),
                ("tz", str_prop("Timezone offset (UTC or ±HH:MM).")),
                ("at", str_prop("One-off RFC 3339 timestamp.")),
                (
                    "in_minutes",
                    int_prop(1, 525_600, "One-off delay in minutes."),
                ),
                ("label", str_prop("Optional display label.")),
            ],
            &[],
        ),
        "watch.list" => object_schema(&[], &[]),
        "watch.cancel" => object_schema(
            &[(
                "watch_id",
                str_prop("Watcher or wake-up identifier to cancel."),
            )],
            &["watch_id"],
        ),
        "provider.switch" => object_schema(
            &[
                (
                    "target_kind",
                    enum_prop(&["workflow", "thread", "self"], "Target kind to switch."),
                ),
                (
                    "workflow_id",
                    str_prop("Workflow id when target_kind is workflow."),
                ),
                ("stage_id", str_prop("Optional active stage id.")),
                (
                    "thread_id",
                    str_prop("Thread id when target_kind is thread."),
                ),
                ("account_id", str_prop("Target provider account id.")),
                ("model", str_prop("Optional target model id.")),
                (
                    "context",
                    json!({"type": "object", "description": "Optional supplied handoff context."}),
                ),
                ("reason", str_prop("Optional switch reason.")),
                (
                    "next_fallback",
                    bool_prop("Select next ranked fallback account."),
                ),
                (
                    "allow_outside_fallback",
                    bool_prop("Allow switching outside ranked fallbacks."),
                ),
                (
                    "include_chat_history",
                    bool_prop("Include recent chat history in handoff."),
                ),
                (
                    "include_workflow_documents",
                    bool_prop("Include accepted workflow documents."),
                ),
            ],
            &["target_kind"],
        ),
        "providers.limits" => object_schema(&[], &[]),
        "providers.models" => object_schema(
            &[
                ("account_id", str_prop("Optional provider account filter.")),
                ("provider", str_prop("Optional provider kind filter.")),
                (
                    "refresh",
                    bool_prop("Refresh catalogs from providers (default true)."),
                ),
            ],
            &[],
        ),
        "issue.work" => object_schema(
            &[("issue", str_prop("Issue reference to take on."))],
            &["issue"],
        ),
        "chat.history" => object_schema(
            &[
                (
                    "before_seq",
                    int_prop(1, i64::MAX, "Exclusive cursor sequence number."),
                ),
                limit_prop(100),
            ],
            &[],
        ),
        "thread.history" => object_schema(
            &[
                ("thread_id", str_prop("Optional thread identifier.")),
                ("predecessor", bool_prop("Read predecessor/parent thread.")),
                ("workflow_id", str_prop("Optional workflow identifier.")),
                (
                    "before_ordinal",
                    int_prop(1, i64::MAX, "Exclusive ordinal cursor."),
                ),
                limit_prop(100),
            ],
            &[],
        ),
        "context.search" => object_schema(
            &[
                ("query", str_prop("Full-text search query.")),
                limit_prop(50),
            ],
            &["query"],
        ),
        "context.recall" => object_schema(
            &[
                ("thread_key", str_prop("Optional thread or workflow key.")),
                (
                    "include_parent",
                    bool_prop("Include parent session chain (default true)."),
                ),
                ("format", enum_prop(&["markdown", "json"], "Output format.")),
            ],
            &[],
        ),
        _ => return None,
    };
    Some(s)
}
