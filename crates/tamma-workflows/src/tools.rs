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
];

/// The built-in tool called `name`.
pub fn builtin_tool(name: &str) -> Option<&'static BuiltinTool> {
    BUILTIN_TOOLS.iter().find(|t| t.name == name)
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
    Models(ModelsArgs),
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
            Planned::List | Planned::Limits | Planned::Models(_) | Planned::IssueFind(_) => None,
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
        other => return Err(WorkflowError::invalid(format!("unknown tool `{other}`"))),
    })
}

impl Workflows {
    /// Builds the governed request for `tool` in `project_id` (abstract view only for remote
    /// deciders; the subject stays in [`LocalContext`]).
    fn tool_request(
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
        let project_id = caller.project_id().to_owned();
        crate::service::stable_id("project_id", &project_id)?;
        let tool = builtin_tool(tool_name)
            .ok_or_else(|| WorkflowError::invalid(format!("unknown tool `{tool_name}`")))?;
        let planned = plan(tool, args, self.now_ms())?;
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
        let (decision, audit) = DecisionModule::with_rules(dial).decide_with_audit(&req);
        let confirmed = matches!(
            caller,
            ToolCaller::Person {
                confirmed: true,
                ..
            }
        );
        let human = confirmed && decision.outcome == DecisionOutcome::Escalate;
        self.tx(|tx| {
            emit_decision_audit(tx, &audit)?;
            if human {
                let resolution = AuditEvent::human_resolution(
                    &project_id,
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
            Ok(())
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
            DecisionOutcome::Refuse => {
                return Ok(with(
                    base,
                    json!({"status": "denied", "reason": decision.reason.message()}),
                ))
            }
            DecisionOutcome::Escalate if !human => {
                return Ok(with(
                    base,
                    json!({
                        "status": "needs_you",
                        "reason": decision.reason.message(),
                        "message": format!("{} needs your OK at the current automation level.", tool.step),
                    }),
                ))
            }
            _ => {}
        }
        let result = self.run_builtin(caller, tool, planned, claim)?;
        Ok(with(base, json!({"status": "completed", "result": result})))
    }

    /// Runs an already governed tool call.
    fn run_builtin(
        &self,
        caller: &ToolCaller,
        tool: &BuiltinTool,
        planned: Planned,
        claim: Option<&str>,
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
            Planned::Work(issue) => self.intake_run(caller, &issue, claim),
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
        }
    }

    /// Metadata-only record of a completed tool call.
    fn tool_event(&self, caller: &ToolCaller, tool: &BuiltinTool, detail: Value) -> Result<()> {
        let project_id = caller.project_id().to_owned();
        self.tx(|tx| {
            ev(
                "ORC.BUILTIN_TOOL.COMPLETED",
                json!({"projectId": project_id, "tool": tool.name, "actionId": tool.action_id, "caller": caller.kind(), "detail": detail}),
            )
            .tag("projectId", &project_id)
            .emit(tx)
        })
    }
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

/// The set of action ids the toolset uses (one per tool).
pub fn builtin_action_ids() -> BTreeSet<&'static str> {
    BUILTIN_TOOLS.iter().map(|t| t.action_id).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tool_has_one_catalogued_v2_action() {
        assert_eq!(builtin_action_ids().len(), BUILTIN_TOOLS.len());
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
}
