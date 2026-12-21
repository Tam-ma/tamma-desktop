//! Tamma's built-in tools: issues, watchers and wake-ups.
//!
//! One closed toolset, shared by a project's Tamma (its chat and wake-up turns) and the
//! project's sub-agents (through the built-in `tamma` MCP server). Each tool has a closed
//! argument schema and exactly one governance action id ([`BuiltinTool::action_id`]); every
//! call is decided by the shared decision module against that project's policy and dial:
//!
//! * **proceed** → the tool runs and returns `{"status": "completed", "result": …}`;
//! * **escalate** → nothing runs; the caller gets `{"status": "needs_you", "decision_id": …}`.
//!   Only a person at Tamma Desktop can confirm (`ToolCaller::Person { confirmed: true }`),
//!   which records a human resolution and then runs the tool;
//! * **refuse** → `{"status": "denied"}`.
//!
//! The project always comes from the caller's identity (Tamma's own project, or the project
//! bound to a sub-agent's daemon-minted token), never from tool arguments, so one project can
//! neither read nor wake another. Audit events carry abstract decision fields only.

use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::{json, Value};
use tamma_providers::{
    handoff::{ContextDocument, SuppliedContext},
    hub::{SwitchKind, SwitchRouteSpec},
};

use crate::decision::{
    action_entry_from_catalog, emit_decision_audit, AbstractContext, ActionRef, AuditEvent,
    ChoiceId, ChoiceSet, Decision, DecisionKind, DecisionModule, DecisionOutcome, DecisionRequest,
    LocalContext,
};
use crate::docs::parse;
use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::governance::shipped_catalog;
use crate::issues::{
    AlertQuery, AlertRef, AlertSource, AlertTriageState, FindKind, FindQuery, IssueChange,
    IssueContext, IssueRef, IssueState, NewIssue, Tracker, WorkItem, MAX_FIND,
};
use crate::service::{new_id, Workflows};
use crate::watch::{alert_interval, one_off_at, validate_glob, WatchSpec};

/// One built-in tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuiltinTool {
    /// The tool name Tamma uses (`issue.read`).
    pub name: &'static str,
    /// Its one governance action id.
    pub action_id: &'static str,
    pub read_only: bool,
    /// Plain-English step label (`Read the issue`).
    pub step: &'static str,
    pub description: &'static str,
}

pub(crate) const PROVIDER_SWITCH: &str = "provider.switch";
pub(crate) const SWITCH_IN_FALLBACK: &str = "tool:provider.switch";
pub(crate) const SWITCH_OUTSIDE_FALLBACK: &str = "tool:provider.switch.outside_fallback";
pub(crate) const SWITCH_DESCRIPTION: &str = "Switch the next safe turn to an eligible account. Args: target_kind (workflow, thread, self), workflow_id, thread_id, optional stage_id, account_id (or next_fallback: true), optional model, allow_outside_fallback, reason, context (summary, conversation, documents [{id?, title, content}], findings, work_state), include_chat_history, include_workflow_documents. An outside account requires all ranked fallbacks to be unavailable.";

pub trait ThreadSwitchSource: Send + Sync {
    /// Resolve only a live sub-agent in the caller's project.
    fn role(&self, project: &str, thread: &str) -> Result<String>;
    fn switch(&self, spec: SwitchRouteSpec) -> Result<Value>;
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SwitchTarget {
    Workflow,
    Thread,
    #[serde(rename = "self")]
    SelfChat,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProviderSwitchArgs {
    target_kind: SwitchTarget,
    workflow_id: Option<String>,
    stage_id: Option<String>,
    thread_id: Option<String>,
    account_id: Option<String>,
    model: Option<String>,
    context: Option<SuppliedContext>,
    #[serde(rename = "reason")]
    _reason: Option<String>,
    #[serde(default)]
    next_fallback: bool,
    #[serde(default)]
    allow_outside_fallback: bool,
    #[serde(default)]
    include_chat_history: bool,
    #[serde(default)]
    include_workflow_documents: bool,
}

/// The closed toolset.
pub const BUILTIN_TOOLS: &[BuiltinTool] = &[
    BuiltinTool {
        name: "issue.read",
        action_id: "tool:issue.read",
        read_only: true,
        step: "Read the issue",
        description: "Read an issue in full: title, body, labels, comments and linked pull requests. Args: issue (#123, owner/repo#123, a link or ENG-12).",
    },
    BuiltinTool {
        name: "issue.update",
        action_id: "tool:issue.update",
        read_only: false,
        step: "Update the issue",
        description: "Comment on an issue, open or close it, add or remove labels, link a pull request, set or clear its parent issue, or mark it as being triaged. Args: issue, and any of comment, state (open|closed), labels_add, labels_remove, link_pr, parent, clear_parent, triaging (true|false).",
    },
    BuiltinTool {
        name: "issue.create",
        action_id: "tool:issue.create",
        read_only: false,
        step: "Create an issue",
        description: "File a new issue in the project's tracker (or under a parent issue, in the parent's tracker). Args: title, and any of body, labels, parent, source_alert (dependabot:owner/repo#5).",
    },
    BuiltinTool {
        name: "issue.find",
        action_id: "tool:issue.find",
        read_only: true,
        step: "Find issues",
        description: "List issues ready for Tamma to work on, or issues and security alerts nobody has triaged, across every tracker the project has. Args: kind (ready|untriaged), limit (1-50).",
    },
    BuiltinTool {
        name: "watch.file",
        action_id: "tool:watch.file",
        read_only: false,
        step: "Watch project files",
        description: "Wake Tamma when files matching a glob in this project change. Args: path_glob (e.g. src/**/*.rs), label.",
    },
    BuiltinTool {
        name: "watch.alert",
        action_id: "tool:watch.alert",
        read_only: false,
        step: "Watch issues or alerts",
        description: "Wake Tamma when an issue query or alert source changes. Args: source (issues|security_alerts), labels, state, repo, tracker (github|linear), interval_minutes, label.",
    },
    BuiltinTool {
        name: "wake.schedule",
        action_id: "tool:wake.schedule",
        read_only: false,
        step: "Schedule a wake-up",
        description: "Wake Tamma on a schedule or once. Args: exactly one of cron (5 fields; tz UTC or ±HH:MM), at (RFC 3339) or in_minutes; label.",
    },
    BuiltinTool {
        name: "watch.list",
        action_id: "tool:watch.list",
        read_only: true,
        step: "List watchers",
        description: "List this project's watchers and wake-ups.",
    },
    BuiltinTool {
        name: PROVIDER_SWITCH,
        action_id: SWITCH_IN_FALLBACK,
        read_only: false,
        step: "Switch the provider account",
        description: SWITCH_DESCRIPTION,
    },
    BuiltinTool {
        name: "providers.limits",
        action_id: "tool:providers.limits",
        read_only: true,
        step: "Check account limits",
        description: "Check the limits of visible ACP, CLI and API accounts, including accounts outside the fallback list. See state (ok, near, out or unknown), used percent, window and reset time. No arguments.",
    },
    BuiltinTool {
        name: "providers.models",
        action_id: "tool:providers.models",
        read_only: true,
        step: "List provider models",
        description: "List all models reported by visible provider accounts. Optional args: account_id, provider, refresh (true by default; false uses the saved catalog).",
    },
    BuiltinTool {
        name: "watch.cancel",
        action_id: "tool:watch.cancel",
        read_only: false,
        step: "Cancel a watcher",
        description: "Cancel one of this project's watchers or wake-ups. Args: watch_id.",
    },
    BuiltinTool {
        name: "issue.work",
        action_id: "tool:issue.work",
        read_only: false,
        step: "Start work on the issue",
        description: "Take on an issue: read it, check it is clear, give an up-front verdict in chat and on the issue, and start work unless the person is needed first. Args: issue.",
    },
    BuiltinTool {
        name: "chat.history",
        action_id: "tool:chat.history",
        read_only: true,
        step: "Read project chat history",
        description: "Read this project's chat history between the person and Tamma, newest first. Args: before_seq (optional cursor), limit (1-100, default 50).",
    },
    BuiltinTool {
        name: "thread.history",
        action_id: "tool:thread.history",
        read_only: true,
        step: "Read thread history",
        description: "Read a thread's full paged transcript (messages, attempt outputs, metadata, and provider-switch lineage) in this project. Omit thread_id or set predecessor=true to read your predecessor/parent thread. Args: thread_id, predecessor, workflow_id, before_ordinal, limit (1-100, default 50).",
    },
    BuiltinTool {
        name: "context.search",
        action_id: "tool:context.search",
        read_only: true,
        step: "Search stored context",
        description: "Full-text search across past provider turns, outputs, tool calls, and decisions stored in this project's local context store. Args: query (required), limit (1-50, default 15).",
    },
    BuiltinTool {
        name: "context.recall",
        action_id: "tool:context.recall",
        read_only: true,
        step: "Recall session context",
        description: "Recover structured cross-provider context (working state, files touched, decisions/outcomes, and parent session chain) from recent or specific sessions. Args: thread_key (optional), include_parent (optional bool, default true), format (markdown|json, default markdown).",
    },
];

/// The built-in tool called `name`.
pub fn builtin_tool(name: &str) -> Option<&'static BuiltinTool> {
    BUILTIN_TOOLS.iter().find(|t| t.name == name)
}

/// How the governance gate answered a tool call.
#[derive(Debug)]
pub(crate) enum Governed {
    /// The call may run: the answer's fixed fields, and the id of the decision that let it.
    Proceed {
        base: Value,
        decision_id: String,
    },
    Stop(Value),
}

/// Who is calling. The project is always the caller's own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolCaller {
    /// The project's Tamma (a chat or wake-up turn).
    Tamma { project_id: String, orc_id: String },
    /// A sub-agent thread of the project (resolved from its daemon-minted token).
    Agent {
        project_id: String,
        thread_id: String,
    },
    /// A person at Tamma Desktop (a verified user session). `confirmed` approves an action
    /// that needs them.
    Person {
        project_id: String,
        principal: String,
        confirmed: bool,
    },
}

