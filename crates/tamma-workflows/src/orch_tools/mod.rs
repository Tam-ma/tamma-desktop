//! Story D15-7 — Core Orchestrator Tools Parity.
//!
//! Provides a unified handler-schema registry, closed [`RefusalCode`] vocabulary, uniform
//! `cursor`/`limit`/`next_cursor` pagination, strict `project_id` scoping derived exclusively
//! from [`ToolCaller`], and real local implementations + Action Catalog gating for all 35
//! single-read / safe-action orchestrator tools defined in FLOW-CATALOG §6.

pub mod code_owners;
pub mod diagram;
pub mod docs_fetch;
pub mod escalation;
pub mod forge_ci_issues;
pub mod git_ops;
pub mod logbook;
pub mod ops_cloud;
pub mod schema;
pub mod text_tools;
mod worktree_remove;

use serde_json::{json, Value};
use tamma_core::ErrorCode;

use crate::decision::{Decision, DecisionModule};
use crate::docs::parse;
use crate::error::{Result, WorkflowError};
use crate::service::Workflows;
use crate::tools::{BuiltinTool, Governed, ToolCaller};

pub use worktree_remove::PersonRemoval;

pub use schema::{
    coded_error, existing_tool_schema, OrchToolSpec, PageRequest, RefusalCode, ToolGroup,
    ALL_REFUSAL_CODES, DEFAULT_PAGE_LIMIT, MAX_PAGE_LIMIT,
};