impl ToolCaller {
    pub fn project_id(&self) -> &str {
        match self {
            ToolCaller::Tamma { project_id, .. }
            | ToolCaller::Agent { project_id, .. }
            | ToolCaller::Person { project_id, .. } => project_id,
        }
    }

    /// Audit principal.
    pub fn principal(&self) -> String {
        match self {
            ToolCaller::Tamma { project_id, orc_id } => crate::orc::principal(project_id, orc_id),
            ToolCaller::Agent { thread_id, .. } => format!("agent:{thread_id}"),
            ToolCaller::Person { principal, .. } => principal.clone(),
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            ToolCaller::Tamma { .. } => "tamma",
            ToolCaller::Agent { .. } => "agent",
            ToolCaller::Person { .. } => "person",
        }
    }
}

/// A string or a list of strings (`"bug, ui"` or `["bug", "ui"]`).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(untagged)]
enum Labels {
    #[default]
    None,
    One(String),
    Many(Vec<String>),
}

impl Labels {
    fn list(self) -> Result<Vec<String>> {
        let raw: Vec<String> = match self {
            Labels::None => Vec::new(),
            Labels::One(s) => s.split(',').map(str::to_owned).collect(),
            Labels::Many(v) => v,
        };
        let mut out = Vec::new();
        for l in raw {
            let l = l.trim();
            if l.is_empty() {
                continue;
            }
            if l.len() > 100 || l.chars().any(char::is_control) {
                return Err(WorkflowError::invalid(
                    "labels must be 1–100 printable characters",
                ));
            }
            // Label names are compared without case, as trackers do.
            if !out.iter().any(|x: &String| x.eq_ignore_ascii_case(l)) {
                out.push(l.to_owned());
            }
        }
        if out.len() > MAX_LABELS {
            return Err(WorkflowError::invalid("at most 20 labels at once"));
        }
        Ok(out)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct IssueReadArgs {
    issue: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkArgs {
    issue: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct IssueUpdateArgs {
    issue: String,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    labels_add: Labels,
    #[serde(default)]
    labels_remove: Labels,
    #[serde(default)]
    comment: Option<String>,
    #[serde(default)]
    link_pr: Option<String>,
    #[serde(default)]
    parent: Option<String>,
    #[serde(default)]
    clear_parent: Option<bool>,
    #[serde(default)]
    triaging: Option<bool>,
    #[serde(default)]
    command_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct IssueCreateArgs {
    title: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    labels: Labels,
    #[serde(default)]
    parent: Option<String>,
    #[serde(default)]
    source_alert: Option<String>,
    #[serde(default)]
    command_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct IssueFindArgs {
    kind: String,
    #[serde(default)]
    limit: Option<u64>,
}

/// Most labels one call adds or removes (the trackers' own limit).
const MAX_LABELS: usize = 20;
/// Longest issue title and body Tamma files.
const MAX_NEW_TITLE: usize = 256;
const MAX_NEW_BODY: usize = 32_000;
/// Items `issue.find` returns when no limit is given.
const DEFAULT_FIND: usize = 20;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WatchFileArgs {
    path_glob: String,
    #[serde(default)]
    label: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WatchAlertArgs {
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    labels: Labels,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    repo: Option<String>,
    #[serde(default)]
    tracker: Option<String>,
    #[serde(default)]
    interval_minutes: Option<u64>,
    #[serde(default)]
    label: Option<String>,
    /// Take on each new or changed matching issue (intake with its up-front verdict) instead
    /// of only waking Tamma.
    #[serde(default)]
    start_work: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WakeArgs {
    #[serde(default)]
    cron: Option<String>,
    #[serde(default)]
    tz: Option<String>,
    #[serde(default)]
    at: Option<String>,
    #[serde(default)]
    in_minutes: Option<u64>,
    #[serde(default)]
    label: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelsArgs {
    account_id: Option<String>,
    provider: Option<String>,
    #[serde(default = "refresh_models_by_default")]
    refresh: bool,
}

fn refresh_models_by_default() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelArgs {
    watch_id: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ChatHistoryArgs {
    #[serde(default)]
    before_seq: Option<i64>,
    #[serde(default)]
    limit: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ThreadHistoryArgs {
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    predecessor: Option<bool>,
    #[serde(default)]
    workflow_id: Option<String>,
    #[serde(default)]
    before_ordinal: Option<i64>,
    #[serde(default)]
    limit: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ContextSearchArgs {
    query: String,
    #[serde(default)]
    limit: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ContextRecallArgs {
    #[serde(default)]
    thread_key: Option<String>,
    #[serde(default)]
    include_parent: Option<bool>,
    #[serde(default)]
    format: Option<String>,
}

const DEFAULT_HISTORY_LIMIT: usize = 50;
const MAX_HISTORY_LIMIT: usize = 100;
const CHAT_MESSAGE_BUDGET: usize = 16 * 1024;
const HISTORY_PAGE_BUDGET: usize = 192 * 1024;

/// Arguments validated against the tool's closed schema.
#[derive(Debug)]
enum Planned {
    IssueRead(IssueRef),
    IssueUpdate(IssueRef, IssueChange, Option<String>),
    IssueCreate(NewIssue, Option<String>),
    IssueFind(FindQuery),
    Work(IssueRef),
    Watch(WatchSpec, String),
    List,
    Cancel(String),
    Limits,
    Switch(Box<ProviderSwitchArgs>),
    Models(ModelsArgs),
    ChatHistory {
        before_seq: Option<i64>,
        limit: usize,
    },
    ThreadHistory {
        thread_id: Option<String>,
        predecessor: bool,
        workflow_id: Option<String>,
        before_ordinal: Option<i64>,
        limit: u32,
    },
    ContextSearch {
        query: String,
        limit: usize,
    },
    ContextRecall {
        thread_key: Option<String>,
        include_parent: bool,
        format: String,
    },
}

impl Planned {
    /// The concrete subject (stays local; never in audit events).
    fn subject(&self) -> Option<String> {
        match self {
            Planned::IssueRead(r) | Planned::IssueUpdate(r, ..) | Planned::Work(r) => {
                Some(r.display())
            }
            Planned::IssueCreate(new, _) => new.parent.as_ref().map(IssueRef::display),
            Planned::Cancel(id) => Some(id.clone()),
            Planned::Watch(_, label) => Some(label.clone()),
            Planned::Switch(args) => args.thread_id.clone().or_else(|| args.workflow_id.clone()),
            Planned::ThreadHistory { thread_id, .. } => thread_id.clone(),
            Planned::ContextRecall { thread_key, .. } => thread_key.clone(),
            Planned::List
            | Planned::Limits
            | Planned::Models(_)
            | Planned::IssueFind(_)
            | Planned::ChatHistory { .. }
            | Planned::ContextSearch { .. } => None,
        }
    }

    /// GitHub repositories this call changes, named outright (`owner/name#12`). Reads are
    /// not listed: reading another repository is fine.
    fn changed_repos(&self) -> Vec<&str> {
        let refs: Vec<&IssueRef> = match self {
            Planned::IssueUpdate(r, change, _) => std::iter::once(r)
                .chain(change.set_parent.as_ref())
                .collect(),
            Planned::IssueCreate(new, _) => new.parent.iter().collect(),
            Planned::Work(r) => vec![r],
            _ => Vec::new(),
        };
        refs.into_iter()
            .filter(|r| r.tracker == Tracker::Github)
            .filter_map(|r| r.repo.as_deref())
            .collect()
    }

    /// A watcher that starts work on the issues it finds.
    fn starts_work(&self) -> bool {
        matches!(
            self,
            Planned::Watch(
                WatchSpec::Alert {
                    start_work: true,
                    ..
                },
                _
            )
        )
    }
}

fn args_object(args: Value) -> Value {
    if args.is_null() {
        json!({})
    } else {
        args
    }
}

fn plan(tool: &BuiltinTool, args: Value, now_ms: i64) -> Result<Planned> {
    let args = args_object(args);
    Ok(match tool.name {
        "issue.read" => {
            let a: IssueReadArgs = parse(args)?;
            Planned::IssueRead(IssueRef::parse(&a.issue)?)
        }
        "issue.work" => {
            let a: WorkArgs = parse(args)?;
            Planned::Work(IssueRef::parse(&a.issue)?)
        }
        "issue.update" => {
            let a: IssueUpdateArgs = parse(args)?;
            let issue = IssueRef::parse(&a.issue)?;
            let state = match a.state.as_deref().map(str::trim) {
                None | Some("") => None,
                Some("open") => Some(IssueState::Open),
                Some("closed") => Some(IssueState::Closed),
                Some(_) => return Err(WorkflowError::invalid("`state` must be open or closed")),
            };
            let comment = match a.comment {
                Some(c) if c.trim().is_empty() => None,
                Some(c) if c.chars().count() > 16_000 => {
                    return Err(WorkflowError::invalid("`comment` exceeds 16000 characters"))
                }
                other => other,
            };
            let link_pr = match a.link_pr.map(|p| p.trim().to_owned()) {
                Some(p) if p.is_empty() => None,
                Some(p) if p.len() > 300 || p.chars().any(char::is_control) => {
                    return Err(WorkflowError::invalid(
                        "`link_pr` must be a pull request reference or link",
                    ))
                }
                other => other,
            };
            let set_parent = match a.parent.as_deref().map(str::trim) {
                None | Some("") => None,
                Some(p) => Some(IssueRef::parse(p)?),
            };
            let clear_parent = a.clear_parent.unwrap_or(false);
            if set_parent.is_some() && clear_parent {
                return Err(WorkflowError::invalid(
                    "give either `parent` or `clear_parent`, not both",
                ));
            }
            let labels_add = a.labels_add.list()?;
            let labels_remove = a.labels_remove.list()?;
            // The triaging marker is a label on GitHub and Linear: it counts toward the cap.
            let with_marker = |labels: &[String], marked: bool| {
                labels.len()
                    + usize::from(
                        marked
                            && !labels
                                .iter()
                                .any(|l| l.eq_ignore_ascii_case(crate::issues::TRIAGING_LABEL)),
                    )
            };
            if with_marker(&labels_add, a.triaging == Some(true)) > MAX_LABELS
                || with_marker(&labels_remove, a.triaging == Some(false)) > MAX_LABELS
            {
                return Err(WorkflowError::invalid(
                    "at most 20 labels at once, counting the triaging marker: add or remove at most 19 with `triaging`",
                ));
            }
            let change = IssueChange {
                state,
                labels_add,
                labels_remove,
                comment,
                link_pr,
                set_parent,
                clear_parent,
                triaging: a.triaging,
            };
            if change.is_empty() {
                return Err(WorkflowError::invalid(
                    "say what to change: comment, state, labels_add, labels_remove, link_pr, parent, clear_parent or triaging",
                ));
            }
            if let Some(cid) = &a.command_id {
                crate::service::stable_id("command_id", cid)?;
            }
            Planned::IssueUpdate(issue, change, a.command_id)
        }
        "issue.create" => {
            let a: IssueCreateArgs = parse(args)?;
            let title = a.title.trim().to_owned();
            if title.is_empty()
                || title.chars().count() > MAX_NEW_TITLE
                || title.chars().any(char::is_control)
            {
                return Err(WorkflowError::invalid(format!(
                    "`title` must be 1-{MAX_NEW_TITLE} characters on one line"
                )));
            }
            let body = a.body.unwrap_or_default();
            if body.chars().count() > MAX_NEW_BODY {
                return Err(WorkflowError::invalid(format!(
                    "`body` exceeds {MAX_NEW_BODY} characters"
                )));
            }
            let parent = match a.parent.as_deref().map(str::trim) {
                None | Some("") => None,
                Some(p) => Some(IssueRef::parse(p)?),
            };
            let source_alert = match a.source_alert.as_deref().map(str::trim) {
                None | Some("") => None,
                Some(raw) => Some(AlertRef::parse(raw)?),
            };
            if let Some(cid) = &a.command_id {
                crate::service::stable_id("command_id", cid)?;
            }
            Planned::IssueCreate(
                NewIssue {
                    title,
                    body,
                    labels: a.labels.list()?,
                    parent,
                    source_alert,
                },
                a.command_id,
            )
        }
        "issue.find" => {
            let a: IssueFindArgs = parse(args)?;
            let kind = match a.kind.trim() {
                "ready" => FindKind::Ready,
                "untriaged" => FindKind::Untriaged,
                _ => return Err(WorkflowError::invalid("`kind` must be ready or untriaged")),
            };
            let limit = match a.limit {
                None => DEFAULT_FIND,
                Some(n) if (1..=MAX_FIND as u64).contains(&n) => n as usize,
                Some(_) => {
                    return Err(WorkflowError::invalid(format!(
                        "`limit` must be 1-{MAX_FIND}"
                    )))
                }
            };
            Planned::IssueFind(FindQuery { kind, limit })
        }
        "watch.file" => {
            let a: WatchFileArgs = parse(args)?;
            let glob = validate_glob(&a.path_glob)?;
            let label = a.label.unwrap_or_else(|| glob.clone());
            Planned::Watch(WatchSpec::File { path_glob: glob }, label)
        }
        "watch.alert" => {
            let a: WatchAlertArgs = parse(args)?;
            let source = match a.source.as_deref().unwrap_or("issues") {
                "issues" => AlertSource::Issues,
                "security_alerts" => AlertSource::SecurityAlerts,
                _ => {
                    return Err(WorkflowError::invalid(
                        "`source` must be issues or security_alerts",
                    ))
                }
            };
            let tracker = match a.tracker.as_deref() {
                None | Some("github") => None,
                Some("linear") if source == AlertSource::Issues => Some(Tracker::Linear),
                Some(_) => {
                    return Err(WorkflowError::invalid(
                        "`tracker` must be github or linear (linear watches issues only)",
                    ))
                }
            };
            let state = match a.state.as_deref() {
                None => None,
                Some(s @ ("open" | "closed" | "all")) => Some(s.to_owned()),
                Some(_) => {
                    return Err(WorkflowError::invalid(
                        "`state` must be open, closed or all",
                    ))
                }
            };
            if let Some(repo) = &a.repo {
                if IssueRef::parse(&format!("{repo}#1"))
                    .ok()
                    .and_then(|r| r.repo)
                    .is_none()
                {
                    return Err(WorkflowError::invalid("`repo` must be owner/name"));
                }
            }
            let labels = a.labels.list()?;
            let start_work = a.start_work.unwrap_or(false);
            if start_work && source != AlertSource::Issues {
                return Err(WorkflowError::invalid(
                    "`start_work` applies to issue watchers only",
                ));
            }
            if start_work && labels.is_empty() {
                return Err(WorkflowError::invalid(
                    "`start_work` needs at least one label, so Tamma only takes on issues marked for it",
                ));
            }
            let label = a.label.unwrap_or_else(|| match source {
                AlertSource::SecurityAlerts => "Security alerts".into(),
                AlertSource::Issues if labels.is_empty() => "Issues".into(),
                AlertSource::Issues => format!("Issues labelled {}", labels.join(", ")),
            });
            Planned::Watch(
                WatchSpec::Alert {
                    query: AlertQuery {
                        source,
                        labels,
                        state,
                        repo: a.repo,
                        tracker,
                    },
                    interval_minutes: alert_interval(a.interval_minutes),
                    start_work,
                },
                label,
            )
        }
        "wake.schedule" => {
            let a: WakeArgs = parse(args)?;
            let spec = match (&a.cron, &a.at, a.in_minutes) {
                (Some(expr), None, None) => {
                    crate::schedule::Cron::parse(expr).map_err(WorkflowError::invalid)?;
                    let tz = a.tz.clone().unwrap_or_else(|| "UTC".into());
                    crate::schedule::parse_offset(&tz).map_err(WorkflowError::invalid)?;
                    WatchSpec::Wake {
                        cron: Some(expr.clone()),
                        tz: Some(tz),
                        at_ms: None,
                    }
                }
                (None, at, mins) => WatchSpec::Wake {
                    cron: None,
                    tz: None,
                    at_ms: Some(one_off_at(at.as_deref(), mins, now_ms)?),
                },
                _ => {
                    return Err(WorkflowError::invalid(
                        "give exactly one of `cron`, `at` or `in_minutes`",
                    ))
                }
            };
            let label = a.label.unwrap_or_else(|| "Wake-up".into());
            Planned::Watch(spec, label)
        }
        "watch.list" => {
            let _: NoArgs = parse(args)?;
            Planned::List
        }
        PROVIDER_SWITCH => Planned::Switch(Box::new(parse(args)?)),
        "providers.limits" => {
            let _: NoArgs = parse(args)?;
            Planned::Limits
        }
        "providers.models" => {
            let mut a: ModelsArgs = parse(args)?;
            for (name, filter) in [
                ("account_id", &mut a.account_id),
                ("provider", &mut a.provider),
            ] {
                if let Some(value) = filter {
                    let trimmed = value.trim();
                    if trimmed.is_empty()
                        || value.len() > 128
                        || value.chars().any(char::is_control)
                    {
                        return Err(WorkflowError::invalid(format!(
                            "`{name}` must be nonblank, at most 128 bytes, and contain no control characters"
                        )));
                    }
                    if trimmed.len() != value.len() {
                        *value = trimmed.to_owned();
                    }
                }
            }
            Planned::Models(a)
        }
        "watch.cancel" => {
            let a: CancelArgs = parse(args)?;
            Planned::Cancel(a.watch_id)
        }
        "chat.history" => {
            let a: ChatHistoryArgs = parse(args)?;
            if let Some(seq) = a.before_seq {
                if seq <= 0 {
                    return Err(WorkflowError::invalid("`before_seq` must be positive"));
                }
            }
            let limit = match a.limit {
                None => DEFAULT_HISTORY_LIMIT,
                Some(n) if (1..=MAX_HISTORY_LIMIT as u64).contains(&n) => n as usize,
                Some(_) => {
                    return Err(WorkflowError::invalid(format!(
                        "`limit` must be 1-{MAX_HISTORY_LIMIT}"
                    )))
                }
            };
            Planned::ChatHistory {
                before_seq: a.before_seq,
                limit,
            }
        }
        "thread.history" => {
            let a: ThreadHistoryArgs = parse(args)?;
            if let Some(ord) = a.before_ordinal {
                if ord <= 0 {
                    return Err(WorkflowError::invalid("`before_ordinal` must be positive"));
                }
            }
            let thread_id = match a.thread_id {
                Some(id) => {
                    let trimmed = id.trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        crate::service::stable_id("thread_id", trimmed)?;
                        Some(trimmed.to_owned())
                    }
                }
                None => None,
            };
            let workflow_id = match a.workflow_id {
                Some(id) => {
                    let trimmed = id.trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        crate::service::stable_id("workflow_id", trimmed)?;
                        Some(trimmed.to_owned())
                    }
                }
                None => None,
            };
            let limit = match a.limit {
                None => DEFAULT_HISTORY_LIMIT as u32,
                Some(n) if (1..=MAX_HISTORY_LIMIT as u64).contains(&n) => n as u32,
                Some(_) => {
                    return Err(WorkflowError::invalid(format!(
                        "`limit` must be 1-{MAX_HISTORY_LIMIT}"
                    )))
                }
            };
            Planned::ThreadHistory {
                thread_id,
                predecessor: a.predecessor.unwrap_or(false),
                workflow_id,
                before_ordinal: a.before_ordinal,
                limit,
            }
        }
        "context.search" => {
            let a: ContextSearchArgs = parse(args)?;
            let query = a.query.trim().to_owned();
            if query.is_empty() {
                return Err(WorkflowError::invalid("`query` must not be empty"));
            }
            if query.chars().count() > 500 {
                return Err(WorkflowError::invalid("`query` exceeds 500 characters"));
            }
            let limit = match a.limit {
                None => 15,
                Some(n) if (1..=50).contains(&n) => n as usize,
                Some(_) => return Err(WorkflowError::invalid("`limit` must be 1-50")),
            };
            Planned::ContextSearch { query, limit }
        }
        "context.recall" => {
            let a: ContextRecallArgs = parse(args)?;
            let thread_key = a
                .thread_key
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            let format = match a.format.as_deref().map(str::trim) {
                None | Some("") | Some("markdown") => "markdown".to_owned(),
                Some("json") => "json".to_owned(),
                Some(_) => {
                    return Err(WorkflowError::invalid(
                        "`format` must be `markdown` or `json`",
                    ))
                }
            };
            Planned::ContextRecall {
                thread_key,
                include_parent: a.include_parent.unwrap_or(true),
                format,
            }
        }
        other => return Err(WorkflowError::invalid(format!("unknown tool `{other}`"))),
    })
}

impl Workflows {
    fn own_switch_workflow(&self, project: &str, id: &str) -> Result<crate::engine::WorkflowRow> {
        let row = self.read(|conn| crate::engine::load_workflow(conn, id))?;
        if row.project_id != project {
            return Err(WorkflowError::invalid(
                "Choose a workflow in the active project.",
            ));
        }
        Ok(row)
    }

    fn switch_spec(
        &self,
        hub: &tamma_providers::ProviderHub,
        project: &str,
        args: &ProviderSwitchArgs,
    ) -> Result<SwitchRouteSpec> {
        if (args.stage_id.is_some() && !matches!(args.target_kind, SwitchTarget::Workflow))
            || (args.thread_id.is_some() && !matches!(args.target_kind, SwitchTarget::Thread))
        {
            return Err(WorkflowError::invalid(
                "The target ids do not match target_kind.",
            ));
        }
        let (workflow_id, stage_id, role) = match args.target_kind {
            SwitchTarget::SelfChat => (
                crate::ports::chat_route(project),
                None,
                "orchestrator".into(),
            ),
            SwitchTarget::Thread => {
                let id = args
                    .thread_id
                    .as_deref()
                    .ok_or_else(|| WorkflowError::invalid("Choose a thread_id."))?;
                let role = self.thread_switch_source()?.role(project, id)?;
                (id.to_owned(), None, role)
            }
            SwitchTarget::Workflow => {
                use crate::engine::StageDef;
                let id = args
                    .workflow_id
                    .as_deref()
                    .ok_or_else(|| WorkflowError::invalid("Choose a workflow_id."))?;
                let wf = self.own_switch_workflow(project, id)?;
                if !matches!(wf.status.as_str(), "running" | "waiting" | "escalated") {
                    return Err(WorkflowError::conflict(
                        "This workflow has no active stage to switch.",
                    ));
                }
                let stage = wf.graph.get(wf.stage_index).ok_or_else(|| {
                    WorkflowError::invalid("This workflow has no active stage to switch.")
                })?;
                if args.stage_id.as_deref().is_some_and(|id| id != stage.id()) {
                    return Err(WorkflowError::conflict(
                        "That stage is no longer the active stage.",
                    ));
                }
                let initial_role = match stage {
                    StageDef::Lifecycle { spec, review_of } => {
                        if review_of.is_some() {
                            "reviewer"
                        } else {
                            &spec.role
                        }
                    }
                    StageDef::Implement { .. } => "implementer",
                    StageDef::VisualVerify { role, .. } => role,
                    _ => {
                        return Err(WorkflowError::invalid(
                            "This stage has no local stage agent to switch.",
                        ))
                    }
                };
                let role = hub
                    .route_role(id, project, stage.id())
                    .unwrap_or_else(|| initial_role.to_owned());
                (id.to_owned(), Some(stage.id().to_owned()), role)
            }
        };
        Ok(SwitchRouteSpec {
            workflow_id,
            project_id: project.to_owned(),
            role,
            stage_id,
            target_instance_id: args.account_id.clone(),
            target_model: args.model.clone(),
            next_fallback: args.next_fallback,
            allow_outside_fallback: args.allow_outside_fallback,
            authorized_kind: None,
            context: None,
        })
    }

    fn switch_context(
        &self,
        project: &str,
        args: ProviderSwitchArgs,
    ) -> Result<Option<SuppliedContext>> {
        if !args.include_chat_history && !args.include_workflow_documents {
            return Ok(args.context.map(SuppliedContext::sanitize_and_bound));
        }
        let mut context = args.context.unwrap_or_default().sanitize_and_bound();
        if args.include_chat_history {
            let history = self.read(|conn| {
                let mut query = conn.prepare(
                    "SELECT direction, body FROM (SELECT seq, direction, body FROM orc_messages
                       WHERE project_id = ?1 AND channel = 'chat' AND kind IN ('user', 'orc', 'reply')
                       ORDER BY seq DESC LIMIT 8) ORDER BY seq",
                )?;
                let rows = query
                    .query_map([project], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                    })?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                Ok(rows)
            })?;
            let mut excerpt = context.conversation.take().unwrap_or_default();
            for (direction, body) in history {
                let body = serde_json::from_str::<Value>(&body).unwrap_or_default();
                if let Some(text) = body["text"].as_str() {
                    let snippet = SuppliedContext {
                        summary: Some(text.to_owned()),
                        ..Default::default()
                    }
                    .sanitize_and_bound()
                    .summary
                    .unwrap_or_default();
                    let speaker = if direction == "inbound" {
                        "User"
                    } else {
                        "Tamma"
                    };
                    excerpt.push_str(&format!("\n{speaker}: {snippet}"));
                }
            }
            context.conversation = Some(excerpt);
        }
        if args.include_workflow_documents {
            let id = args.workflow_id.as_deref().ok_or_else(|| {
                WorkflowError::invalid("Choose a workflow_id to include its documents.")
            })?;
            let wf = self.own_switch_workflow(project, id)?;
            let active = wf.graph.get(wf.stage_index);
            let stage = active
                .map(crate::engine::StageDef::id)
                .unwrap_or("complete");
            // A switch of the workflow's own step: the documents that step reads come in its
            // own inputs, whole (or to their input cap). A 2 KiB clipped copy beside them only
            // competes with the real one, so they are named, not repeated (#525).
            let given = match (args.target_kind, active) {
                (SwitchTarget::Workflow, Some(stage)) => stage_documents(stage),
                _ => Vec::new(),
            };
            let state = format!(
                "Workflow {} is {} at stage {}.",
                wf.workflow_id, wf.status, stage
            );
            context.work_state = Some(match context.work_state {
                Some(previous) => format!("{state}\n{previous}"),
                None => state,
            });
            self.read(|conn| {
                for (stage, id) in wf.accepted.iter().take(SuppliedContext::MAX_DOCUMENTS) {
                    let document = crate::docs::require_document(conn, id)?;
                    if document.envelope.workflow_id != wf.workflow_id {
                        continue;
                    }
                    if given.iter().any(|g| g == stage) {
                        context.documents.push(ContextDocument {
                            id: Some(id.clone()),
                            title: stage.clone(),
                            content: "Given whole in this step's own inputs; not repeated here."
                                .to_owned(),
                        });
                        continue;
                    }
                    let content = serde_json::to_string(&document.envelope.body)?;
                    if document.envelope.document_type
                        == crate::documents::DocumentTypeKey::Findings
                    {
                        context.findings.push(content.clone());
                    }
                    context.documents.push(ContextDocument {
                        id: Some(id.clone()),
                        title: stage.clone(),
                        content,
                    });
                }
                Ok(())
            })?;
        }
        // Enrich provider-switch handoff with structured Store B recall (working state, files
        // touched, failed attempts to avoid) whenever a specific thread or workflow is in scope.
        if let Some(ctx_src) = self.context_source() {
            let thread_key = args
                .thread_id
                .as_deref()
                .map(|id| format!("t:{id}"))
                .or_else(|| args.workflow_id.as_deref().map(|id| format!("w:{id}")));
            if let Some(thread_key) = thread_key.as_deref() {
                if let Ok(recall) = ctx_src.recall(project, Some(thread_key), true, "json") {
                    let md = recall.get("markdown").and_then(Value::as_str);
                    let mut files: Vec<String> = Vec::new();
                    let mut failed: Vec<String> = Vec::new();
                    if let Some(first) = recall
                        .get("chain")
                        .and_then(Value::as_array)
                        .and_then(|arr| arr.first())
                    {
                        if let Some(fm) = first
                            .pointer("/snapshot/files_modified")
                            .and_then(Value::as_array)
                        {
                            for f in fm.iter().take(25) {
                                if let Some(p) = f.get("path").and_then(Value::as_str) {
                                    files.push(p.to_owned());
                                }
                            }
                        }
                        if let Some(groups) =
                            first.pointer("/decisions/groups").and_then(Value::as_array)
                        {
                            for g in groups {
                                if g.get("all_succeeded").and_then(Value::as_bool) == Some(false) {
                                    let p = g.get("prompt").and_then(Value::as_str).unwrap_or("");
                                    let o = g
                                        .get("outcome_summary")
                                        .and_then(Value::as_str)
                                        .unwrap_or("");
                                    if !p.is_empty() || !o.is_empty() {
                                        failed.push(format!("{p}: {o}"));
                                    }
                                }
                            }
                        }
                    }
                    if md.is_some_and(|s| !s.contains("No stored context found"))
                        || !files.is_empty()
                        || !failed.is_empty()
                    {
                        context = context.with_recall_snapshot(md, &files, &failed);
                    }
                }
            }
        }
        Ok(Some(context.sanitize_and_bound()))
    }

    /// Builds the governed request for `tool` in `project_id` (abstract view only for remote
    /// deciders; the subject stays in [`LocalContext`]).
    pub(crate) fn tool_request(
        &self,
        project_id: &str,
        tool: &BuiltinTool,
        subject: Option<String>,
    ) -> Result<(DecisionRequest, u8)> {
        let policy = self.read(crate::policy::load_policy)?;
        let dial = policy.global_dial;
        let (mut entry, category, traits) =
            action_entry_from_catalog(shipped_catalog(), &policy, tool.action_id, dial);
        // A disabled action is refused outright: nobody, not even a person, can confirm it
        // from a tool call. Re-enabling it is a policy change.
        let resolved =
            crate::governance::resolve_threshold(shipped_catalog(), &policy, tool.action_id, dial);
        if resolved.decision == crate::governance::Decision::Denied {
            entry = entry.with_refused(
                true,
                Some(crate::decision::DecisionReason::new(
                    crate::decision::ReasonCode::PolicyDisabled,
                )),
            );
        }
        let level = entry.level.unwrap_or(crate::decision::ALWAYS_HUMAN);
        let mut abstract_view = AbstractContext::new(tool.action_id, category, level);
        abstract_view.traits = traits;
        Ok((
            DecisionRequest {
                project_id: project_id.to_owned(),
                run_id: String::new(),
                kind: DecisionKind::ToolApproval,
                action: ActionRef::from_entry(entry),
                concrete: LocalContext {
                    subject_id: subject,
                    tool_name: Some(tool.name.to_owned()),
                    ..LocalContext::default()
                },
                abstract_view,
                choices: ChoiceSet::tool_approval(),
            },
            dial,
        ))
    }

    /// Dry run: what would happen if `project_id` called `tool_name` now (rules only, no audit,
    /// no remote decider, nothing runs).
    pub fn builtin_tool_preview(&self, project_id: &str, tool_name: &str) -> Result<Decision> {
        if crate::orch_tools::orch_tool(tool_name).is_some() {
            return self.orch_tool_preview(project_id, tool_name);
        }
        let tool = builtin_tool(tool_name)
            .ok_or_else(|| WorkflowError::invalid(format!("unknown tool `{tool_name}`")))?;
        let (req, dial) = self.tool_request(project_id, tool, None)?;
        Ok(DecisionModule::with_rules(dial).preview(&req))
    }

    /// Calls one built-in tool for `caller` (see the module docs).
    pub fn builtin_tool_call(
        &self,
        caller: &ToolCaller,
        tool_name: &str,
        args: Value,
    ) -> Result<Value> {
        self.builtin_tool_call_claimed(caller, tool_name, args, None)
    }

    /// [`Self::builtin_tool_call`] for `issue.work` on a queued issue the start-work queue has
    /// already claimed (`claim` is its intake id). The claim never comes from tool arguments.
    pub(crate) fn builtin_tool_call_claimed(
        &self,
        caller: &ToolCaller,
        tool_name: &str,
        args: Value,
        claim: Option<&str>,
    ) -> Result<Value> {
        self.builtin_tool_call_with(caller, tool_name, args, claim, None)
    }

    /// [`Self::builtin_tool_call`] for a Tamma turn's own call: an `issue.work` it makes is
    /// refused, in the start's own transaction, while `thread` has an open requirements run
    /// (#529).
    pub(crate) fn builtin_tool_call_unless_requirements_open(
        &self,
        caller: &ToolCaller,
        tool_name: &str,
        args: Value,
        thread: &str,
    ) -> Result<Value> {
        self.builtin_tool_call_with(caller, tool_name, args, None, Some(thread))
    }

    fn builtin_tool_call_with(
        &self,
        caller: &ToolCaller,
        tool_name: &str,
        args: Value,
        claim: Option<&str>,
        unless_open_on: Option<&str>,
    ) -> Result<Value> {
        if crate::orch_tools::orch_tool(tool_name).is_some() {
            return self.orch_tool_call(caller, tool_name, args);
        }
        let project_id = caller.project_id().to_owned();
        crate::service::stable_id("project_id", &project_id)?;
        let tool = builtin_tool(tool_name)
            .ok_or_else(|| WorkflowError::invalid(format!("unknown tool `{tool_name}`")))?;
        // A secret value Tamma holds (or saved) never leaves through a tool: not in a comment,
        // a label, a watcher name, or the events and records the call leaves behind.
        if tamma_secrets::guard::json_has_secret(&args) {
            return Err(WorkflowError::invalid(
                "this can't include a secret value; keep secrets in the keychain",
            ));
        }
        let planned = plan(tool, args, self.now_ms())?;
        if matches!(planned, Planned::Switch(_)) && matches!(caller, ToolCaller::Agent { .. }) {
            return Ok(
                json!({"tool": tool.name, "status": "denied", "reason": "Ask Tamma in the project chat to switch accounts."}),
            );
        }
        let mut governed_tool = *tool;
        let switch = if let Planned::Switch(args) = &planned {
            let hub = self
                .cfg
                .ports
                .hub
                .as_ref()
                .ok_or_else(|| WorkflowError::invalid("No provider hub is available."))?;
            let mut spec = self.switch_spec(hub, &project_id, args)?;
            let preview = hub.preview_switch(&spec).map_err(switch_error)?;
            governed_tool.action_id = match preview.kind {
                SwitchKind::InFallback => SWITCH_IN_FALLBACK,
                SwitchKind::OutsideFallback => SWITCH_OUTSIDE_FALLBACK,
            };
            spec.next_fallback = false;
            spec.target_instance_id = Some(preview.selection.instance_id);
            spec.target_model = Some(preview.selection.model);
            spec.authorized_kind = Some(preview.kind);
            Some((spec, hub))
        } else {
            None
        };
        let tool = &governed_tool;
        // Issues anyone can file must not start work on their own unless the person set
        // that up themselves: only a person at Tamma Desktop creates a start-work watcher.
        if planned.starts_work() && !matches!(caller, ToolCaller::Person { .. }) {
            return Ok(json!({
                "tool": tool.name,
                "action_id": tool.action_id,
                "status": "denied",
                "reason": "Only you can set up a watcher that starts work on issues. Create it from Tamma Desktop.",
            }));
        }
        // Taking on an issue starts a flow: the project's Tamma and the person decide that,
        // never one of the agents working inside it.
        if matches!(planned, Planned::Work(_)) && matches!(caller, ToolCaller::Agent { .. }) {
            return Ok(json!({
                "tool": tool.name,
                "action_id": tool.action_id,
                "status": "denied",
                "reason": "Agents cannot take on issues. Ask Tamma in the project chat instead.",
            }));
        }
        // Filing and finding issues are not open to agents yet.
        if matches!(planned, Planned::IssueCreate(..) | Planned::IssueFind(_))
            && matches!(caller, ToolCaller::Agent { .. })
        {
            return Ok(json!({
                "tool": tool.name,
                "action_id": tool.action_id,
                "status": "denied",
                "reason": "Agents cannot file or look for issues yet. Ask Tamma in the project chat instead.",
            }));
        }
        let (mut req, dial) = self.tool_request(&project_id, tool, planned.subject())?;
        // A project's Tamma changes only its own project's issues: another project's work
        // goes through that project's own thread.
        if matches!(caller, ToolCaller::Tamma { .. }) {
            let changed = planned.changed_repos();
            if !changed.is_empty() {
                let own = tamma_providers::own_scope::OwnScope {
                    repos: self.project_repos(&project_id)?,
                }
                .github_slugs();
                if changed
                    .iter()
                    .any(|r| !own.contains(&r.to_ascii_lowercase()))
                {
                    req.action
                        .additional
                        .push(tamma_providers::own_scope::refusal(
                            tamma_providers::own_scope::TRACKER_WRITE,
                        ));
                }
            }
        }
        let base = match self.govern_tool_call(caller, tool, &req, dial)? {
            Governed::Proceed { base, .. } => base,
            Governed::Stop(answer) => return Ok(answer),
        };
        let with = |mut v: Value, extra: Value| {
            if let (Some(o), Value::Object(e)) = (v.as_object_mut(), extra) {
                o.extend(e);
            }
            v
        };
        let result = if let (Planned::Switch(args), Some((mut spec, hub))) = (&planned, switch) {
            spec.context = self.switch_context(&project_id, (**args).clone())?;
            let result = match args.target_kind {
                SwitchTarget::Thread => self.thread_switch_source()?.switch(spec)?,
                SwitchTarget::Workflow | SwitchTarget::SelfChat => {
                    let result = hub.switch_route(spec).map_err(switch_error)?;
                    if matches!(args.target_kind, SwitchTarget::Workflow) {
                        self.resume_limits_wait_for_stage(
                            result["workflow_id"].as_str().unwrap_or_default(),
                            result["stage_id"].as_str().unwrap_or_default(),
                        )?;
                    }
                    result
                }
            };
            self.tool_event(caller, tool, json!({"switchKind": result["switch_kind"]}))?;
            result
        } else {
            self.run_builtin(caller, tool, planned, claim, unless_open_on)?
        };
        Ok(with(base, json!({"status": "completed", "result": result})))
    }

    /// Decides one governed tool call and records the decision. `Proceed` carries the answer's
    /// fixed fields (`tool`, `action_id`, `decision_id`); `Stop` is the whole answer of a call
    /// that was refused or is held for the person.
    pub(crate) fn govern_tool_call(
        &self,
        caller: &ToolCaller,
        tool: &BuiltinTool,
        req: &DecisionRequest,
        dial: u8,
    ) -> Result<Governed> {
        self.govern_tool_call_with(caller, tool, req, dial, &mut |_, _| Ok(false))
    }

    /// Decides one tool call without recording anything, so a caller can see a refusal before
    /// it does any work of its own. [`Self::record_tool_call`] records it.
    pub(crate) fn decide_tool_call(req: &DecisionRequest, dial: u8) -> (Decision, AuditEvent) {
        DecisionModule::with_rules(dial).decide_with_audit(req)
    }

    /// [`Self::govern_tool_call`] where `answer` may answer an ask a person would otherwise
    /// get. It runs only for an ask (never for a refusal or a call that may run anyway), inside
    /// the transaction that records the ask, with that ask's decision id; it records its own
    /// answer there and returns whether it gave one.
    pub(crate) fn govern_tool_call_with(
        &self,
        caller: &ToolCaller,
        tool: &BuiltinTool,
        req: &DecisionRequest,
        dial: u8,
        answer: &mut dyn FnMut(&rusqlite::Connection, &AuditEvent) -> Result<bool>,
    ) -> Result<Governed> {
        self.record_tool_call(caller, tool, Self::decide_tool_call(req, dial), answer)
    }

    /// Records a decision made by [`Self::decide_tool_call`] (see
    /// [`Self::govern_tool_call_with`]).
    pub(crate) fn record_tool_call(
        &self,
        caller: &ToolCaller,
        tool: &BuiltinTool,
        (decision, audit): (Decision, AuditEvent),
        answer: &mut dyn FnMut(&rusqlite::Connection, &AuditEvent) -> Result<bool>,
    ) -> Result<Governed> {
        let project_id = caller.project_id();
        let confirmed = matches!(
            caller,
            ToolCaller::Person {
                confirmed: true,
                ..
            }
        );
        let human = confirmed && decision.outcome == DecisionOutcome::Escalate;
        let answered = self.tx(|tx| {
            emit_decision_audit(tx, &audit)?;
            let answered =
                decision.outcome == DecisionOutcome::Escalate && !human && answer(tx, &audit)?;
            if human {
                let resolution = AuditEvent::human_resolution(
                    project_id,
                    "",
                    DecisionKind::ToolApproval,
                    &audit.action_id,
                    &audit.action_label,
                    decision.level,
                    decision.dial,
                    DecisionOutcome::Proceed,
                    ChoiceId::allow_once(),
                );
                emit_decision_audit(tx, &resolution)?;
            }
            Ok(answered)
        })?;
        let base = json!({
            "tool": tool.name,
            "action_id": tool.action_id,
            "decision_id": decision.audit_id,
        });
        let with = |mut v: Value, extra: Value| {
            if let (Some(o), Value::Object(e)) = (v.as_object_mut(), extra) {
                o.extend(e);
            }
            v
        };
        match decision.outcome {
            DecisionOutcome::Refuse => Ok(Governed::Stop(with(
                base,
                json!({
                    "status": "denied",
                    "code": crate::orch_tools::RefusalCode::PolicyDenied.as_str(),
                    "reason": decision.reason.message(),
                }),
            ))),
            DecisionOutcome::Escalate if !human && !answered => Ok(Governed::Stop(with(
                base,
                json!({
                    "status": "needs_you",
                    "code": crate::orch_tools::RefusalCode::ApprovalRequired.as_str(),
                    "reason": decision.reason.message(),
                    "message": format!("{} needs your OK at the current automation level.", tool.step),
                }),
            ))),
            _ => Ok(Governed::Proceed {
                base,
                decision_id: decision.audit_id,
            }),
        }
    }

    /// Runs an already governed tool call.
    fn run_builtin(
        &self,
        caller: &ToolCaller,
        tool: &BuiltinTool,
        planned: Planned,
        claim: Option<&str>,
        unless_open_on: Option<&str>,
    ) -> Result<Value> {
        let project_id = caller.project_id();
        let ctx = || -> Result<IssueContext> {
            Ok(IssueContext {
                project_id: project_id.to_owned(),
                repo_path: self.known_project_folder(project_id)?,
                tracked_repos: self.project_repos(project_id)?,
            })
        };
        let port = |e: crate::ports::PortError| {
            if e.reason.as_deref() == Some("GOVERNANCE.CONFIRMATION_REQUIRED") {
                return WorkflowError::invalid(
                    "Changing this issue needs your OK at the current automation level.",
                );
            }
            WorkflowError::invalid(tamma_core::redact::sanitize(&e.message, 600))
        };
        // Only a person's explicit confirmation counts as one for the tracker's own rules.
        let confirmed = matches!(
            caller,
            ToolCaller::Person {
                confirmed: true,
                ..
            }
        );
        match planned {
            Planned::IssueRead(issue) => {
                let ctx = ctx()?;
                let sources = self.issue_sources();
                let mut found = sources.read(&ctx, &issue).map_err(port)?;
                // Work handed to another project holds the issue back.
                let waiting = self.read(|c| crate::handoff::blocked_issues(c, project_id))?;
                found.blocked |= waiting
                    .iter()
                    .any(|w| crate::handoff::same_issue(&sources, &ctx, w, &found.reference));
                self.tool_event(caller, tool, json!({"issue": found.reference, "comments": found.comments.len(), "linkedPrs": found.linked_prs.len()}))?;
                Ok(found.to_tool_json())
            }
            Planned::Work(issue) => self.intake_run(caller, &issue, claim, unless_open_on),
            Planned::IssueUpdate(issue, change, command_id) => {
                // A bare number means the project's own tracker; resolve it first so the
                // intake records below use the same key as the issue they describe.
                let issue = match ctx() {
                    Ok(c) => self.issue_sources().resolve(&c, &issue),
                    Err(_) => issue,
                };
                // Tamma and agents close an issue only with the one close a "done" completion
                // check permits (see `crate::intake`), taken before the tracker is called. A
                // person at Tamma Desktop may close it themselves.
                let closing = change.state == Some(IssueState::Closed);
                let person = matches!(caller, ToolCaller::Person { .. });
                let permit = closing && self.intake_claim_close(project_id, &issue)?;
                if closing && !permit && !person {
                    return Err(WorkflowError::invalid(
                        "Tamma closes an issue only after the completion check says the work is done.",
                    ));
                }
                let command_id = command_id.unwrap_or_else(|| format!("issue-update-{}", new_id()));
                let settle = |outcome| -> Result<()> {
                    if permit {
                        self.intake_close_settled(project_id, &issue, outcome)?;
                    }
                    Ok(())
                };
                let ctx = match ctx() {
                    Ok(ctx) => ctx,
                    Err(e) => {
                        settle(crate::intake::CloseOutcome::Refused)?;
                        return Err(e);
                    }
                };
                let out =
                    match self
                        .issue_sources()
                        .update(&ctx, &issue, &change, &command_id, confirmed)
                    {
                        Ok(out) => out,
                        Err(e) => {
                            // An unknown outcome keeps the claim for the tick to check; a refusal
                            // gives the permit back.
                            settle(if e.outcome_unknown {
                                crate::intake::CloseOutcome::Unknown
                            } else {
                                crate::intake::CloseOutcome::Refused
                            })?;
                            return Err(port(e));
                        }
                    };
                if permit {
                    self.intake_close_settled(
                        project_id,
                        &issue,
                        crate::intake::CloseOutcome::Closed,
                    )?;
                } else if closing {
                    self.intake_mark_closed(project_id, &issue)?;
                }
                self.tool_event(
                    caller,
                    tool,
                    json!({"issue": issue.display(), "change": change.summary()}),
                )?;
                Ok(out)
            }
            Planned::IssueCreate(new, command_id) => {
                let command_id = command_id.unwrap_or_else(|| format!("issue-create-{}", new_id()));
                let ctx = ctx()?;
                let created = self
                    .issue_sources()
                    .create(&ctx, &new, &command_id, confirmed)
                    .map_err(port)?;
                if let Some(alert) = &new.source_alert {
                    self.alert_triage_mark(
                        project_id,
                        alert,
                        AlertTriageState::Converted,
                        Some(&created.reference),
                    )?;
                }
                self.tool_event(
                    caller,
                    tool,
                    json!({"issue": created.reference, "tracker": created.tracker, "new": new.summary()}),
                )?;
                Ok(json!({
                    "tracker": created.tracker,
                    "reference": created.reference,
                    "url": created.url,
                    "state": created.state,
                    "parent": created.parent,
                }))
            }
            Planned::IssueFind(query) => {
                let found = self.issue_find(&ctx()?, &query)?;
                let alerts = found
                    .items
                    .iter()
                    .filter(|i| matches!(i, WorkItem::Alert(_)))
                    .count();
                self.tool_event(
                    caller,
                    tool,
                    json!({"kind": query.kind, "issues": found.items.len() - alerts, "alerts": alerts, "failedSources": found.notes.len()}),
                )?;
                Ok(found.to_tool_json())
            }
            Planned::Watch(spec, label) => {
                if let WatchSpec::Alert { query, .. } = &spec {
                    self.issue_sources()
                        .check_query(&ctx()?, query)
                        .map_err(port)?;
                }
                let w = self.watch_create(project_id, spec, &label, &caller.principal())?;
                self.tool_event(caller, tool, json!({"watchId": w.watch_id, "kind": w.kind}))?;
                Ok(json!({"watch": w}))
            }
            Planned::List => {
                let out = self.watch_list_for(project_id)?;
                let count = out["watchers"].as_array().map_or(0, Vec::len);
                self.tool_event(caller, tool, json!({"count": count}))?;
                Ok(out)
            }
            Planned::Cancel(id) => {
                let out = self.watch_cancel_for(project_id, &id, &caller.principal())?;
                self.tool_event(caller, tool, json!({"watchId": id}))?;
                Ok(out)
            }
            Planned::Switch(_) => Err(WorkflowError::internal("Provider switch was not planned.")),
            Planned::Limits => {
                let out = self.limits_source().limits(project_id);
                let accounts = out["accounts"].as_array().map_or(0, Vec::len);
                self.tool_event(caller, tool, json!({"accounts": accounts}))?;
                Ok(out)
            }
            Planned::Models(args) => {
                let out = self.models_source().map_or_else(
                    || json!({"now": self.now(), "refreshed": args.refresh, "accounts": []}),
                    |source| {
                        source.models(
                            project_id,
                            args.account_id.as_deref(),
                            args.provider.as_deref(),
                            args.refresh,
                        )
                    },
                );
                let accounts = out["accounts"].as_array().map_or(0, Vec::len);
                self.tool_event(caller, tool, json!({"accounts": accounts}))?;
                Ok(out)
            }
            Planned::ChatHistory { before_seq, limit } => {
                let out = self.chat_history_page(project_id, before_seq, limit)?;
                let count = out["messages"].as_array().map_or(0, Vec::len);
                self.tool_event(caller, tool, json!({"count": count}))?;
                Ok(out)
            }
            Planned::ThreadHistory {
                thread_id,
                predecessor,
                workflow_id,
                before_ordinal,
                limit,
            } => {
                let out = self.thread_history_page(
                    caller,
                    thread_id,
                    predecessor,
                    workflow_id,
                    before_ordinal,
                    limit,
                )?;
                let count = out["messages"].as_array().map_or(0, Vec::len);
                let found = out["found"].as_bool().unwrap_or(false);
                self.tool_event(caller, tool, json!({"found": found, "count": count}))?;
                Ok(out)
            }
            Planned::ContextSearch { query, limit } => {
                let Some(src) = self.context_source() else {
                    return Ok(json!({
                        "hits": [],
                        "available": false,
                        "note": "Local context store is not attached.",
                    }));
                };
                // Always scope agent/tool search to the caller's own project (never cross-project).
                let out = src.search(Some(caller.project_id()), &query, limit)?;
                let count = out["hits"].as_array().map_or(0, Vec::len);
                self.tool_event(caller, tool, json!({"count": count}))?;
                Ok(out)
            }
            Planned::ContextRecall {
                thread_key,
                include_parent,
                format,
            } => {
                let Some(src) = self.context_source() else {
                    return Ok(json!({
                        "available": false,
                        "markdown": "Local context store is not attached.",
                        "chain": [],
                    }));
                };
                let out = src.recall(
                    caller.project_id(),
                    thread_key.as_deref(),
                    include_parent,
                    &format,
                )?;
                let depth = out["chain"].as_array().map_or(0, Vec::len);
                self.tool_event(caller, tool, json!({"chain_depth": depth}))?;
                Ok(out)
            }
        }
    }

    /// Reads one project-scoped page of conversational `orc_messages` (`channel = 'chat'`),
    /// newest first, with every message redacted and bounded. Excludes internal proposal and
    /// control rows (`start.proposal`, `tool.result`, etc.). Never accepts a caller-supplied project.
    fn chat_history_page(
        &self,
        project_id: &str,
        before_seq: Option<i64>,
        limit: usize,
    ) -> Result<Value> {
        let fetch_limit = i64::try_from(limit + 1).unwrap_or(101);
        let cursor = before_seq.unwrap_or(i64::MAX);
        self.read(|c| {
            let mut stmt = c.prepare(
                "SELECT seq, message_id, direction, kind, body, created_at
                 FROM orc_messages
                 WHERE project_id = ?1
                   AND channel = 'chat'
                   AND kind IN ('user', 'orc', 'reply', 'orc.unavailable')
                   AND seq < ?2
                 ORDER BY seq DESC LIMIT ?3",
            )?;
            let rows = stmt.query_map(rusqlite::params![project_id, cursor, fetch_limit], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                ))
            })?;
            let mut messages = Vec::new();
            let mut size = 0usize;
            let mut has_more = false;
            for row in rows {
                let (seq, message_id, direction, kind, raw_body, created_at) = row?;
                if messages.len() >= limit {
                    has_more = true;
                    break;
                }
                let text = extract_chat_text(&raw_body);
                let item = tamma_core::redact::scrub_history_json(
                    json!({
                        "seq": seq,
                        "message_id": message_id,
                        "direction": direction,
                        "kind": kind,
                        "text": text,
                        "created_at": created_at,
                    }),
                    CHAT_MESSAGE_BUDGET,
                );
                size += serde_json::to_vec(&item)?.len();
                if size > HISTORY_PAGE_BUDGET && !messages.is_empty() {
                    has_more = true;
                    break;
                }
                messages.push(item);
            }
            let next_before_seq = if has_more {
                messages.last().and_then(|m| m["seq"].as_i64())
            } else {
                None
            };
            Ok(json!({
                "project_id": project_id,
                "messages": messages,
                "next_before_seq": next_before_seq,
            }))
        })
    }

    /// Reads a project-scoped full thread transcript plus any matching provider-switch
    /// lineage for the same project.
    fn thread_history_page(
        &self,
        caller: &ToolCaller,
        thread_id: Option<String>,
        predecessor: bool,
        workflow_id: Option<String>,
        before_ordinal: Option<i64>,
        limit: u32,
    ) -> Result<Value> {
        let project_id = caller.project_id().to_owned();
        let caller_thread_id = match caller {
            ToolCaller::Agent { thread_id, .. } => Some(thread_id.clone()),
            _ => None,
        };
        if let Some(ref wf_id) = workflow_id {
            let owner = self.read(|c| crate::orc::agent::workflow_project(c, wf_id))?;
            if owner.as_deref() != Some(project_id.as_str()) {
                return Err(WorkflowError::new(
                    tamma_core::ErrorCode::InvalidRequest,
                    "workflow does not belong to this project",
                ));
            }
        }
        let mut out = if let Some(source) = self.thread_history_source() {
            source.thread_history(&ThreadHistoryQuery {
                project_id: project_id.clone(),
                caller_thread_id: caller_thread_id.clone(),
                thread_id,
                workflow_id: workflow_id.clone(),
                predecessor,
                before_ordinal,
                limit,
            })?
        } else {
            json!({
                "project_id": project_id,
                "found": false,
                "reason": "thread history is unavailable",
                "thread": Value::Null,
                "messages": [],
                "next_before_ordinal": Value::Null,
            })
        };
        let lineage = self.resolve_project_lineage(
            &project_id,
            workflow_id.as_deref(),
            out["thread"]["thread_id"].as_str(),
            out["thread"]["root_workflow_id"].as_str(),
            caller_thread_id.as_deref(),
        )?;
        if let Some(obj) = out.as_object_mut() {
            obj.insert("provider_lineage".into(), lineage.unwrap_or(Value::Null));
        }
        Ok(out)
    }

    fn resolve_project_lineage(
        &self,
        project_id: &str,
        explicit_workflow_id: Option<&str>,
        target_thread_id: Option<&str>,
        target_root_workflow_id: Option<&str>,
        caller_thread_id: Option<&str>,
    ) -> Result<Option<Value>> {
        let Some(hub) = self.cfg.ports.hub.as_ref() else {
            return Ok(None);
        };
        let mut candidates: Vec<String> = Vec::new();
        if let Some(wf_id) = explicit_workflow_id {
            candidates.push(wf_id.to_owned());
        }
        if let Some(tid) = target_thread_id {
            candidates.push(tid.to_owned());
        }
        if let Some(rw) = target_root_workflow_id {
            if self
                .read(|c| crate::orc::agent::workflow_project(c, rw))?
                .as_deref()
                == Some(project_id)
            {
                candidates.push(rw.to_owned());
            }
        }
        if let Some(ctid) = caller_thread_id {
            // Only fall back to caller_thread_id as a workflow route if it belongs to this
            // project (either as a workflow row or as the agent's own verified thread).
            let owns_workflow = self
                .read(|c| crate::orc::agent::workflow_project(c, ctid))?
                .as_deref()
                == Some(project_id);
            if owns_workflow || target_thread_id.is_none() {
                candidates.push(ctid.to_owned());
            }
        }
        for key in candidates {
            if let Some(lineage) = hub.lineage_for_project(project_id, &key) {
                if !lineage.runs.is_empty() || !lineage.handoffs.is_empty() {
                    return Ok(Some(format_provider_lineage(&lineage)));
                }
            }
        }
        Ok(None)
    }

    /// Metadata-only record of a completed tool call.
    pub(crate) fn tool_event(
        &self,
        caller: &ToolCaller,
        tool: &BuiltinTool,
        detail: Value,
    ) -> Result<()> {
        self.tx(|tx| Self::tool_event_in(tx, caller, tool, detail))
    }

    /// [`Self::tool_event`] inside a transaction the caller holds, so it is written together
    /// with that caller's own change or not at all.
    pub(crate) fn tool_event_in(
        tx: &rusqlite::Connection,
        caller: &ToolCaller,
        tool: &BuiltinTool,
        detail: Value,
    ) -> Result<()> {
        let project_id = caller.project_id().to_owned();
        ev(
            "ORC.BUILTIN_TOOL.COMPLETED",
            json!({"projectId": project_id, "tool": tool.name, "actionId": tool.action_id, "caller": caller.kind(), "detail": detail}),
        )
        .tag("projectId", &project_id)
        .emit(tx)
    }
}

fn switch_error(error: tamma_providers::HubError) -> WorkflowError {
    WorkflowError::new(error.code, error.message)
}

/// Where `providers.limits` reads account limits (the daemon wires the provider hub).
pub trait LimitsSource: Send + Sync {
    /// Metadata only, for the accounts `project_id` can use: per account its state, used
    /// share, window, reset time and source.
    fn limits(&self, project_id: &str) -> Value;
}

impl LimitsSource for tamma_providers::ProviderHub {
    fn limits(&self, project_id: &str) -> Value {
        self.limits_view_for(Some(project_id))
    }
}

/// Where `providers.models` reads account model catalogs.
pub trait ModelsSource: Send + Sync {
    fn models(
        &self,
        project_id: &str,
        account_id: Option<&str>,
        provider: Option<&str>,
        refresh: bool,
    ) -> Value;
}

impl ModelsSource for tamma_providers::ProviderHub {
    fn models(
        &self,
        project_id: &str,
        account_id: Option<&str>,
        provider: Option<&str>,
        refresh: bool,
    ) -> Value {
        self.models_view_for(Some(project_id), account_id, provider, refresh)
    }
}

/// No provider hub: no accounts known.
pub(crate) struct NoLimits;

impl LimitsSource for NoLimits {
    fn limits(&self, _project_id: &str) -> Value {
        json!({"accounts": []})
    }
}

/// Parameters for reading one project-scoped thread transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadHistoryQuery {
    /// Caller's project (always derived from [`ToolCaller`], never from tool arguments).
    pub project_id: String,
    /// Calling agent's own thread id (`None` for the Orchestrator or a person).
    pub caller_thread_id: Option<String>,
    /// Target thread id in `project_id`; omitted or `predecessor == true` resolves the
    /// caller's predecessor/parent thread (or, when `workflow_id` is given without `thread_id`
    /// and `predecessor == false`, the latest thread linked to `workflow_id` in `project_id`).
    pub thread_id: Option<String>,
    /// Optional workflow id in `project_id` for workflow-scoped lookups and provider lineage.
    pub workflow_id: Option<String>,
    pub predecessor: bool,
    pub before_ordinal: Option<i64>,
    pub limit: u32,
}

/// Read-only port from [`Workflows`] into the thread store (`tamma-threads`) for full,
/// project-scoped thread transcripts and predecessor lineage.
pub trait ThreadHistorySource: Send + Sync + std::fmt::Debug {
    fn thread_history(&self, query: &ThreadHistoryQuery) -> Result<Value>;
}

/// Read-only port from [`Workflows`] into Store B (`tamma-context`) for FTS5 search,
/// incremental projections, and cross-provider session recall.
pub trait ContextSource: Send + Sync + std::fmt::Debug {
    fn search(&self, project_id: Option<&str>, query: &str, limit: usize) -> Result<Value>;
    fn recall(
        &self,
        project_id: &str,
        thread_key: Option<&str>,
        include_parent: bool,
        format: &str,
    ) -> Result<Value>;
}

/// Extracts and redacts message text from an `orc_messages.body` JSON string.
pub(crate) fn extract_chat_text(raw_body: &str) -> String {
    let parsed: Value = serde_json::from_str(raw_body).unwrap_or_else(|_| json!(raw_body));
    let raw = match parsed.get("text").and_then(Value::as_str) {
        Some(t) => t.to_owned(),
        None => {
            let safe = tamma_core::redact::scrub_history_json(parsed, CHAT_MESSAGE_BUDGET);
            match safe {
                Value::String(s) => s,
                other => other.to_string(),
            }
        }
    };
    tamma_core::redact::sanitize_history_text(&raw, CHAT_MESSAGE_BUDGET)
}

/// Redacted, bounded view of a [`tamma_providers::handoff::Lineage`] (never includes private
/// native provider thread handles).
fn format_provider_lineage(lineage: &tamma_providers::handoff::Lineage) -> Value {
    let runs: Vec<Value> = lineage
        .runs
        .iter()
        .rev()
        .take(50)
        .map(|r| {
            json!({
                "ordinal": r.ordinal,
                "instance_id": r.instance_id,
                "model": r.model,
                "input": tamma_core::redact::sanitize_history_text(&r.input, 2048),
                "output": tamma_core::redact::sanitize_history_text(&r.output, 4096),
                "at_ms": r.at_ms,
                "handoff_id": r.handoff_id,
            })
        })
        .collect();
    let handoffs: Vec<Value> = lineage
        .handoffs
        .iter()
        .rev()
        .take(20)
        .map(|h| {
            json!({
                "handoff_id": h.handoff_id,
                "target_instance_id": h.target_instance_id,
                "strategy": h.strategy,
                "covered_runs": h.covered_runs,
                "through_ordinal": h.through_ordinal,
                "summary": tamma_core::redact::sanitize_history_text(&h.summary, 8192),
                "status": h.status,
                "created_at_ms": h.created_at_ms,
            })
        })
        .collect();
    tamma_core::redact::scrub_history_json(
        json!({
            "workflow_id": lineage.workflow_id,
            "branch_generation": lineage.branch_generation,
            "runs": runs,
            "handoffs": handoffs,
        }),
        8192,
    )
}

/// The set of action ids the toolset uses (one per tool).
pub fn builtin_action_ids() -> BTreeSet<&'static str> {
    BUILTIN_TOOLS
        .iter()
        .map(|t| t.action_id)
        .chain([SWITCH_OUTSIDE_FALLBACK])
        .collect()
}

/// The accepted documents (by the stage that accepted them) a workflow stage is given in its
/// own inputs: a document stage's input stages, and a coding stage's plan, test specification
/// and design brief.
fn stage_documents(stage: &crate::engine::StageDef) -> Vec<String> {
    use crate::engine::StageDef;
    match stage {
        StageDef::Lifecycle { spec, .. } => spec.input_stages.clone(),
        StageDef::Implement {
            plan_stage,
            test_spec_stage,
            ..
        } => vec![
            plan_stage.clone(),
            test_spec_stage.clone(),
            crate::ux_design::STAGE_ID.to_owned(),
        ],
        StageDef::VisualVerify {
            plan_stage,
            test_spec_stage,
            ..
        } => vec![plan_stage.clone(), test_spec_stage.clone()],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tool_has_one_catalogued_v2_action() {
        assert_eq!(builtin_action_ids().len(), BUILTIN_TOOLS.len() + 1);
        for t in BUILTIN_TOOLS {
            let d = shipped_catalog().get(t.action_id).expect("catalogued");
            assert!(
                !crate::governance::is_provisional(t.action_id),
                "{}",
                t.name
            );
            assert_eq!(t.read_only, d.risk == "read-only", "{}", t.name);
        }
    }

    #[test]
    fn the_triaging_marker_counts_toward_the_label_cap() {
        let update = builtin_tool("issue.update").unwrap();
        let labels = |n: usize| (0..n).map(|i| format!("l{i}")).collect::<Vec<_>>();
        let e = plan(
            update,
            json!({"issue": "#1", "labels_add": labels(20), "triaging": true}),
            0,
        )
        .unwrap_err();
        assert!(
            e.message.contains("counting the triaging marker"),
            "{}",
            e.message
        );
        assert!(plan(
            update,
            json!({"issue": "#1", "labels_remove": labels(20), "triaging": false}),
            0
        )
        .is_err());
        assert!(plan(
            update,
            json!({"issue": "#1", "labels_add": labels(19), "triaging": true}),
            0
        )
        .is_ok());
        // Naming the marker itself does not count it twice.
        let mut with_marker = labels(19);
        with_marker.push("TAMMA:TRIAGING".into());
        assert!(plan(
            update,
            json!({"issue": "#1", "labels_add": with_marker, "triaging": true}),
            0
        )
        .is_ok());
        // Twenty without the marker is still fine, and names differing only in case are one.
        assert!(plan(update, json!({"issue": "#1", "labels_add": labels(20)}), 0).is_ok());
        let Planned::IssueUpdate(_, change, _) = plan(
            update,
            json!({"issue": "#1", "labels_add": "Bug, bug, BUG"}),
            0,
        )
        .unwrap() else {
            panic!()
        };
        assert_eq!(change.labels_add, ["Bug"]);
    }

    #[test]
    fn closed_schemas_refuse_unknown_arguments() {
        let read = builtin_tool("issue.read").unwrap();
        assert!(plan(read, json!({"issue": "#1", "project_id": "other"}), 0).is_err());
        let update = builtin_tool("issue.update").unwrap();
        assert!(
            plan(update, json!({"issue": "#1"}), 0).is_err(),
            "empty change"
        );
        assert!(plan(update, json!({"issue": "#1", "state": "deleted"}), 0).is_err());
        let p = plan(
            update,
            json!({"issue": "#1", "labels_add": "bug, ui,bug"}),
            0,
        )
        .unwrap();
        let Planned::IssueUpdate(_, change, _) = p else {
            panic!()
        };
        assert_eq!(change.labels_add, vec!["bug", "ui"]);
        let wake = builtin_tool("wake.schedule").unwrap();
        assert!(plan(wake, json!({"cron": "0 9 * * *", "in_minutes": 5}), 0).is_err());
        assert!(plan(wake, json!({"cron": "0 9 * *"}), 0).is_err());
        assert!(plan(
            builtin_tool("watch.file").unwrap(),
            json!({"path_glob": "../x"}),
            0
        )
        .is_err());
    }

    #[test]
    fn context_search_and_recall_tools_plan_and_reject_bad_args() {
        let search = builtin_tool("context.search").expect("context.search registered");
        assert_eq!(search.action_id, "tool:context.search");
        assert!(plan(search, json!({"query": ""}), 0).is_err());
        assert!(plan(search, json!({"query": "fts5", "extra": 1}), 0).is_err());
        assert!(plan(search, json!({"query": "fts5", "all_projects": true}), 0).is_err());
        assert!(plan(search, json!({"query": "fts5", "limit": 500}), 0).is_err());
        let Planned::ContextSearch { query, limit } = plan(
            search,
            json!({"query": "  provider handoff  ", "limit": 25}),
            0,
        )
        .expect("valid context.search") else {
            panic!("expected Planned::ContextSearch");
        };
        assert_eq!(query, "provider handoff");
        assert_eq!(limit, 25);

        let recall = builtin_tool("context.recall").expect("context.recall registered");
        assert_eq!(recall.action_id, "tool:context.recall");
        assert!(plan(recall, json!({"format": "xml"}), 0).is_err());
        let Planned::ContextRecall {
            thread_key,
            include_parent,
            format,
        } = plan(
            recall,
            json!({"thread_key": "t:sub-1", "include_parent": false, "format": "json"}),
            0,
        )
        .expect("valid context.recall")
        else {
            panic!("expected Planned::ContextRecall");
        };
        assert_eq!(thread_key.as_deref(), Some("t:sub-1"));
        assert!(!include_parent);
        assert_eq!(format, "json");
    }
}