/// All 35 Story D15-7 core orchestrator tools.
pub const ORCH_TOOLS: &[OrchToolSpec] = &[
    // --- Git & worktrees ---
    OrchToolSpec {
        name: "git.status",
        group: ToolGroup::GitWorktrees,
        action_id: "git.read",
        read_only: true,
        paginated: false,
        step: "Read Git status",
        description: "Inspect working-tree branch, ahead/behind counts, staged, unstaged, and untracked files.",
        schema: git_ops::git_status_schema,
    },
    OrchToolSpec {
        name: "git.diff",
        group: ToolGroup::GitWorktrees,
        action_id: "git.read",
        read_only: true,
        paginated: true,
        step: "Read Git diff",
        description: "List changed files and line counts for staged or ref-to-ref diffs with cursor/limit paging.",
        schema: git_ops::git_diff_schema,
    },
    OrchToolSpec {
        name: "git.log",
        group: ToolGroup::GitWorktrees,
        action_id: "git.read",
        read_only: true,
        paginated: true,
        step: "Read Git commit log",
        description: "Read paginated Git commits optionally filtered by revision, path, or author.",
        schema: git_ops::git_log_schema,
    },
    OrchToolSpec {
        name: "git.history",
        group: ToolGroup::GitWorktrees,
        action_id: "git.read",
        read_only: true,
        paginated: true,
        step: "Search Git history",
        description: "Search Git commit history by file path, commit-message query, or date with cursor/limit paging.",
        schema: git_ops::git_history_schema,
    },
    OrchToolSpec {
        name: "git.stash",
        group: ToolGroup::GitWorktrees,
        action_id: "git.stash",
        read_only: false,
        paginated: true,
        step: "Manage Git stash",
        description: "List, push, pop, or drop Git stash entries in the project repository.",
        schema: git_ops::git_stash_schema,
    },
    OrchToolSpec {
        name: "worktree.list",
        group: ToolGroup::GitWorktrees,
        action_id: "worktree.status",
        read_only: true,
        paginated: true,
        step: "List Git worktrees",
        description: "List Git worktrees for the active project with cursor/limit paging.",
        schema: git_ops::worktree_list_schema,
    },
    OrchToolSpec {
        name: "worktree.remove",
        group: ToolGroup::GitWorktrees,
        action_id: "worktree.remove.clean",
        read_only: false,
        paginated: false,
        step: "Remove Git worktree",
        description: "Remove a managed or project-relative Git worktree. Its branch and checkpoints stay. It stays when it holds unsaved work and the automation level doesn't allow removing that; the answer says what is there and where the person removes it. Without force, unsaved work always stops it. Refused while its run is not finished, when it can't be read, and for the project folder itself.",
        schema: git_ops::worktree_remove_schema,
    },
    OrchToolSpec {
        name: "checkpoint.restore",
        group: ToolGroup::GitWorktrees,
        action_id: "worktree.restore",
        read_only: false,
        paginated: false,
        step: "Restore turn checkpoint",
        description: "Restore a sealed Git turn checkpoint after full generation and attribution preflight.",
        schema: git_ops::checkpoint_restore_schema,
    },
    OrchToolSpec {
        name: "stack.restack",
        group: ToolGroup::GitWorktrees,
        action_id: "git.rebase",
        read_only: false,
        paginated: false,
        step: "Restack dependent branches",
        description: "Plan or execute sequential rebasing of stacked local branches onto a base ref.",
        schema: git_ops::stack_restack_schema,
    },
    // --- Forge & CI ---
    OrchToolSpec {
        name: "pr.read",
        group: ToolGroup::ForgeCi,
        action_id: "forge.read",
        read_only: true,
        paginated: false,
        step: "Read pull request",
        description: "Read a pull request's metadata, status, and linked checks.",
        schema: forge_ci_issues::pr_read_schema,
    },
    OrchToolSpec {
        name: "pr.label",
        group: ToolGroup::ForgeCi,
        action_id: "forge.pr.label",
        read_only: false,
        paginated: false,
        step: "Update pull request labels",
        description: "Add or remove labels on a pull request.",
        schema: forge_ci_issues::pr_label_schema,
    },
    OrchToolSpec {
        name: "pr.comment",
        group: ToolGroup::ForgeCi,
        action_id: "forge.pr.comment",
        read_only: false,
        paginated: false,
        step: "Comment on pull request",
        description: "Post a comment on a pull request.",
        schema: forge_ci_issues::pr_comment_schema,
    },
    OrchToolSpec {
        name: "ci.status",
        group: ToolGroup::ForgeCi,
        action_id: "forge.read",
        read_only: true,
        paginated: true,
        step: "Read CI check status",
        description: "Read paginated CI check runs for a ref or pull request.",
        schema: forge_ci_issues::ci_status_schema,
    },
    OrchToolSpec {
        name: "ci.logs",
        group: ToolGroup::ForgeCi,
        action_id: "forge.read",
        read_only: true,
        paginated: true,
        step: "Read CI job logs",
        description: "Read paginated, redacted CI job logs for a run.",
        schema: forge_ci_issues::ci_logs_schema,
    },
    OrchToolSpec {
        name: "ci.rerun",
        group: ToolGroup::ForgeCi,
        action_id: "ci.rerun",
        read_only: false,
        paginated: false,
        step: "Rerun CI jobs",
        description: "Trigger a rerun of failed or all jobs in a CI run.",
        schema: forge_ci_issues::ci_rerun_schema,
    },
    // --- Search & docs ---
    OrchToolSpec {
        name: "issue.search",
        group: ToolGroup::SearchDocs,
        action_id: "tracker.read",
        read_only: true,
        paginated: true,
        step: "Search project issues",
        description: "Search project issues by text, state, and labels with cursor/limit paging.",
        schema: forge_ci_issues::issue_search_schema,
    },
    OrchToolSpec {
        name: "issue.find_duplicates",
        group: ToolGroup::SearchDocs,
        action_id: "tracker.read",
        read_only: true,
        paginated: true,
        step: "Find duplicate issues",
        description: "Find likely duplicate project issues using token similarity scoring with cursor/limit paging.",
        schema: forge_ci_issues::issue_find_duplicates_schema,
    },
    OrchToolSpec {
        name: "code.owners",
        group: ToolGroup::SearchDocs,
        action_id: "fs.read",
        read_only: true,
        paginated: false,
        step: "Resolve code owners",
        description: "Parse .github/CODEOWNERS, CODEOWNERS, or docs/CODEOWNERS and resolve owners for target file paths.",
        schema: code_owners::code_owners_schema,
    },
    OrchToolSpec {
        name: "docs.fetch",
        group: ToolGroup::SearchDocs,
        action_id: "web.fetch",
        read_only: true,
        paginated: false,
        step: "Fetch lockfile-pinned documentation",
        description: "Resolve exact pinned dependency versions from Cargo.lock, package-lock.json, pnpm-lock.yaml, or go.sum before fetching docs.",
        schema: docs_fetch::docs_fetch_schema,
    },
    OrchToolSpec {
        name: "diagram.render",
        group: ToolGroup::SearchDocs,
        action_id: "diagram.render",
        read_only: false,
        paginated: false,
        step: "Render diagram",
        description: "Validate Mermaid or Graphviz DOT source and render with an allowlisted local renderer binary without shell invocation.",
        schema: diagram::diagram_render_schema,
    },
    // --- Support & ops ---
    OrchToolSpec {
        name: "alert.ack",
        group: ToolGroup::SupportOps,
        action_id: "tracker.issue.update",
        read_only: false,
        paginated: false,
        step: "Acknowledge alert",
        description: "Record a governed acknowledgement for an operational alert in this project.",
        schema: ops_cloud::alert_ack_schema,
    },
    OrchToolSpec {
        name: "log.append",
        group: ToolGroup::SupportOps,
        action_id: "fs.write",
        read_only: false,
        paginated: false,
        step: "Append on-call logbook entry",
        description: "Atomically append a project-scoped entry to the on-call JSONL logbook.",
        schema: logbook::log_append_schema,
    },
    OrchToolSpec {
        name: "log.search",
        group: ToolGroup::SupportOps,
        action_id: "data.read.logs",
        read_only: true,
        paginated: true,
        step: "Search on-call logbook",
        description: "Search this project's on-call logbook with severity, tag, query, and cursor/limit paging.",
        schema: logbook::log_search_schema,
    },
    OrchToolSpec {
        name: "escalation.raise",
        group: ToolGroup::SupportOps,
        action_id: "tracker.issue.label",
        read_only: false,
        paginated: false,
        step: "Raise escalation record",
        description: "Open a tracked, project-scoped escalation record returning a stable escalation ID.",
        schema: escalation::escalation_raise_schema,
    },
    OrchToolSpec {
        name: "escalation.resolve",
        group: ToolGroup::SupportOps,
        action_id: "tracker.issue.label",
        read_only: false,
        paginated: false,
        step: "Resolve escalation record",
        description: "Resolve an open escalation record in this project without auto-resuming stopped runs.",
        schema: escalation::escalation_resolve_schema,
    },
    // --- Cloud & infra ---
    OrchToolSpec {
        name: "cloud.read",
        group: ToolGroup::CloudInfra,
        action_id: "cloud.read.nonprod",
        read_only: true,
        paginated: true,
        step: "Read cloud service telemetry",
        description: "Read status, logs, metrics, or config for a cloud service (production enforces cloud.read.production gate).",
        schema: ops_cloud::cloud_read_schema,
    },
    OrchToolSpec {
        name: "cloud.restart",
        group: ToolGroup::CloudInfra,
        action_id: "cloud.resource.restart.production",
        read_only: false,
        paginated: false,
        step: "Restart cloud service",
        description: "Restart a cloud service behind Action Catalog environment gates (production is always human-approved).",
        schema: ops_cloud::cloud_restart_schema,
    },
    OrchToolSpec {
        name: "cloud.scale",
        group: ToolGroup::CloudInfra,
        action_id: "cloud.resource.restart.production",
        read_only: false,
        paginated: false,
        step: "Scale cloud service",
        description: "Scale a cloud service's replica count behind Action Catalog environment gates (production is always human-approved).",
        schema: ops_cloud::cloud_scale_schema,
    },
    OrchToolSpec {
        name: "secret.request",
        group: ToolGroup::CloudInfra,
        action_id: "secret.request",
        read_only: false,
        paginated: false,
        step: "Request a secret",
        description: "Request a named secret behind the locked always-human `secret.request` Action Catalog gate.",
        schema: ops_cloud::secret_request_schema,
    },
    OrchToolSpec {
        name: "cert.status",
        group: ToolGroup::CloudInfra,
        action_id: "web.fetch",
        read_only: true,
        paginated: false,
        step: "Check TLS certificate status",
        description: "Inspect a host's served TLS certificate subject and issuer.",
        schema: ops_cloud::cert_status_schema,
    },
    OrchToolSpec {
        name: "dns.lookup",
        group: ToolGroup::CloudInfra,
        action_id: "web.fetch",
        read_only: true,
        paginated: true,
        step: "Perform DNS lookup",
        description: "Query DNS records (A, AAAA, CNAME, TXT, MX, NS) for a hostname with cursor/limit paging.",
        schema: ops_cloud::dns_lookup_schema,
    },
    // --- One-shot text ---
    OrchToolSpec {
        name: "summarize-thread",
        group: ToolGroup::OneShotText,
        action_id: "agent.analyze",
        read_only: true,
        paginated: false,
        step: "Summarize thread",
        description: "Produce a concise, redacted bullet summary of thread messages.",
        schema: text_tools::summarize_thread_schema,
    },
    OrchToolSpec {
        name: "explain-technical",
        group: ToolGroup::OneShotText,
        action_id: "agent.analyze",
        read_only: true,
        paginated: false,
        step: "Explain technical content",
        description: "Produce a structured technical explanation tailored to an engineer, stakeholder, or newcomer.",
        schema: text_tools::explain_technical_schema,
    },
    OrchToolSpec {
        name: "review-prose",
        group: ToolGroup::OneShotText,
        action_id: "agent.analyze",
        read_only: true,
        paginated: false,
        step: "Review prose",
        description: "Check technical prose for clarity, long sentences, duplicate words, and unresolved placeholders.",
        schema: text_tools::review_prose_schema,
    },
    OrchToolSpec {
        name: "record-decision",
        group: ToolGroup::OneShotText,
        action_id: "doc.accept.design",
        read_only: false,
        paginated: false,
        step: "Record technical decision",
        description: "Persist a structured project-scoped ADR/decision record returning a stable decision ID.",
        schema: text_tools::record_decision_schema,
    },
];

/// Looks up one of the Story D15-7 orchestrator tools by name.
pub fn orch_tool(name: &str) -> Option<&'static OrchToolSpec> {
    ORCH_TOOLS.iter().find(|t| t.name == name)
}

/// Returns the JSON schema for any registered orchestrator tool (both new D15-7 and existing).
pub fn unified_tool_schema(name: &str) -> Option<Value> {
    if let Some(spec) = orch_tool(name) {
        return Some((spec.schema)());
    }
    existing_tool_schema(name)
}

#[derive(Debug)]
enum PlannedOrch {
    GitStatus(git_ops::GitStatusArgs),
    GitDiff(git_ops::GitDiffArgs, PageRequest),
    GitLog(git_ops::GitLogArgs, PageRequest),
    GitHistory(git_ops::GitHistoryArgs, PageRequest),
    GitStash(git_ops::GitStashArgs, PageRequest),
    WorktreeList(PageRequest),
    WorktreeRemove(git_ops::WorktreeRemoveArgs),
    CheckpointRestore(git_ops::CheckpointRestoreArgs),
    StackRestack(git_ops::StackRestackArgs),
    PrRead(forge_ci_issues::PrReadArgs),
    PrLabel(forge_ci_issues::PrLabelArgs),
    PrComment(forge_ci_issues::PrCommentArgs),
    CiStatus(forge_ci_issues::CiStatusArgs),
    CiLogs(forge_ci_issues::CiLogsArgs),
    CiRerun(forge_ci_issues::CiRerunArgs),
    IssueSearch(forge_ci_issues::IssueSearchArgs, PageRequest),
    IssueFindDuplicates(forge_ci_issues::IssueFindDuplicatesArgs, PageRequest),
    CodeOwners(code_owners::CodeOwnersArgs),
    DocsFetch(docs_fetch::DocsFetchArgs),
    DiagramRender(diagram::DiagramRenderArgs),
    AlertAck(ops_cloud::AlertAckArgs),
    LogAppend(logbook::LogAppendArgs),
    LogSearch(logbook::LogSearchArgs, PageRequest),
    EscalationRaise(escalation::EscalationRaiseArgs),
    EscalationResolve(escalation::EscalationResolveArgs),
    CloudRead(ops_cloud::CloudReadArgs),
    CloudRestart(ops_cloud::CloudRestartArgs),
    CloudScale(ops_cloud::CloudScaleArgs),
    SecretRequest(ops_cloud::SecretRequestArgs),
    CertStatus(ops_cloud::CertStatusArgs),
    DnsLookup(ops_cloud::DnsLookupArgs, PageRequest),
    SummarizeThread(text_tools::SummarizeThreadArgs),
    ExplainTechnical(text_tools::ExplainTechnicalArgs),
    ReviewProse(text_tools::ReviewProseArgs),
    RecordDecision(text_tools::RecordDecisionArgs),
}

impl PlannedOrch {
    /// Dynamic Action Catalog ID (production cloud ops escalate to their production action ID).
    fn action_id(&self, spec: &OrchToolSpec) -> &'static str {
        match self {
            PlannedOrch::CloudRead(a) => ops_cloud::cloud_read_action_id(&a.environment),
            PlannedOrch::CloudRestart(a) => ops_cloud::cloud_restart_action_id(&a.environment),
            PlannedOrch::CloudScale(a) => ops_cloud::cloud_scale_action_id(&a.environment),
            _ => spec.action_id,
        }
    }

    fn subject(&self) -> Option<String> {
        match self {
            PlannedOrch::DocsFetch(a) => Some(a.package.clone()),
            PlannedOrch::EscalationRaise(a) => Some(a.title.clone()),
            PlannedOrch::EscalationResolve(a) => Some(a.escalation_id.clone()),
            PlannedOrch::AlertAck(a) => Some(a.alert_id.clone()),
            PlannedOrch::CloudRead(a) => Some(format!("{}:{}", a.environment, a.service)),
            PlannedOrch::CloudRestart(a) => Some(format!("{}:{}", a.environment, a.service)),
            PlannedOrch::CloudScale(a) => Some(format!("{}:{}", a.environment, a.service)),
            PlannedOrch::SecretRequest(a) => Some(a.secret_name.clone()),
            PlannedOrch::CertStatus(a) => Some(a.host.clone()),
            PlannedOrch::DnsLookup(a, _) => Some(a.host.clone()),
            PlannedOrch::PrRead(a) => Some(a.pr.clone()),
            PlannedOrch::PrLabel(a) => Some(a.pr.clone()),
            PlannedOrch::PrComment(a) => Some(a.pr.clone()),
            PlannedOrch::CiLogs(a) => Some(a.run_id.clone()),
            PlannedOrch::CiRerun(a) => Some(a.run_id.clone()),
            PlannedOrch::CheckpointRestore(a) => Some(a.checkpoint_id.clone()),
            PlannedOrch::RecordDecision(a) => Some(a.title.clone()),
            _ => None,
        }
    }
}

fn parse_closed<T: serde::de::DeserializeOwned>(args: Value) -> Result<T> {
    let obj = if args.is_null() { json!({}) } else { args };
    parse::<T>(obj).map_err(|e| {
        coded_error(
            RefusalCode::InvalidArguments,
            ErrorCode::InvalidParams,
            e.message,
        )
    })
}

fn plan_orch(spec: &OrchToolSpec, args: Value) -> Result<PlannedOrch> {
    Ok(match spec.name {
        "git.status" => PlannedOrch::GitStatus(parse_closed(args)?),
        "git.diff" => {
            let a: git_ops::GitDiffArgs = parse_closed(args)?;
            let page = PageRequest::parse(a.cursor.as_deref(), a.limit, MAX_PAGE_LIMIT)?;
            PlannedOrch::GitDiff(a, page)
        }
        "git.log" => {
            let a: git_ops::GitLogArgs = parse_closed(args)?;
            let page = PageRequest::parse(a.cursor.as_deref(), a.limit, MAX_PAGE_LIMIT)?;
            PlannedOrch::GitLog(a, page)
        }
        "git.history" => {
            let a: git_ops::GitHistoryArgs = parse_closed(args)?;
            let page = PageRequest::parse(a.cursor.as_deref(), a.limit, MAX_PAGE_LIMIT)?;
            PlannedOrch::GitHistory(a, page)
        }
        "git.stash" => {
            let (a, page) = git_ops::validate_git_stash(parse_closed(args)?)?;
            PlannedOrch::GitStash(a, page)
        }
        "worktree.list" => {
            let a: git_ops::WorktreeListArgs = parse_closed(args)?;
            let page = PageRequest::parse(a.cursor.as_deref(), a.limit, MAX_PAGE_LIMIT)?;
            PlannedOrch::WorktreeList(page)
        }
        "worktree.remove" => {
            PlannedOrch::WorktreeRemove(git_ops::validate_worktree_remove(parse_closed(args)?)?)
        }
        "checkpoint.restore" => PlannedOrch::CheckpointRestore(parse_closed(args)?),
        "stack.restack" => {
            PlannedOrch::StackRestack(git_ops::validate_stack_restack(parse_closed(args)?)?)
        }
        "pr.read" => PlannedOrch::PrRead(forge_ci_issues::validate_pr_read(parse_closed(args)?)?),
        "pr.label" => {
            PlannedOrch::PrLabel(forge_ci_issues::validate_pr_label(parse_closed(args)?)?)
        }
        "pr.comment" => {
            PlannedOrch::PrComment(forge_ci_issues::validate_pr_comment(parse_closed(args)?)?)
        }
        "ci.status" => {
            let (a, _page) = forge_ci_issues::validate_ci_status(parse_closed(args)?)?;
            PlannedOrch::CiStatus(a)
        }
        "ci.logs" => {
            let (a, _page) = forge_ci_issues::validate_ci_logs(parse_closed(args)?)?;
            PlannedOrch::CiLogs(a)
        }
        "ci.rerun" => {
            PlannedOrch::CiRerun(forge_ci_issues::validate_ci_rerun(parse_closed(args)?)?)
        }
        "issue.search" => {
            let (a, page) = forge_ci_issues::validate_issue_search(parse_closed(args)?)?;
            PlannedOrch::IssueSearch(a, page)
        }
        "issue.find_duplicates" => {
            let (a, page) = forge_ci_issues::validate_issue_find_duplicates(parse_closed(args)?)?;
            PlannedOrch::IssueFindDuplicates(a, page)
        }
        "code.owners" => {
            PlannedOrch::CodeOwners(code_owners::validate_code_owners(parse_closed(args)?)?)
        }
        "docs.fetch" => {
            PlannedOrch::DocsFetch(docs_fetch::validate_docs_fetch(parse_closed(args)?)?)
        }
        "diagram.render" => {
            PlannedOrch::DiagramRender(diagram::validate_diagram_args(parse_closed(args)?)?)
        }
        "alert.ack" => PlannedOrch::AlertAck(ops_cloud::validate_alert_ack(parse_closed(args)?)?),
        "log.append" => PlannedOrch::LogAppend(logbook::validate_append(parse_closed(args)?)?),
        "log.search" => {
            let (a, page) = logbook::validate_search(parse_closed(args)?)?;
            PlannedOrch::LogSearch(a, page)
        }
        "escalation.raise" => {
            PlannedOrch::EscalationRaise(escalation::validate_raise(parse_closed(args)?)?)
        }
        "escalation.resolve" => {
            PlannedOrch::EscalationResolve(escalation::validate_resolve(parse_closed(args)?)?)
        }
        "cloud.read" => {
            let (a, _page) = ops_cloud::validate_cloud_read(parse_closed(args)?)?;
            PlannedOrch::CloudRead(a)
        }
        "cloud.restart" => {
            PlannedOrch::CloudRestart(ops_cloud::validate_cloud_restart(parse_closed(args)?)?)
        }
        "cloud.scale" => {
            PlannedOrch::CloudScale(ops_cloud::validate_cloud_scale(parse_closed(args)?)?)
        }
        "secret.request" => {
            PlannedOrch::SecretRequest(ops_cloud::validate_secret_request(parse_closed(args)?)?)
        }
        "cert.status" => {
            PlannedOrch::CertStatus(ops_cloud::validate_cert_status(parse_closed(args)?)?)
        }
        "dns.lookup" => {
            let (a, page) = ops_cloud::validate_dns_lookup(parse_closed(args)?)?;
            PlannedOrch::DnsLookup(a, page)
        }
        "summarize-thread" => PlannedOrch::SummarizeThread(text_tools::validate_summarize_thread(
            parse_closed(args)?,
        )?),
        "explain-technical" => PlannedOrch::ExplainTechnical(
            text_tools::validate_explain_technical(parse_closed(args)?)?,
        ),
        "review-prose" => {
            PlannedOrch::ReviewProse(text_tools::validate_review_prose(parse_closed(args)?)?)
        }
        "record-decision" => {
            PlannedOrch::RecordDecision(text_tools::validate_record_decision(parse_closed(args)?)?)
        }
        other => {
            return Err(coded_error(
                RefusalCode::UnknownTool,
                ErrorCode::InvalidParams,
                format!("unknown orchestrator tool `{other}`"),
            ))
        }
    })
}

/// Helper used by contract tests to validate arguments against a tool's exact handler parser.
pub fn validate_orch_tool_args(tool_name: &str, args: Value) -> Result<()> {
    let spec = orch_tool(tool_name).ok_or_else(|| {
        coded_error(
            RefusalCode::UnknownTool,
            ErrorCode::InvalidParams,
            format!("unknown orchestrator tool `{tool_name}`"),
        )
    })?;
    let _ = plan_orch(spec, args)?;
    Ok(())
}

impl Workflows {
    /// Dry-run governance preview for any Story D15-7 orchestrator tool.
    pub fn orch_tool_preview(&self, project_id: &str, tool_name: &str) -> Result<Decision> {
        let spec = orch_tool(tool_name).ok_or_else(|| {
            coded_error(
                RefusalCode::UnknownTool,
                ErrorCode::InvalidParams,
                format!("unknown tool `{tool_name}`"),
            )
        })?;
        let builtin = as_builtin(spec, spec.action_id);
        let (req, dial) = self.tool_request(project_id, &builtin, None)?;
        Ok(DecisionModule::with_rules(dial).preview(&req))
    }

    /// Executes one Story D15-7 orchestrator tool through the shared governance gate,
    /// enforcing closed schemas, secret scanning, project scoping, and closed refusal codes.
    pub fn orch_tool_call(
        &self,
        caller: &ToolCaller,
        tool_name: &str,
        args: Value,
    ) -> Result<Value> {
        let project_id = caller.project_id().to_owned();
        crate::service::stable_id("project_id", &project_id)?;
        let spec = orch_tool(tool_name).ok_or_else(|| {
            coded_error(
                RefusalCode::UnknownTool,
                ErrorCode::InvalidParams,
                format!("unknown tool `{tool_name}`"),
            )
        })?;
        if tamma_secrets::guard::json_has_secret(&args) {
            return Err(coded_error(
                RefusalCode::SecretDetected,
                ErrorCode::InvalidParams,
                "this can't include a secret value; keep secrets in the keychain",
            ));
        }
        let planned = plan_orch(spec, args)?;
        // Rated by what the working copy holds, not by the call's arguments.
        if let PlannedOrch::WorktreeRemove(a) = &planned {
            return self.worktree_remove_call(caller, spec, a);
        }
        let action_id = planned.action_id(spec);
        let builtin = as_builtin(spec, action_id);
        let (req, dial) = self.tool_request(&project_id, &builtin, planned.subject())?;
        let (base, decision_id) = match self.govern_tool_call(caller, &builtin, &req, dial)? {
            Governed::Proceed { base, decision_id } => (base, decision_id),
            Governed::Stop(mut answer) => {
                // Attach closed refusal code to every governance stop answer.
                if let Some(obj) = answer.as_object_mut() {
                    let code = match obj.get("status").and_then(Value::as_str) {
                        Some("needs_you") => RefusalCode::ApprovalRequired,
                        _ => RefusalCode::PolicyDenied,
                    };
                    obj.insert("code".into(), json!(code.as_str()));
                }
                return Ok(answer);
            }
        };

        let project_root = self.known_project_folder(&project_id)?;
        let outcome: std::result::Result<Value, Value> = match planned {
            PlannedOrch::GitStatus(a) => git_ops::run_git_status(
                project_root.as_deref(),
                spec.name,
                action_id,
                &decision_id,
                a,
            ),
            PlannedOrch::GitDiff(a, page) => git_ops::run_git_diff(
                project_root.as_deref(),
                spec.name,
                action_id,
                &decision_id,
                a,
                page,
            ),
            PlannedOrch::GitLog(a, page) => git_ops::run_git_log(
                project_root.as_deref(),
                spec.name,
                action_id,
                &decision_id,
                a,
                page,
            ),
            PlannedOrch::GitHistory(a, page) => git_ops::run_git_history(
                project_root.as_deref(),
                spec.name,
                action_id,
                &decision_id,
                a,
                page,
            ),
            PlannedOrch::GitStash(a, page) => git_ops::run_git_stash(
                project_root.as_deref(),
                spec.name,
                action_id,
                &decision_id,
                a,
                page,
            ),
            PlannedOrch::WorktreeList(page) => git_ops::run_worktree_list(
                project_root.as_deref(),
                spec.name,
                action_id,
                &decision_id,
                page,
            ),
            // Answered above.
            PlannedOrch::WorktreeRemove(_) => {
                return Err(WorkflowError::invalid("worktree.remove was not handled"))
            }
            PlannedOrch::CheckpointRestore(a) => {
                git_ops::run_checkpoint_restore(self, spec.name, action_id, &decision_id, a)
            }
            PlannedOrch::StackRestack(a) => git_ops::run_stack_restack(
                project_root.as_deref(),
                spec.name,
                action_id,
                &decision_id,
                a,
            ),
            PlannedOrch::PrRead(a) => Err(forge_ci_issues::run_upstream_forge_unavailable(
                spec.name,
                action_id,
                &decision_id,
                &a.pr,
            )),
            PlannedOrch::PrLabel(a) => Err(forge_ci_issues::run_upstream_forge_unavailable(
                spec.name,
                action_id,
                &decision_id,
                &a.pr,
            )),
            PlannedOrch::PrComment(a) => Err(forge_ci_issues::run_upstream_forge_unavailable(
                spec.name,
                action_id,
                &decision_id,
                &a.pr,
            )),
            PlannedOrch::CiStatus(a) => Err(forge_ci_issues::run_upstream_forge_unavailable(
                spec.name,
                action_id,
                &decision_id,
                a.pr.as_deref().or(a.ref_name.as_deref()).unwrap_or("HEAD"),
            )),
            PlannedOrch::CiLogs(a) => Err(forge_ci_issues::run_upstream_forge_unavailable(
                spec.name,
                action_id,
                &decision_id,
                &a.run_id,
            )),
            PlannedOrch::CiRerun(a) => Err(forge_ci_issues::run_upstream_forge_unavailable(
                spec.name,
                action_id,
                &decision_id,
                &a.run_id,
            )),
            PlannedOrch::IssueSearch(a, page) => {
                Ok(forge_ci_issues::run_issue_search(self, caller, a, page)?)
            }
            PlannedOrch::IssueFindDuplicates(a, page) => Ok(
                forge_ci_issues::run_issue_find_duplicates(self, caller, a, page)?,
            ),
            PlannedOrch::CodeOwners(a) => code_owners::run_code_owners(
                project_root.as_deref(),
                spec.name,
                action_id,
                &decision_id,
                a,
            ),
            PlannedOrch::DocsFetch(a) => docs_fetch::run_docs_fetch(
                project_root.as_deref(),
                spec.name,
                action_id,
                &decision_id,
                a,
            ),
            PlannedOrch::DiagramRender(a) => diagram::run_diagram_render(
                self,
                &project_id,
                spec.name,
                action_id,
                &decision_id,
                a,
            ),
            PlannedOrch::AlertAck(a) => Ok(ops_cloud::run_alert_ack(self, caller, a)?),
            PlannedOrch::LogAppend(a) => Ok(logbook::run_log_append(self, caller, a)?),
            PlannedOrch::LogSearch(a, page) => Ok(logbook::run_log_search(self, caller, a, page)?),
            PlannedOrch::EscalationRaise(a) => {
                Ok(escalation::run_escalation_raise(self, caller, a)?)
            }
            PlannedOrch::EscalationResolve(a) => escalation::run_escalation_resolve(
                self,
                caller,
                spec.name,
                action_id,
                &decision_id,
                a,
            )?,
            PlannedOrch::CloudRead(a) => Err(ops_cloud::run_cloud_unavailable(
                spec.name,
                action_id,
                &decision_id,
                &a.environment,
                &a.service,
            )),
            PlannedOrch::CloudRestart(a) => Err(ops_cloud::run_cloud_unavailable(
                spec.name,
                action_id,
                &decision_id,
                &a.environment,
                &a.service,
            )),
            PlannedOrch::CloudScale(a) => Err(ops_cloud::run_cloud_unavailable(
                spec.name,
                action_id,
                &decision_id,
                &a.environment,
                &a.service,
            )),
            PlannedOrch::SecretRequest(a) => Ok(ops_cloud::run_secret_request(self, caller, a)?),
            PlannedOrch::CertStatus(a) => {
                ops_cloud::run_cert_status(spec.name, action_id, &decision_id, a)
            }
            PlannedOrch::DnsLookup(a, page) => {
                ops_cloud::run_dns_lookup(spec.name, action_id, &decision_id, a, page)
            }
            PlannedOrch::SummarizeThread(a) => Ok(text_tools::run_summarize_thread(a)),
            PlannedOrch::ExplainTechnical(a) => Ok(text_tools::run_explain_technical(a)),
            PlannedOrch::ReviewProse(a) => Ok(text_tools::run_review_prose(a)),
            PlannedOrch::RecordDecision(a) => Ok(text_tools::run_record_decision(self, caller, a)?),
        };

        match outcome {
            Ok(result) => {
                self.tool_event(caller, &builtin, json!({"group": spec.group.as_str()}))?;
                let mut out = base;
                if let Some(obj) = out.as_object_mut() {
                    obj.insert("status".into(), json!("completed"));
                    obj.insert("result".into(), result);
                }
                Ok(out)
            }
            Err(refused) => Ok(refused),
        }
    }
}

fn as_builtin(spec: &OrchToolSpec, action_id: &'static str) -> BuiltinTool {
    BuiltinTool {
        name: spec.name,
        action_id,
        read_only: spec.read_only,
        step: spec.step,
        description: spec.description,
    }
}

/// Ensures every tool error returned from `orch_tool_call` is mapped to a closed refusal code.
pub fn error_refusal_code(err: &WorkflowError) -> Option<RefusalCode> {
    err.stable_code().and_then(RefusalCode::parse)
}
