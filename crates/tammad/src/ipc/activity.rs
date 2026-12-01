//! Per-project Activity read projection.
//!
//! Only allowlisted, non-secret metadata crosses this boundary. In particular, message bodies,
//! tool arguments and output, failure messages, completion summaries, and unknown payload fields
//! are deliberately never copied into an Activity item.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ops::Bound;
use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tamma_core::{ErrorCode, EventFilter, EventType, Seq, StoredEvent};
use tamma_decide::decision::{DeciderKind, DecisionKind, ReasonCode, ALWAYS_HUMAN};
use tamma_providers::turn_usage::TurnUsageRecord;
use tamma_store::{EventQuery, ReplaySession, Store};

use super::router::params;
use super::rpc::RpcError;

const DEFAULT_PAGE: usize = 50;
const MAX_PAGE: usize = 100;
const MAX_REPLAY_STEPS: usize = 500;
const MAX_STORE_CACHES: usize = 8;
const MAX_PROJECT_CACHES: usize = 64;
const MAX_ITEMS_PER_PROJECT: usize = 1_000;
const MAX_RUN_FACETS: usize = 256;
const MAX_AGENT_FACETS: usize = 64;
const MAX_RUN_REPLAYS: usize = 4;
const MAX_REPLAY_STATES: usize = 512;

const CONTEXT_TYPES: &[&str] = &[
    "PROVIDER.ACCOUNT.REGISTERED",
    "PROVIDER.ACCOUNT.UPDATED",
    "PROVIDER.ACCOUNT.LOGIN_COMPLETED",
    "PROVIDER.QUOTA.UPDATED",
];

const ACTIVITY_TYPES: &[&str] = &[
    "ORC.MESSAGE.SUBMITTED",
    "ORC.MESSAGE.APPENDED",
    "WORKFLOW.RUN.STARTED",
    "WORKFLOW.RUN.WAITING",
    "WORKFLOW.RUN.ESCALATED",
    "WORKFLOW.RUN.RESUMED",
    "WORKFLOW.RUN.COMPLETED",
    "WORKFLOW.RUN.FAILED",
    "WORKFLOW.RUN.CANCELLED",
    "WORKFLOW.RUN.REJECTED",
    "WORKFLOW.STAGE.COMPLETED",
    "WORKFLOW.STAGE.FAILED",
    "WORKFLOW.EFFECT.COMPLETED",
    "SUBTHREAD.SPAWN.RECORDED",
    "SUBTHREAD.STATUS.CHANGED",
    "DECISION.AUDIT.MADE",
    "ORC.TOOL.COMPLETED",
    "ORC.TOOL.APPROVAL_REQUIRED",
    "ORC.TOOL.DENIED",
    "ORC.TOOL.FAILED",
    "APPROVAL.REQUEST.CREATED",
    "APPROVAL.REQUEST.PENDING",
    "APPROVAL.RESPOND.COMPLETED",
    "TASK.GATE.RESOLVED",
    "THREAD.APPROVAL.RESOLVED",
    "READING_ROOM.ANSWER.RECORDED",
    "PROVIDER_RUN.TURN.STREAMED",
    "WORKSPACE.DIFF.CAPTURED",
    "CHECKPOINT.CAPTURE.SUCCEEDED",
    "PR.LINK.CHANGED",
    "PR.MERGE.SETTLED",
    "BRANCH_STACK.MERGE.PROGRESSED",
    "PROVIDER.FAILOVER.SWITCHED",
    "PROVIDER.SWITCHBACK.COMPLETED",
    "PROVIDER.QUOTA.RECOVERED",
    "COST.TURN.RECORDED",
    "WORKFLOW.COMPLETION.CHECKED",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum ActivityCategory {
    Message,
    Run,
    Agent,
    Decision,
    Approval,
    Change,
    Error,
    Account,
    Usage,
    Completion,
}

#[derive(Debug, Clone, Serialize)]
struct ActivityLink {
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    run_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    checkpoint_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    number: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
struct DecisionDetail {
    id: String,
    action: String,
    action_level: u8,
    automation_level: u8,
    choice: Option<String>,
    reason: String,
    answered_by: &'static str,
    outcome: &'static str,
}

#[derive(Debug, Clone, Serialize)]
struct ActivityItem {
    id: String,
    seq: Seq,
    at: String,
    project_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    run_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent_label: Option<String>,
    #[serde(skip_serializing)]
    run_label: Option<String>,
    category: ActivityCategory,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
    tamma_decided: bool,
    done_stamp: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    decision: Option<DecisionDetail>,
    #[serde(skip_serializing_if = "Option::is_none")]
    link: Option<ActivityLink>,
}

#[derive(Debug, Clone)]
struct BoundedMap {
    values: HashMap<String, String>,
    order: VecDeque<String>,
    cap: usize,
}

impl BoundedMap {
    fn new(cap: usize) -> Self {
        Self {
            values: HashMap::new(),
            order: VecDeque::new(),
            cap,
        }
    }

    fn insert(&mut self, key: String, value: String) {
        if let Some(existing) = self.values.get_mut(&key) {
            *existing = value;
            return;
        }
        while self.values.len() >= self.cap {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.values.remove(&oldest);
        }
        self.order.push_back(key.clone());
        self.values.insert(key, value);
    }

    fn get(&self, key: &str) -> Option<&String> {
        self.values.get(key)
    }
}

#[derive(Debug, Clone)]
struct ProjectionContext {
    run_projects: BoundedMap,
    run_agents: BoundedMap,
    tool_names: BoundedMap,
    account_labels: BoundedMap,
}

impl Default for ProjectionContext {
    fn default() -> Self {
        Self {
            run_projects: BoundedMap::new(4_096),
            run_agents: BoundedMap::new(4_096),
            tool_names: BoundedMap::new(1_024),
            account_labels: BoundedMap::new(256),
        }
    }
}

#[derive(Debug, Default)]
struct ProjectActivity {
    items: BTreeMap<Seq, ActivityItem>,
    run_facets: BTreeMap<String, String>,
    agent_facets: BTreeMap<String, String>,
    evicted: bool,
}

#[derive(Debug, Clone, Serialize)]
struct ReplayRunState {
    id: String,
    status: &'static str,
    stage: Option<String>,
}

#[derive(Debug)]
struct RunReplay {
    session: ReplaySession,
    states: HashMap<Seq, Option<ReplayRunState>>,
    order: VecDeque<Seq>,
}

impl RunReplay {
    fn new() -> tamma_store::Result<Self> {
        Ok(Self {
            session: ReplaySession::new()?,
            states: HashMap::new(),
            order: VecDeque::new(),
        })
    }
}

#[derive(Debug, Default)]
struct ProjectionState {
    last: Seq,
    context: ProjectionContext,
    projects: HashMap<String, ProjectActivity>,
    project_order: VecDeque<String>,
    evicted_projects: VecDeque<String>,
    replays: HashMap<(String, String), RunReplay>,
    replay_order: VecDeque<(String, String)>,
    #[cfg(test)]
    scanned_events: u64,
}

#[derive(Debug, Default)]
struct StoreProjection {
    state: Mutex<ProjectionState>,
}

#[derive(Debug, Default)]
struct CacheRegistry {
    stores: HashMap<String, Arc<StoreProjection>>,
    order: VecDeque<String>,
}

fn registry() -> &'static Mutex<CacheRegistry> {
    static REGISTRY: OnceLock<Mutex<CacheRegistry>> = OnceLock::new();
    REGISTRY.get_or_init(Mutex::default)
}

fn projection_for(store: &Store) -> Arc<StoreProjection> {
    let key = format!("{}|{}", store.store_id(), store.db_path().display());
    let mut registry = registry().lock().unwrap_or_else(|p| p.into_inner());
    if let Some(projection) = registry.stores.get(&key) {
        return projection.clone();
    }
    while registry.stores.len() >= MAX_STORE_CACHES {
        let Some(oldest) = registry.order.pop_front() else {
            break;
        };
        registry.stores.remove(&oldest);
    }
    let projection = Arc::new(StoreProjection::default());
    registry.order.push_back(key.clone());
    registry.stores.insert(key, projection.clone());
    projection
}

fn internal(error: impl std::fmt::Display) -> RpcError {
    RpcError::new(ErrorCode::Internal, error.to_string())
}

fn string<'a>(p: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|key| {
        p.get(*key)
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
    })
}

fn number(p: &Map<String, Value>, keys: &[&str]) -> Option<u64> {
    keys.iter()
        .find_map(|key| p.get(*key).and_then(Value::as_u64))
}

fn tag<'a>(event: &'a StoredEvent, keys: &[&str]) -> Option<&'a str> {
    event.tags.iter().find_map(|tag| {
        keys.iter()
            .any(|key| tag.key == *key)
            .then_some(tag.value.as_str())
            .filter(|v| !v.is_empty())
    })
}

fn run_id(event: &StoredEvent, p: &Map<String, Value>) -> Option<String> {
    string(p, &["runId", "run_id", "workflowId", "workflow_id"])
        .or_else(|| tag(event, &["runId", "workflowId"]))
        .map(str::to_owned)
}

fn project_id(
    event: &StoredEvent,
    p: &Map<String, Value>,
    context: &ProjectionContext,
    run: Option<&str>,
) -> Option<String> {
    string(p, &["projectId", "project_id"])
        .or_else(|| tag(event, &["projectId", "project_id"]))
        .map(str::to_owned)
        .or_else(|| run.and_then(|id| context.run_projects.get(id).cloned()))
}

fn stage_label(stage: &str) -> String {
    let base = stage
        .rsplit_once("-r")
        .filter(|(_, suffix)| suffix.bytes().all(|b| b.is_ascii_digit()))
        .map_or(stage, |(base, _)| base);
    match base {
        "research" => "Research".into(),
        "ambiguity" => "Clarity check".into(),
        "plan" => "Plan".into(),
        "test_spec" | "test_plan" => "Test planning".into(),
        "implement" => "Implementation".into(),
        "diff_review" | "review" => "Change review".into(),
        "push" => "Push changes".into(),
        "pr" => "Open pull request".into(),
        "merge" => "Merge".into(),
        "triage" => "Triage".into(),
        _ => "Workflow step".into(),
    }
}

fn agent_id_for_stage(stage: &str) -> &'static str {
    match stage {
        "research" => "researcher",
        "ambiguity" => "analyst",
        "plan" => "planner",
        "test_spec" | "test_plan" => "tester",
        "implement" => "implementer",
        "diff_review" | "review" => "reviewer",
        "push" | "pr" | "merge" => "forge",
        "triage" => "triager",
        _ => "agent",
    }
}

fn canonical_agent(raw: &str) -> String {
    match raw {
        "orc" => "orchestrator".into(),
        "developer" => "implementer".into(),
        "qa" => "tester".into(),
        other => other.into(),
    }
}

fn agent_label(id: &str) -> String {
    match id {
        "orchestrator" | "orc" | "jev" | "decisions" => "Tamma".into(),
        "implementer" | "developer" => "Developer".into(),
        "reviewer" => "Reviewer".into(),
        "tester" | "qa" => "Tester".into(),
        "planner" => "Planner".into(),
        "architect" => "Architect".into(),
        "repairer" => "Fixer".into(),
        "researcher" => "Researcher".into(),
        "analyst" => "Analyst".into(),
        "forge" => "Release agent".into(),
        "triager" => "Triage agent".into(),
        _ => "Agent".into(),
    }
}

fn safe_action_label(action_id: Option<&str>) -> String {
    match action_id.unwrap_or("") {
        "tool:file_read" => "Read project file".into(),
        "tool:file_write" => "Edit project file".into(),
        "tool:shell_execute" => "Run a command".into(),
        "tool:test_run" => "Run tests".into(),
        "tool:git_status" | "tool:git_operations.read" => "Check repository state".into(),
        "effect:worktree.create" => "Create a working copy".into(),
        "effect:git.push" => "Push changes".into(),
        "effect:forge.pr.create" => "Open a pull request".into(),
        "effect:forge.pr.merge" => "Merge a pull request".into(),
        "effect:ci.run.trigger" => "Run checks".into(),
        "effect:tracker.issue.update" => "Update an issue".into(),
        "effect:deploy.production" => "Deploy to production".into(),
        "effect:external.message.send" => "Send an external message".into(),
        "effect:model.turn.run" => "Run an AI turn".into(),
        "effect:secret.rotate" => "Rotate a credential".into(),
        "platform-task:provider.account.switch" => "Switch accounts".into(),
        "platform-task:workflow.control" => "Control a run".into(),
        "platform-task:schedule.control" => "Control a schedule".into(),
        "platform-task:governance.policy.update" => "Change automation settings".into(),
        "document-type:plan" => "Accept plan".into(),
        "document-type:review" => "Accept the change review".into(),
        "agent-action:triage-issue" => "Triage an issue".into(),
        "agent-action:research-context" => "Research context".into(),
        "agent-action:assess-ambiguity" => "Check clarity".into(),
        "agent-action:plan-work" => "Plan the work".into(),
        "agent-action:implement-task" => "Implement the task".into(),
        "agent-action:diagnose-failure" => "Diagnose a failure".into(),
        "agent-action:review-diff" => "Review changes".into(),
        "agent-action:write-release-notes" => "Write release notes".into(),
        id if id.starts_with("document-type:") => "Accept a document".into(),
        _ => "An action".into(),
    }
}

fn choice_label(choice: Option<&str>) -> Option<String> {
    let label = match choice? {
        "allow_once" => "Allow once",
        "allow_session" => "Allow for this session",
        "deny" | "reject" | "rejected" => "Deny",
        "accept" | "approve" | "approved" => "Accept",
        "request_revision" => "Request changes",
        "retry" => "Try again",
        "debug" => "Investigate",
        "switch_agent" => "Switch agent",
        "stop_escalate" => "Stop and ask you",
        "done" => "Done",
        "not_finished" => "Not finished",
        "escalate" => "Ask you",
        _ => "Chosen option",
    };
    Some(label.into())
}

fn decision_reason(code: Option<&str>, level: u8, automation: u8, count: u32) -> String {
    let parsed = code
        .and_then(|raw| serde_json::from_value::<ReasonCode>(Value::String(raw.to_owned())).ok());
    match parsed {
        Some(ReasonCode::WithinDial) => format!("within your automation level {automation}"),
        Some(ReasonCode::ExceedsDial) => {
            format!("action level {level} is above your automation level {automation}")
        }
        Some(ReasonCode::ReadOnlySummary) => {
            format!("automatically allowed {count} read-only action(s) during this turn")
        }
        Some(ReasonCode::UnknownAction) => "this unfamiliar action needs your approval".into(),
        Some(ReasonCode::AlwaysHuman) => "this action always needs your approval".into(),
        Some(ReasonCode::OutOfScope) => "this action is outside the allowed scope".into(),
        Some(ReasonCode::PolicyHumanRequired) => "your settings require your approval".into(),
        Some(ReasonCode::PolicyDisabled) => "this action is turned off by your settings".into(),
        Some(ReasonCode::NoLegalChoice) => {
            "no automatic choice is allowed at your automation level".into()
        }
        Some(ReasonCode::BaselineIllegal) => {
            "the standard choice is not allowed at your automation level".into()
        }
        Some(ReasonCode::DeciderTightened) => "Tamma chose a more careful option".into(),
        Some(ReasonCode::DeciderEscalated) => "Tamma asked you to decide".into(),
        Some(ReasonCode::DeciderRefused) => "Tamma refused this action".into(),
        Some(ReasonCode::DeciderOverrodeLooser) => {
            "Tamma kept the more careful standard choice".into()
        }
        Some(ReasonCode::DeciderOverrodeInvalid) => {
            "Tamma kept the standard choice because the suggested option was not valid".into()
        }
        Some(ReasonCode::DeciderDeferred) => "Tamma used its standard rules".into(),
        Some(ReasonCode::FastDecisionsDisabled) => "fast decisions are not allowed to act".into(),
        Some(ReasonCode::FastDecisionsTightened) => {
            "fast decisions chose a more careful option".into()
        }
        Some(ReasonCode::FastDecisionsChosen) => {
            "fast decisions selected an automatic option".into()
        }
        Some(ReasonCode::FastDecisionsFallback) => {
            "fast decisions were unavailable, so Tamma used its standard rules".into()
        }
        Some(ReasonCode::NonInteractiveRefused) => {
            "this action needs an interactive approval".into()
        }
        Some(ReasonCode::HumanResolved) => "you resolved this decision".into(),
        Some(ReasonCode::ApprovalTimeout) => "the approval request timed out".into(),
        Some(ReasonCode::TurnCancelled) => "the turn stopped before approval".into(),
        Some(ReasonCode::ChannelClosed) => "the approval request closed before an answer".into(),
        Some(ReasonCode::HelpRequiresHuman) => "this needs your choice".into(),
        Some(ReasonCode::FailureRequiresReview) => "this failure needs your review".into(),
        Some(ReasonCode::CompletionNeedsVerification) => {
            "completion needs your verification".into()
        }
        None => "the reason was not recorded.".into(),
    }
}

fn looks_secret_like(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    [
        "secret",
        "credential",
        "password",
        "token",
        "api_key",
        "apikey",
        "bearer ",
        "sk_",
        "sk-",
        "ghp_",
        "gho_",
        "github_pat_",
        "xoxb-",
        "xoxp-",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

fn display_metadata(raw: Option<&str>) -> Option<String> {
    raw.filter(|value| {
        (1..=160).contains(&value.len())
            && !value.chars().any(char::is_control)
            && !looks_secret_like(value)
    })
    .map(str::to_owned)
}

fn safe_url(raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim();
    if looks_secret_like(raw) {
        return None;
    }
    let parsed = url::Url::parse(raw).ok()?;
    (parsed.scheme() == "https" && parsed.username().is_empty() && parsed.password().is_none())
        .then(|| parsed.to_string())
}

fn account_label(context: &ProjectionContext, id: Option<&str>, fallback: &str) -> String {
    id.and_then(|id| context.account_labels.get(id))
        .cloned()
        .unwrap_or_else(|| fallback.into())
}

fn remember_account_label(context: &mut ProjectionContext, p: &Map<String, Value>) {
    let Some(id) = string(
        p,
        &[
            "accountId",
            "account_id",
            "provider_instance_id",
            "instance_id",
        ],
    ) else {
        return;
    };
    let provider = display_metadata(string(p, &["provider", "vendor"]));
    let account = display_metadata(string(p, &["account", "display_name"]));
    let label = match (provider, account) {
        (Some(provider), Some(account)) if provider != account => {
            Some(format!("{provider} {account}"))
        }
        (provider, account) => provider.or(account),
    };
    if let Some(label) = label {
        context.account_labels.insert(id.into(), label);
    }
}

fn run_label_hint(event_type: &str, p: &Map<String, Value>, stage: Option<&str>) -> Option<String> {
    if event_type == "WORKFLOW.RUN.STARTED" {
        if let Some(issue) = display_metadata(string(p, &["issue_id", "issueId"]))
            .filter(|issue| uuid::Uuid::parse_str(issue).is_err())
        {
            return Some(format!("Run {issue}"));
        }
        if let Some(definition) = string(p, &["definition_id", "definitionId"]) {
            let label = match definition.strip_prefix("tamma-ai.").unwrap_or(definition) {
                "issue-to-pr" | "issue_to_pr" => Some("Issue to pull request"),
                "bugfix-fast" | "bugfix_fast" => Some("Quick bug fix"),
                "parallel-feature" | "parallel_feature" => Some("Parallel feature"),
                _ => None,
            };
            if let Some(label) = label {
                return Some(label.into());
            }
        }
    }
    stage.map(|stage| format!("{} run", stage_label(stage)))
}

fn run_link(run: &Option<String>) -> Option<ActivityLink> {
    run.as_ref().map(|id| ActivityLink {
        kind: "run",
        run_id: Some(id.clone()),
        checkpoint_id: None,
        url: None,
        number: None,
    })
}

#[allow(clippy::too_many_arguments)]
fn item(
    event: &StoredEvent,
    project_id: String,
    run: Option<String>,
    agent: Option<String>,
    category: ActivityCategory,
    title: impl Into<String>,
    detail: Option<String>,
) -> ActivityItem {
    let agent = agent.map(|id| canonical_agent(&id));
    ActivityItem {
        id: event.event_id.to_string(),
        seq: event.seq,
        at: event.recorded_at.clone(),
        project_id,
        run_id: run,
        agent_label: agent.as_deref().map(agent_label),
        agent_id: agent,
        run_label: None,
        category,
        title: title.into(),
        detail,
        tamma_decided: false,
        done_stamp: false,
        decision: None,
        link: None,
    }
}

fn tool_kind(name: &str) -> Option<(&'static str, &'static str)> {
    match name.to_ascii_lowercase().as_str() {
        "edit" | "write" | "multiedit" | "notebookedit" | "file_write" => {
            Some(("Edited project files", "Edit failed"))
        }
        "bash" | "shell" | "shell_execute" => Some(("Ran a command", "Command failed")),
        _ => None,
    }
}

fn project_event(context: &mut ProjectionContext, event: &StoredEvent) -> Option<ActivityItem> {
    let p = event.payload.as_object()?;
    let ty = event.event_type.as_str();
    remember_account_label(context, p);
    let run = run_id(event, p);
    if let (Some(run), Some(project)) = (
        run.as_deref(),
        string(p, &["projectId", "project_id"]).or_else(|| tag(event, &["projectId"])),
    ) {
        context
            .run_projects
            .insert(run.to_owned(), project.to_owned());
    }
    let project = project_id(event, p, context, run.as_deref())?;
    let stage = string(p, &["stage_id", "stageId"]);
    if let (Some(run), Some(stage)) = (run.as_deref(), stage) {
        context
            .run_agents
            .insert(run.to_owned(), agent_id_for_stage(stage).into());
    }
    let payload_agent = string(p, &["role", "agent"])
        .map(str::to_owned)
        .or_else(|| {
            run.as_ref()
                .and_then(|id| context.run_agents.get(id).cloned())
        });
    let stage_detail = stage.map(|id| format!("Step: {}", stage_label(id)));
    let is_tamma_ai = p.get("source").and_then(Value::as_str) == Some("tamma_ai");

    let mut out = match ty {
        "ORC.MESSAGE.SUBMITTED" => item(
            event,
            project,
            run,
            None,
            ActivityCategory::Message,
            "You sent a message",
            None,
        ),
        "ORC.MESSAGE.APPENDED" => item(
            event,
            project,
            run,
            Some("orchestrator".into()),
            ActivityCategory::Message,
            "Tamma replied",
            None,
        ),
        "WORKFLOW.RUN.STARTED" => item(
            event,
            project,
            run,
            Some("orchestrator".into()),
            ActivityCategory::Run,
            "Run started",
            None,
        ),
        "WORKFLOW.RUN.WAITING" => item(
            event,
            project,
            run,
            payload_agent,
            ActivityCategory::Run,
            if is_tamma_ai {
                "Tamma AI paused the run"
            } else {
                "Run is waiting"
            },
            stage_detail,
        ),
        "WORKFLOW.RUN.ESCALATED" => item(
            event,
            project,
            run,
            payload_agent,
            ActivityCategory::Run,
            "Run needs you",
            stage_detail,
        ),
        "WORKFLOW.RUN.RESUMED" => item(
            event,
            project,
            run,
            payload_agent.or_else(|| Some("orchestrator".into())),
            ActivityCategory::Run,
            if is_tamma_ai {
                "Tamma AI resumed the run"
            } else {
                "Run resumed"
            },
            stage_detail,
        ),
        "WORKFLOW.RUN.COMPLETED" => item(
            event,
            project,
            run,
            Some("orchestrator".into()),
            ActivityCategory::Run,
            if p.get("dry_run").and_then(Value::as_bool) == Some(true) {
                "Run preview completed"
            } else {
                "Run completed"
            },
            None,
        ),
        "WORKFLOW.RUN.FAILED" => item(
            event,
            project,
            run,
            payload_agent,
            ActivityCategory::Error,
            "Run failed",
            stage_detail,
        ),
        "WORKFLOW.RUN.CANCELLED" => item(
            event,
            project,
            run,
            Some("orchestrator".into()),
            ActivityCategory::Run,
            "Run stopped",
            None,
        ),
        "WORKFLOW.RUN.REJECTED" => item(
            event,
            project,
            run,
            payload_agent,
            ActivityCategory::Run,
            "Run was rejected",
            stage_detail,
        ),
        "WORKFLOW.STAGE.COMPLETED" => {
            let label = stage_label(stage.unwrap_or(""));
            item(
                event,
                project,
                run,
                payload_agent,
                ActivityCategory::Run,
                format!("{label} completed"),
                None,
            )
        }
        "WORKFLOW.STAGE.FAILED" => {
            let label = stage_label(stage.unwrap_or(""));
            item(
                event,
                project,
                run,
                payload_agent,
                ActivityCategory::Error,
                format!("{label} failed"),
                None,
            )
        }
        "SUBTHREAD.SPAWN.RECORDED" => {
            let label = payload_agent.unwrap_or_else(|| "agent".into());
            let title = format!("{} started working", agent_label(&canonical_agent(&label)));
            item(
                event,
                project,
                run,
                Some(label),
                ActivityCategory::Agent,
                title,
                None,
            )
        }
        "SUBTHREAD.STATUS.CHANGED" => {
            if run.is_some() {
                return None;
            }
            let label = payload_agent.unwrap_or_else(|| "agent".into());
            let who = agent_label(&canonical_agent(&label));
            let (category, title) = match p.get("status").and_then(Value::as_str) {
                Some("error") => (
                    ActivityCategory::Error,
                    format!("{who} stopped with an error"),
                ),
                Some("done") => (ActivityCategory::Agent, format!("{who} finished")),
                Some("waiting") => (ActivityCategory::Agent, format!("{who} is waiting")),
                _ => (ActivityCategory::Agent, format!("{who} is working")),
            };
            item(event, project, run, Some(label), category, title, None)
        }
        "WORKFLOW.EFFECT.COMPLETED" => {
            let action = string(p, &["action_key", "actionKey"]).unwrap_or("");
            let title = match action {
                "effect:git.push" => "Changes pushed",
                "effect:forge.pr.create" => "Pull request opened",
                "effect:forge.pr.merge" => "Pull request merged",
                "effect:worktree.create" => "Working copy created",
                "tool:test_run" | "effect:ci.run.trigger" => "Checks ran",
                _ => "Agent action completed",
            };
            item(
                event,
                project,
                run,
                payload_agent,
                ActivityCategory::Change,
                title,
                stage_detail,
            )
        }
        "DECISION.AUDIT.MADE" => {
            let kind = string(p, &["decisionKind"])
                .and_then(|raw| {
                    serde_json::from_value::<DecisionKind>(Value::String(raw.into())).ok()
                })
                .unwrap_or(DecisionKind::ToolApproval);
            let action = safe_action_label(string(p, &["actionId"]));
            let level = number(p, &["level"])
                .and_then(|v| u8::try_from(v).ok())
                .unwrap_or(ALWAYS_HUMAN);
            let dial = number(p, &["dial"])
                .and_then(|v| u8::try_from(v).ok())
                .unwrap_or(0);
            let count = number(p, &["count"])
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(1);
            let decider = string(p, &["decider"])
                .and_then(|raw| {
                    serde_json::from_value::<DeciderKind>(Value::String(raw.into())).ok()
                })
                .unwrap_or(DeciderKind::Rules);
            let answered_by = if decider == DeciderKind::User {
                "You"
            } else {
                "Tamma automatically"
            };
            let choice = choice_label(string(p, &["choice"]));
            let reason = decision_reason(string(p, &["reasonCode"]), level, dial, count);
            let outcome = match p.get("outcome").and_then(Value::as_str) {
                Some("escalate") => "Needs you",
                Some("refuse") => "Refused",
                _ => "Proceed",
            };
            let category = if kind == DecisionKind::ToolApproval {
                ActivityCategory::Approval
            } else {
                ActivityCategory::Decision
            };
            let title = if decider == DeciderKind::User {
                format!("You decided: {action}")
            } else {
                format!("Tamma decided: {action}")
            };
            let answer = choice.clone().unwrap_or_else(|| outcome.into());
            let detail = Some(format!("{answered_by} · {answer} · {reason}"));
            let mut decision = item(
                event,
                project,
                run,
                Some("orchestrator".into()),
                category,
                title,
                detail,
            );
            decision.tamma_decided = decider != DeciderKind::User;
            decision.decision = Some(DecisionDetail {
                id: string(p, &["auditId"])
                    .map(str::to_owned)
                    .unwrap_or_else(|| event.event_id.to_string()),
                action,
                action_level: level,
                automation_level: dial,
                choice,
                reason,
                answered_by,
                outcome,
            });
            decision
        }
        "ORC.TOOL.APPROVAL_REQUIRED" | "APPROVAL.REQUEST.CREATED" | "APPROVAL.REQUEST.PENDING" => {
            item(
                event,
                project,
                run,
                Some("orchestrator".into()),
                ActivityCategory::Approval,
                "Approval was requested",
                None,
            )
        }
        "ORC.TOOL.COMPLETED" => item(
            event,
            project,
            run,
            Some("orchestrator".into()),
            ActivityCategory::Change,
            "Tamma completed an action",
            None,
        ),
        "ORC.TOOL.DENIED" => item(
            event,
            project,
            run,
            Some("orchestrator".into()),
            ActivityCategory::Approval,
            "Tamma did not allow an action",
            None,
        ),
        "ORC.TOOL.FAILED" => item(
            event,
            project,
            run,
            Some("orchestrator".into()),
            ActivityCategory::Error,
            "Tamma could not complete an action",
            None,
        ),
        "APPROVAL.RESPOND.COMPLETED"
        | "TASK.GATE.RESOLVED"
        | "THREAD.APPROVAL.RESOLVED"
        | "READING_ROOM.ANSWER.RECORDED" => {
            let choice = choice_label(string(
                p,
                &["choice", "decision", "response", "optionId", "option_id"],
            ));
            let decision_id = string(p, &["approvalId", "approval_id", "task_id", "decisionId"])
                .map(str::to_owned);
            let mut approval = item(
                event,
                project,
                run,
                Some("orchestrator".into()),
                ActivityCategory::Approval,
                "You answered an approval",
                choice
                    .clone()
                    .map(|answer| format!("Your answer: {answer}")),
            );
            approval.decision = decision_id.map(|id| DecisionDetail {
                id,
                action: "Approval".into(),
                action_level: 0,
                automation_level: 0,
                choice,
                reason: "Resolved by you.".into(),
                answered_by: "You",
                outcome: "Answered",
            });
            approval
        }
        "PROVIDER_RUN.TURN.STREAMED" => {
            let nested = p.get("event")?.as_object()?;
            match nested.get("type").and_then(Value::as_str)? {
                "tool_call_started" => {
                    let call = string(nested, &["call_id"])?;
                    let name = string(nested, &["name"])?;
                    tool_kind(name)?;
                    context.tool_names.insert(call.into(), name.into());
                    return None;
                }
                "tool_call_completed" => {
                    let call = string(nested, &["call_id"])?;
                    let name = context.tool_names.get(call)?.clone();
                    let (success, failure) = tool_kind(&name)?;
                    let failed = nested.get("is_error").and_then(Value::as_bool) == Some(true);
                    item(
                        event,
                        project,
                        run,
                        payload_agent,
                        if failed {
                            ActivityCategory::Error
                        } else {
                            ActivityCategory::Change
                        },
                        if failed { failure } else { success },
                        None,
                    )
                }
                "approval_requested" => item(
                    event,
                    project,
                    run,
                    payload_agent,
                    ActivityCategory::Approval,
                    "Approval was requested",
                    None,
                ),
                _ => return None,
            }
        }
        "WORKSPACE.DIFF.CAPTURED" | "CHECKPOINT.CAPTURE.SUCCEEDED" => {
            let checkpoint = string(p, &["checkpoint_id", "checkpointId"])?.to_owned();
            let mut change = item(
                event,
                project,
                run,
                payload_agent,
                ActivityCategory::Change,
                "Changes saved",
                Some("Open the saved diff to review this turn.".into()),
            );
            change.link = Some(ActivityLink {
                kind: "diff",
                run_id: change.run_id.clone(),
                checkpoint_id: Some(checkpoint),
                url: None,
                number: None,
            });
            change
        }
        "PR.LINK.CHANGED" => {
            let number = number(p, &["number", "pr_number"]);
            let detail = number.map(|number| format!("Pull request #{number}"));
            let mut pr = item(
                event,
                project,
                run,
                payload_agent.or_else(|| Some("forge".into())),
                ActivityCategory::Change,
                "Pull request linked",
                detail,
            );
            pr.link = Some(ActivityLink {
                kind: "pr",
                run_id: pr.run_id.clone(),
                checkpoint_id: None,
                url: safe_url(string(p, &["url"])),
                number,
            });
            pr
        }
        "PR.MERGE.SETTLED" => {
            let merged = p.get("merged").and_then(Value::as_bool) == Some(true);
            let number = number(p, &["number", "pr_number"]);
            let mut pr = item(
                event,
                project,
                run,
                payload_agent.or_else(|| Some("forge".into())),
                if merged {
                    ActivityCategory::Change
                } else {
                    ActivityCategory::Error
                },
                if merged {
                    "Pull request merged"
                } else {
                    "Pull request merge was not completed"
                },
                number.map(|number| format!("Pull request #{number}")),
            );
            pr.link = Some(ActivityLink {
                kind: "pr",
                run_id: pr.run_id.clone(),
                checkpoint_id: None,
                url: safe_url(string(p, &["url"])),
                number,
            });
            pr
        }
        "BRANCH_STACK.MERGE.PROGRESSED" => {
            let merged = p.get("merge_state").and_then(Value::as_str) == Some("merged");
            item(
                event,
                project,
                run,
                payload_agent.or_else(|| Some("forge".into())),
                if merged {
                    ActivityCategory::Change
                } else {
                    ActivityCategory::Run
                },
                if merged {
                    "Pull request merged"
                } else {
                    "Branch stack merge progressed"
                },
                number(p, &["pr_number"]).map(|number| format!("Pull request #{number}")),
            )
        }
        "PROVIDER.FAILOVER.SWITCHED" | "PROVIDER.SWITCHBACK.COMPLETED" => {
            let from = string(p, &["from", "switchedFrom"]);
            let to = string(p, &["to", "accountId"]);
            let from_label = account_label(context, from, "Previous account");
            let to_label = account_label(context, to, "New account");
            item(
                event,
                project,
                run,
                Some("orchestrator".into()),
                ActivityCategory::Account,
                "Tamma switched accounts",
                match (from, to) {
                    (Some(_), Some(_)) => Some(format!("From {from_label} to {to_label}")),
                    (None, Some(_)) => Some(format!("Now using {to_label}")),
                    _ => None,
                },
            )
        }
        "PROVIDER.QUOTA.RECOVERED" => {
            let to = string(p, &["accountId"])?;
            let from = string(p, &["switchedFrom"])?;
            let from_label = account_label(context, Some(from), "Previous account");
            let to_label = account_label(context, Some(to), "Recovered account");
            item(
                event,
                project,
                run,
                Some("orchestrator".into()),
                ActivityCategory::Account,
                "Tamma switched back to an account",
                Some(format!("From {from_label} to {to_label}")),
            )
        }
        "COST.TURN.RECORDED" => {
            let record = serde_json::from_value::<TurnUsageRecord>(event.payload.clone()).ok()?;
            let tokens = [
                record.tokens.input.get(),
                record.tokens.output.get(),
                record.tokens.cache_read.get(),
                record.tokens.cache_write.get(),
                record.tokens.reasoning.get(),
            ]
            .into_iter()
            .flatten()
            .fold(0u64, u64::saturating_add);
            let mut detail = format!("{tokens} reported tokens");
            if let Some(cost) = record.equivalent_cost_usd.as_deref() {
                detail.push_str(&format!(" · about ${cost} at API prices"));
            } else {
                detail.push_str(" · cost not reported");
            }
            item(
                event,
                project,
                run,
                Some(record.role),
                ActivityCategory::Usage,
                "Turn usage",
                Some(detail),
            )
        }
        "WORKFLOW.COMPLETION.CHECKED" => {
            let done = p.get("verdict").and_then(Value::as_str) == Some("all_done");
            let checks = p
                .get("checks")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let mut completion = item(
                event,
                project,
                run,
                Some("orchestrator".into()),
                ActivityCategory::Completion,
                if done {
                    "Done — everything you asked for is finished"
                } else {
                    "Completion checked — some work remains"
                },
                Some(format!("{checks} completion checks recorded")),
            );
            completion.done_stamp = done;
            completion.tamma_decided = true;
            completion
        }
        _ => return None,
    };

    out.run_label = run_label_hint(ty, p, stage);
    if out.link.is_none()
        && matches!(
            out.category,
            ActivityCategory::Run | ActivityCategory::Error
        )
    {
        out.link = run_link(&out.run_id);
    }
    Some(out)
}

fn event_types() -> Vec<EventType> {
    ACTIVITY_TYPES
        .iter()
        .chain(CONTEXT_TYPES)
        .filter_map(|raw| EventType::parse(raw).ok())
        .collect()
}

fn touch_project(state: &mut ProjectionState, project_id: &str) {
    if let Some(position) = state.project_order.iter().position(|id| id == project_id) {
        state.project_order.remove(position);
    }
    state.project_order.push_back(project_id.into());
}

fn insert_item(state: &mut ProjectionState, item: ActivityItem) {
    let project_id = item.project_id.clone();
    if !state.projects.contains_key(&project_id) {
        while state.projects.len() >= MAX_PROJECT_CACHES {
            let Some(oldest) = state.project_order.pop_front() else {
                break;
            };
            state.projects.remove(&oldest);
            state.evicted_projects.retain(|id| id != &oldest);
            while state.evicted_projects.len() >= MAX_PROJECT_CACHES {
                state.evicted_projects.pop_front();
            }
            state.evicted_projects.push_back(oldest);
        }
        let evicted = state.evicted_projects.contains(&project_id);
        state.projects.insert(
            project_id.clone(),
            ProjectActivity {
                evicted,
                ..ProjectActivity::default()
            },
        );
    }
    touch_project(state, &project_id);
    let Some(project) = state.projects.get_mut(&project_id) else {
        return;
    };
    if let (Some(id), Some(label)) = (&item.agent_id, &item.agent_label) {
        project.agent_facets.insert(id.clone(), label.clone());
        while project.agent_facets.len() > MAX_AGENT_FACETS {
            if let Some(oldest) = project.agent_facets.keys().next().cloned() {
                project.agent_facets.remove(&oldest);
            }
        }
    }
    if let Some(run) = &item.run_id {
        let hint = item.run_label.clone();
        match project.run_facets.get_mut(run) {
            Some(existing) => {
                let generic = existing
                    .strip_prefix("Run ")
                    .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()));
                if generic {
                    if let Some(hint) = hint {
                        *existing = hint;
                    }
                }
            }
            None => {
                let label = hint.unwrap_or_else(|| format!("Run {}", project.run_facets.len() + 1));
                project.run_facets.insert(run.clone(), label);
            }
        }
        while project.run_facets.len() > MAX_RUN_FACETS {
            if let Some(oldest) = project.run_facets.keys().next().cloned() {
                project.run_facets.remove(&oldest);
            }
        }
    }
    project.items.insert(item.seq, item);
    while project.items.len() > MAX_ITEMS_PER_PROJECT {
        project.items.pop_first();
        project.evicted = true;
    }
}

fn refresh(store: &Store, state: &mut ProjectionState) -> Result<(), RpcError> {
    let head = store.head().map_err(internal)?;
    if state.last > head {
        *state = ProjectionState::default();
    }
    if state.last == head {
        return Ok(());
    }
    let types = event_types();
    loop {
        let mut query = EventQuery::after(state.last);
        query.filter = EventFilter {
            types: types.clone(),
            tags: Vec::new(),
        };
        let page = store.read_page(&query).map_err(internal)?;
        #[cfg(test)]
        {
            state.scanned_events = state
                .scanned_events
                .saturating_add(page.events.len() as u64);
        }
        for event in &page.events {
            if let Some(item) = project_event(&mut state.context, event) {
                insert_item(state, item);
            }
        }
        let next = page.next_after_seq.max(state.last);
        state.last = next;
        if !page.has_more || next >= head || page.events.is_empty() && next >= page.head {
            break;
        }
    }
    state.last = head;
    Ok(())
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum FilterKind {
    #[default]
    All,
    Decisions,
    Approvals,
    Changes,
    Errors,
}

#[derive(Debug, Deserialize)]
struct Filters {
    project_id: String,
    #[serde(default)]
    run_id: Option<String>,
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    kind: FilterKind,
    #[serde(default)]
    only_tamma: bool,
}

#[derive(Debug, Deserialize)]
struct ListParams {
    #[serde(flatten)]
    filters: Filters,
    #[serde(default)]
    before_seq: Option<Seq>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct UpdatesParams {
    #[serde(flatten)]
    filters: Filters,
    #[serde(default)]
    after_seq: Seq,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct ReplayParams {
    project_id: String,
    run_id: String,
    #[serde(default)]
    through_seq: Option<Seq>,
}

#[derive(Debug, Deserialize)]
struct ReplayStateParams {
    project_id: String,
    run_id: String,
    seq: Seq,
}

fn matches(item: &ActivityItem, filters: &Filters) -> bool {
    if item.project_id != filters.project_id
        || filters
            .run_id
            .as_ref()
            .is_some_and(|id| item.run_id.as_ref() != Some(id))
        || filters
            .agent
            .as_ref()
            .is_some_and(|id| item.agent_id.as_ref() != Some(id))
        || filters.only_tamma && !item.tamma_decided
    {
        return false;
    }
    match filters.kind {
        FilterKind::All => true,
        FilterKind::Decisions => matches!(
            item.category,
            ActivityCategory::Decision | ActivityCategory::Completion
        ),
        FilterKind::Approvals => item.category == ActivityCategory::Approval,
        FilterKind::Changes => item.category == ActivityCategory::Change,
        FilterKind::Errors => item.category == ActivityCategory::Error,
    }
}

fn facets(state: &ProjectionState, project_id: &str) -> Value {
    let Some(project) = state.projects.get(project_id) else {
        return json!({"runs": [], "agents": []});
    };
    let rows = |rows: &BTreeMap<String, String>| {
        rows.iter()
            .map(|(id, label)| json!({"id": id, "label": label}))
            .collect::<Vec<_>>()
    };
    json!({
        "runs": rows(&project.run_facets),
        "agents": rows(&project.agent_facets),
    })
}

fn list_result(
    state: &ProjectionState,
    project_id: &str,
    mut items: Vec<ActivityItem>,
    has_more: bool,
    limit: usize,
) -> Value {
    items.truncate(limit);
    let next_before_seq = has_more
        .then(|| items.last().map(|item| item.seq))
        .flatten();
    json!({
        "items": items,
        "has_more": has_more,
        "next_before_seq": next_before_seq,
        "head": state.last,
        "facets": facets(state, project_id),
    })
}

fn older_from_store(
    store: &Store,
    filters: &Filters,
    before: Option<Seq>,
    take: usize,
) -> Result<(Vec<ActivityItem>, bool), RpcError> {
    let types = event_types();
    let mut context = ProjectionContext::default();
    let mut after = Seq::ZERO;
    let mut rows = VecDeque::with_capacity(take);
    let mut has_more = false;
    loop {
        let mut query = EventQuery::after(after);
        query.filter = EventFilter {
            types: types.clone(),
            tags: Vec::new(),
        };
        query.through_seq = before;
        let page = store.read_page(&query).map_err(internal)?;
        for event in &page.events {
            let Some(item) = project_event(&mut context, event) else {
                continue;
            };
            if before.is_some_and(|before| item.seq >= before) || !matches(&item, filters) {
                continue;
            }
            if rows.len() == take {
                rows.pop_front();
                has_more = true;
            }
            rows.push_back(item);
        }
        let next = page.next_after_seq.max(after);
        if !page.has_more || next <= after {
            break;
        }
        after = next;
    }
    Ok((rows.into_iter().rev().collect(), has_more))
}

fn list(store: &Store, state: &mut ProjectionState, p: ListParams) -> Result<Value, RpcError> {
    let limit = p.limit.unwrap_or(DEFAULT_PAGE).clamp(1, MAX_PAGE);
    let project_id = p.filters.project_id.clone();
    if !state.projects.contains_key(&project_id) && state.evicted_projects.contains(&project_id) {
        let (items, has_more) = older_from_store(store, &p.filters, p.before_seq, limit + 1)?;
        return Ok(list_result(state, &project_id, items, has_more, limit));
    }
    touch_project(state, &project_id);
    let Some(project) = state.projects.get(&project_id) else {
        return Ok(list_result(state, &project_id, Vec::new(), false, limit));
    };
    let upper = p.before_seq.map_or(Bound::Unbounded, Bound::Excluded);
    let mut matching = project
        .items
        .range((Bound::Unbounded, upper))
        .rev()
        .filter(|(_, item)| matches(item, &p.filters))
        .take(limit + 1)
        .map(|(_, item)| item.clone())
        .collect::<Vec<_>>();
    let mut has_more = matching.len() > limit;
    if project.evicted && matching.len() <= limit {
        let oldest = project.items.first_key_value().map(|(seq, _)| *seq);
        let before = match (p.before_seq, oldest) {
            (Some(before), Some(oldest)) => Some(before.min(oldest)),
            (Some(before), None) => Some(before),
            (None, oldest) => oldest,
        };
        let needed = limit + 1 - matching.len();
        let (older, older_has_more) = older_from_store(store, &p.filters, before, needed)?;
        matching.extend(older);
        has_more = matching.len() > limit || older_has_more;
    }
    Ok(list_result(state, &project_id, matching, has_more, limit))
}

fn updates(state: &ProjectionState, p: UpdatesParams) -> Value {
    let limit = p.limit.unwrap_or(DEFAULT_PAGE).clamp(1, MAX_PAGE);
    let empty = json!({"runs": [], "agents": []});
    if state.evicted_projects.contains(&p.filters.project_id)
        && !state.projects.contains_key(&p.filters.project_id)
    {
        return json!({
            "items": [], "has_more": false, "next_after_seq": p.after_seq,
            "head": state.last, "facets": empty, "reset": true,
        });
    }
    let Some(project) = state.projects.get(&p.filters.project_id) else {
        return json!({
            "items": [], "has_more": false, "next_after_seq": state.last.max(p.after_seq),
            "head": state.last, "facets": empty, "reset": false,
        });
    };
    let oldest = project.items.first_key_value().map(|(seq, _)| *seq);
    let reset = p.after_seq > state.last
        || project.evicted && oldest.is_some_and(|oldest| p.after_seq < oldest);
    if reset {
        return json!({
            "items": [], "has_more": false, "next_after_seq": p.after_seq,
            "head": state.last, "facets": facets(state, &p.filters.project_id), "reset": true,
        });
    }
    let lower = Bound::Excluded(p.after_seq);
    let mut matching = project
        .items
        .range((lower, Bound::Unbounded))
        .filter(|(_, item)| matches(item, &p.filters))
        .take(limit + 1)
        .map(|(_, item)| item.clone())
        .collect::<Vec<_>>();
    let has_more = matching.len() > limit;
    matching.truncate(limit);
    let next_after_seq = if has_more {
        matching.last().map_or(p.after_seq, |item| item.seq)
    } else {
        state.last.max(p.after_seq)
    };
    json!({
        "items": matching,
        "has_more": has_more,
        "next_after_seq": next_after_seq,
        "head": state.last,
        "facets": facets(state, &p.filters.project_id),
        "reset": false,
    })
}

fn replay_from_store(store: &Store, p: &ReplayParams) -> Result<Value, RpcError> {
    let filters = Filters {
        project_id: p.project_id.clone(),
        run_id: Some(p.run_id.clone()),
        agent: None,
        kind: FilterKind::All,
        only_tamma: false,
    };
    let types = event_types();
    let mut context = ProjectionContext::default();
    let mut after = Seq::ZERO;
    let mut steps = Vec::with_capacity(MAX_REPLAY_STEPS + 1);
    loop {
        let mut query = EventQuery::after(after);
        query.filter = EventFilter {
            types: types.clone(),
            tags: Vec::new(),
        };
        query.through_seq = p.through_seq;
        let page = store.read_page(&query).map_err(internal)?;
        for event in &page.events {
            if let Some(item) = project_event(&mut context, event) {
                if matches(&item, &filters) {
                    steps.push(item);
                    if steps.len() > MAX_REPLAY_STEPS {
                        return Ok(json!({
                            "steps": steps.into_iter().take(MAX_REPLAY_STEPS).collect::<Vec<_>>(),
                            "truncated": true,
                        }));
                    }
                }
            }
        }
        let next = page.next_after_seq.max(after);
        if !page.has_more || next <= after {
            break;
        }
        after = next;
    }
    Ok(json!({"steps": steps, "truncated": false}))
}

fn replay(store: &Store, state: &ProjectionState, p: ReplayParams) -> Result<Value, RpcError> {
    let filters = Filters {
        project_id: p.project_id.clone(),
        run_id: Some(p.run_id.clone()),
        agent: None,
        kind: FilterKind::All,
        only_tamma: false,
    };
    let Some(project) = state.projects.get(&p.project_id) else {
        if state.evicted_projects.contains(&p.project_id) {
            return replay_from_store(store, &p);
        }
        return Ok(json!({"steps": [], "truncated": false}));
    };
    let upper = p.through_seq.map_or(Bound::Unbounded, Bound::Included);
    let steps = project
        .items
        .range((Bound::Unbounded, upper))
        .filter(|(_, item)| matches(item, &filters))
        .take(MAX_REPLAY_STEPS + 1)
        .map(|(_, item)| item.clone())
        .collect::<Vec<_>>();
    if project.evicted && steps.len() <= MAX_REPLAY_STEPS {
        return replay_from_store(store, &p);
    }
    let truncated = steps.len() > MAX_REPLAY_STEPS;
    Ok(json!({
        "steps": steps.into_iter().take(MAX_REPLAY_STEPS).collect::<Vec<_>>(),
        "truncated": truncated,
    }))
}

fn replay_state(
    store: &Store,
    state: &mut ProjectionState,
    mut p: ReplayStateParams,
) -> Result<Value, RpcError> {
    p.seq = p.seq.min(state.last);
    let key = (p.project_id.clone(), p.run_id.clone());
    if !state.replays.contains_key(&key) {
        while state.replays.len() >= MAX_RUN_REPLAYS {
            let Some(oldest) = state.replay_order.pop_front() else {
                break;
            };
            state.replays.remove(&oldest);
        }
        state
            .replays
            .insert(key.clone(), RunReplay::new().map_err(internal)?);
    }
    if let Some(position) = state.replay_order.iter().position(|entry| entry == &key) {
        state.replay_order.remove(position);
    }
    state.replay_order.push_back(key.clone());
    let Some(replay) = state.replays.get_mut(&key) else {
        return Err(RpcError::new(
            ErrorCode::Internal,
            "replay cache unavailable",
        ));
    };
    if let Some(cached) = replay.states.get(&p.seq) {
        return Ok(json!({"seq": p.seq, "run": cached}));
    }
    let (seq, row) = replay
        .session
        .projection_at(store, p.seq, "WORKFLOW", &p.run_id)
        .map_err(internal)?;
    let run = row
        .filter(|row| {
            row.state
                .as_object()
                .and_then(|state| string(state, &["project_id", "projectId"]))
                == Some(p.project_id.as_str())
        })
        .map(|row| {
            let state = row.state.as_object();
            let stage = state.and_then(|state| string(state, &["stage_id"]));
            let status = match row.status.as_str() {
                "running" => "Running",
                "waiting" => "Waiting",
                "escalated" => "Needs you",
                "completed" => "Completed",
                "dry_run_completed" => "Preview completed",
                "failed" => "Failed",
                "cancelled" => "Stopped",
                "rejected" => "Rejected",
                _ => "State recorded",
            };
            ReplayRunState {
                id: row.id,
                status,
                stage: stage.map(stage_label),
            }
        });
    while replay.states.len() >= MAX_REPLAY_STATES {
        let Some(oldest) = replay.order.pop_front() else {
            break;
        };
        replay.states.remove(&oldest);
    }
    replay.order.push_back(p.seq);
    replay.states.insert(p.seq, run.clone());
    Ok(json!({"seq": seq, "run": run}))
}

fn call(store: &Store, method: &str, raw: Option<Value>) -> Result<Value, RpcError> {
    let projection = projection_for(store);
    let mut state = projection.state.lock().unwrap_or_else(|p| p.into_inner());
    refresh(store, &mut state)?;
    match method {
        "activity.list" => list(store, &mut state, params(raw)?),
        "activity.updates" => Ok(updates(&state, params(raw)?)),
        "activity.replay" => replay(store, &state, params(raw)?),
        "activity.replay_state" => replay_state(store, &mut state, params(raw)?),
        other => Err(RpcError::new(
            ErrorCode::MethodNotFound,
            format!("unknown method `{other}`"),
        )),
    }
}

pub(crate) async fn dispatch(
    state: &Arc<super::router::ServerState>,
    method: &str,
    raw: Option<Value>,
) -> Result<Value, RpcError> {
    let store = state.store.clone();
    let method = method.to_owned();
    tokio::task::spawn_blocking(move || call(&store, &method, raw))
        .await
        .map_err(|_| RpcError::new(ErrorCode::Internal, "activity read task failed"))?
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use tamma_core::{EventType, NewEvent};
    use tamma_providers::pricing::Pricing;
    use tamma_providers::turn_usage::{
        price_turn, ModelSource, TokenCount, TurnFacts, TurnTokens, UsageSource,
    };
    use tamma_store::{AppendRequest, StoreConfig};

    fn stored(ty: &str, payload: Value) -> StoredEvent {
        StoredEvent {
            seq: Seq::new(1).unwrap(),
            event_id: uuid::Uuid::now_v7(),
            event_type: EventType::parse(ty).unwrap(),
            schema_version: 1,
            recorded_at: "2026-01-01T00:00:00Z".into(),
            correlation_id: uuid::Uuid::now_v7(),
            causation_id: None,
            command_id: None,
            payload,
            tags: Vec::new(),
        }
    }

    fn payload(extra: Value) -> Value {
        let mut base = json!({"project_id": "p1", "workflow_id": "r1"});
        if let (Some(base), Value::Object(extra)) = (base.as_object_mut(), extra) {
            base.extend(extra);
        }
        base
    }

    fn case(ty: &str, extra: Value) -> StoredEvent {
        stored(ty, payload(extra))
    }

    fn usage() -> Value {
        json!(price_turn(
            &Pricing::shipped(),
            TurnFacts {
                turn_id: "t1".into(),
                at_ms: 1_767_225_600_000,
                project_id: Some("p1".into()),
                run_id: Some("r1".into()),
                role: "implementer".into(),
                agent_id: "a1".into(),
                account_id: "work".into(),
                provider: "test".into(),
                billing: "api".into(),
                model: "claude-sonnet-4-5".into(),
                model_source: ModelSource::Reported,
                tokens: TurnTokens {
                    input: TokenCount::reported(100),
                    output: TokenCount::reported(20),
                    cache_read: TokenCount::reported(0),
                    cache_write: TokenCount::reported(0),
                    reasoning: TokenCount::NOT_REPORTED,
                },
                usage_source: UsageSource::Turn,
                duration_ms: Some(10),
                provider_reported_cost_micros: None,
                single_request: true,
            },
        ))
    }

    fn fixture() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_at(
            &dir.path().join("activity.db"),
            &dir.path().join("blobs"),
            StoreConfig::default(),
        )
        .unwrap();
        (dir, store)
    }

    fn append(store: &Store, events: Vec<StoredEvent>) {
        let events = events
            .into_iter()
            .map(|event| NewEvent::new(event.event_type, event.payload))
            .collect::<Vec<_>>();
        for chunk in events.chunks(256) {
            store.append(AppendRequest::events(chunk.to_vec())).unwrap();
        }
    }

    #[test]
    fn every_supported_event_kind_maps_to_plain_text() {
        let mut context = ProjectionContext::default();
        let mut cases = vec![
            case("ORC.MESSAGE.SUBMITTED", json!({"text": "private body"})),
            case("ORC.MESSAGE.APPENDED", json!({"text": "private reply"})),
            case("WORKFLOW.RUN.STARTED", json!({})),
            case("WORKFLOW.RUN.WAITING", json!({"stage_id": "plan"})),
            case(
                "WORKFLOW.RUN.WAITING",
                json!({"stage_id": "plan", "source": "tamma_ai"}),
            ),
            case("WORKFLOW.RUN.ESCALATED", json!({"stage_id": "review"})),
            case("WORKFLOW.RUN.RESUMED", json!({"stage_id": "plan"})),
            case("WORKFLOW.RUN.COMPLETED", json!({})),
            case("WORKFLOW.RUN.FAILED", json!({"message": "private failure"})),
            case(
                "WORKFLOW.RUN.CANCELLED",
                json!({"reason": "private reason"}),
            ),
            case("WORKFLOW.RUN.REJECTED", json!({})),
            case("WORKFLOW.STAGE.COMPLETED", json!({"stage_id": "implement"})),
            case("WORKFLOW.STAGE.FAILED", json!({"stage_id": "implement"})),
            case(
                "WORKFLOW.EFFECT.COMPLETED",
                json!({"action_key": "effect:git.push"}),
            ),
            case("SUBTHREAD.SPAWN.RECORDED", json!({"agent": "implementer"})),
            stored(
                "SUBTHREAD.STATUS.CHANGED",
                json!({"projectId": "p1", "agent": "implementer", "status": "error"}),
            ),
            case(
                "DECISION.AUDIT.MADE",
                json!({
                    "auditId": "a1", "decisionKind": "tool_approval", "actionId": "tool:file_write",
                    "actionLabel": "Edit project file", "level": 75, "dial": 80,
                    "outcome": "proceed", "choice": "allow_once", "decider": "fast_decisions",
                    "reasonCode": "fast_decisions_chosen", "reason": "untrusted free text"
                }),
            ),
            case("ORC.TOOL.COMPLETED", json!({})),
            case("ORC.TOOL.APPROVAL_REQUIRED", json!({})),
            case("ORC.TOOL.DENIED", json!({})),
            case("ORC.TOOL.FAILED", json!({})),
            case("APPROVAL.REQUEST.CREATED", json!({})),
            case("APPROVAL.REQUEST.PENDING", json!({})),
            case(
                "APPROVAL.RESPOND.COMPLETED",
                json!({"decision": "approved"}),
            ),
            case(
                "TASK.GATE.RESOLVED",
                json!({"response": "accept", "task_id": "task1"}),
            ),
            case(
                "THREAD.APPROVAL.RESOLVED",
                json!({"decision": "approved", "approvalId": "a1"}),
            ),
            case(
                "READING_ROOM.ANSWER.RECORDED",
                json!({"optionId": "accept", "decisionId": "d1"}),
            ),
            case(
                "PROVIDER_RUN.TURN.STREAMED",
                json!({"event": {"type": "tool_call_started", "call_id": "call1", "name": "Edit", "input": {"secret": "not copied"}}}),
            ),
            case(
                "PROVIDER_RUN.TURN.STREAMED",
                json!({"event": {"type": "tool_call_completed", "call_id": "call1", "is_error": false, "output": {"bytes": 100}}}),
            ),
            case(
                "PROVIDER_RUN.TURN.STREAMED",
                json!({"event": {"type": "approval_requested", "input": {"bytes": 100}}}),
            ),
            case("WORKSPACE.DIFF.CAPTURED", json!({"checkpoint_id": "cp1"})),
            case(
                "CHECKPOINT.CAPTURE.SUCCEEDED",
                json!({"checkpoint_id": "cp1"}),
            ),
            case("PR.LINK.CHANGED", json!({"number": 7, "repo": "acme/app"})),
            case(
                "PR.MERGE.SETTLED",
                json!({"number": 7, "repo": "acme/app", "merged": true}),
            ),
            case(
                "BRANCH_STACK.MERGE.PROGRESSED",
                json!({"pr_number": 7, "merge_state": "merged"}),
            ),
            case(
                "PROVIDER.FAILOVER.SWITCHED",
                json!({"from": "one", "to": "two"}),
            ),
            case(
                "PROVIDER.SWITCHBACK.COMPLETED",
                json!({"from": "two", "to": "one"}),
            ),
            case(
                "PROVIDER.QUOTA.RECOVERED",
                json!({"switchedFrom": "two", "accountId": "one"}),
            ),
            case("COST.TURN.RECORDED", usage()),
            case(
                "WORKFLOW.COMPLETION.CHECKED",
                json!({"verdict": "all_done", "checks": [{"id": "tests", "ok": true}], "summary": "private summary"}),
            ),
        ];
        let seen = cases
            .iter()
            .map(|event| event.event_type.as_str().to_owned())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            seen,
            ACTIVITY_TYPES.iter().map(|ty| (*ty).to_owned()).collect()
        );

        for event in &mut cases {
            let projected = project_event(&mut context, event);
            if event.event_type.as_str() == "PROVIDER_RUN.TURN.STREAMED"
                && event.payload["event"]["type"] == "tool_call_started"
            {
                assert!(
                    projected.is_none(),
                    "tool starts are context, not timeline rows"
                );
                continue;
            }
            let projected =
                projected.unwrap_or_else(|| panic!("{} was not projected", event.event_type));
            assert!(!projected.title.trim().is_empty());
            let shown = json!({
                "title": projected.title,
                "detail": projected.detail,
                "agent": projected.agent_label,
                "decision": projected.decision,
            })
            .to_string()
            .to_ascii_lowercase();
            for banned in [
                "workflow.",
                "orc.",
                "decision.audit",
                "provider_run",
                "tammad",
                "daemon",
                "orchestrat",
                "brain",
                "private body",
                "private reply",
                "private failure",
                "private reason",
                "untrusted free text",
                "private summary",
                "not copied",
            ] {
                assert!(
                    !shown.contains(banned),
                    "{} leaked {banned:?}: {shown}",
                    event.event_type
                );
            }
        }
    }

    #[test]
    fn filters_paging_live_updates_and_replay_use_committed_history() {
        let (_dir, store) = fixture();
        append(
            &store,
            vec![
                case("WORKFLOW.RUN.STARTED", json!({"status": "running"})),
                case(
                    "WORKFLOW.STAGE.COMPLETED",
                    json!({"status": "running", "stage_id": "implement"}),
                ),
                case(
                    "DECISION.AUDIT.MADE",
                    json!({"auditId": "auto", "decisionKind": "plan_acceptance", "actionId": "document-type:plan", "actionLabel": "Accept plan", "level": 75, "dial": 80, "outcome": "proceed", "choice": "accept", "decider": "rules", "reasonCode": "within_dial"}),
                ),
                case(
                    "DECISION.AUDIT.MADE",
                    json!({"auditId": "human", "decisionKind": "tool_approval", "actionId": "tool:shell_execute", "actionLabel": "Run a command", "level": 85, "dial": 80, "outcome": "proceed", "choice": "allow_once", "decider": "user", "reasonCode": "human_resolved"}),
                ),
                case(
                    "CHECKPOINT.CAPTURE.SUCCEEDED",
                    json!({"checkpoint_id": "cp1"}),
                ),
                case(
                    "WORKFLOW.RUN.FAILED",
                    json!({"status": "failed", "stage_id": "implement"}),
                ),
                stored(
                    "WORKFLOW.RUN.STARTED",
                    json!({"project_id": "p2", "workflow_id": "r2", "status": "running"}),
                ),
            ],
        );
        let base = |extra: Value| {
            let mut base = json!({"project_id": "p1", "limit": 2});
            base.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            base
        };
        let first = call(&store, "activity.list", Some(base(json!({})))).unwrap();
        assert_eq!(first["items"].as_array().unwrap().len(), 2);
        assert_eq!(first["items"][0]["seq"], "6");
        assert_eq!(first["items"][1]["seq"], "5");
        assert_eq!(first["has_more"], true);
        let second = call(
            &store,
            "activity.list",
            Some(base(
                json!({"before_seq": first["next_before_seq"].clone()}),
            )),
        )
        .unwrap();
        assert_eq!(second["items"][0]["seq"], "4");
        assert_eq!(second["items"][1]["seq"], "3");
        let third = call(
            &store,
            "activity.list",
            Some(base(
                json!({"before_seq": second["next_before_seq"].clone()}),
            )),
        )
        .unwrap();
        assert_eq!(third["items"][0]["seq"], "2");
        assert_eq!(third["items"][1]["seq"], "1");
        assert_eq!(third["has_more"], false);

        for (kind, seq) in [
            ("decisions", "3"),
            ("approvals", "4"),
            ("changes", "5"),
            ("errors", "6"),
        ] {
            let page = call(
                &store,
                "activity.list",
                Some(base(json!({"kind": kind, "limit": 20}))),
            )
            .unwrap();
            let items = page["items"].as_array().unwrap();
            assert!(
                items.iter().any(|item| item["seq"] == seq),
                "{kind}: {items:?}"
            );
        }
        let automatic = call(
            &store,
            "activity.list",
            Some(base(json!({"only_tamma": true, "limit": 20}))),
        )
        .unwrap();
        assert_eq!(automatic["items"].as_array().unwrap().len(), 1);
        assert_eq!(automatic["items"][0]["decision"]["id"], "auto");
        let agent = call(
            &store,
            "activity.list",
            Some(base(json!({"agent": "implementer", "limit": 20}))),
        )
        .unwrap();
        assert!(agent["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["agent_id"] == "implementer"));
        let other = call(
            &store,
            "activity.list",
            Some(json!({"project_id": "p2", "limit": 20})),
        )
        .unwrap();
        assert_eq!(other["items"].as_array().unwrap().len(), 1);

        let replay = call(
            &store,
            "activity.replay",
            Some(json!({"project_id": "p1", "run_id": "r1"})),
        )
        .unwrap();
        assert_eq!(replay["steps"].as_array().unwrap().len(), 6);
        assert_eq!(replay["steps"][0]["seq"], "1");
        assert_eq!(replay["steps"][5]["seq"], "6");
        let state = call(
            &store,
            "activity.replay_state",
            Some(json!({"project_id": "p1", "run_id": "r1", "seq": "2"})),
        )
        .unwrap();
        assert_eq!(state["run"]["status"], "Running");
        assert_eq!(state["run"]["stage"], "Implementation");
        let repeated = call(
            &store,
            "activity.replay_state",
            Some(json!({"project_id": "p1", "run_id": "r1", "seq": "2"})),
        )
        .unwrap();
        assert_eq!(repeated["run"], state["run"]);
        for params in [
            json!({"project_id": "p2", "run_id": "r1", "seq": "2"}),
            json!({"project_id": "p1", "run_id": "missing", "seq": "2"}),
        ] {
            let negative = call(&store, "activity.replay_state", Some(params)).unwrap();
            assert_eq!(negative["run"], Value::Null);
        }

        append(
            &store,
            vec![case(
                "ORC.MESSAGE.APPENDED",
                json!({"text": "not rendered"}),
            )],
        );
        let live = call(
            &store,
            "activity.updates",
            Some(json!({"project_id": "p1", "after_seq": first["head"].clone()})),
        )
        .unwrap();
        assert_eq!(live["items"].as_array().unwrap().len(), 1);
        assert_eq!(live["items"][0]["title"], "Tamma replied");
        assert_eq!(live["has_more"], false);
        let quiet = call(
            &store,
            "activity.updates",
            Some(json!({"project_id": "p1", "after_seq": live["next_after_seq"].clone()})),
        )
        .unwrap();
        assert!(quiet["items"].as_array().unwrap().is_empty());
    }

    #[test]
    fn completion_appears_when_available_and_fake_secret_fields_are_never_rendered() {
        let (_dir, store) = fixture();
        const MARKER: &str = "sk_test_FAKE_ACTIVITY_MARKER_NEVER_RENDER";
        append(
            &store,
            vec![case(
                "ORC.MESSAGE.SUBMITTED",
                json!({"text": MARKER, "secret_value": MARKER, "nested": {"credential": MARKER}}),
            )],
        );
        let before = call(&store, "activity.list", Some(json!({"project_id": "p1"}))).unwrap();
        assert!(!before.to_string().contains(MARKER));
        assert!(!before.to_string().contains("done_stamp\":true"));
        let head = before["head"].clone();

        append(
            &store,
            vec![case(
                "WORKFLOW.COMPLETION.CHECKED",
                json!({"verdict": "all_done", "checks": [], "summary": MARKER, "unexpected_secret": MARKER}),
            )],
        );
        let after = call(
            &store,
            "activity.updates",
            Some(json!({"project_id": "p1", "after_seq": head})),
        )
        .unwrap();
        assert_eq!(after["items"][0]["done_stamp"], true);
        assert_eq!(
            after["items"][0]["title"],
            "Done — everything you asked for is finished"
        );
        assert!(!after.to_string().contains(MARKER));
    }

    #[test]
    fn metadata_markers_are_dropped_and_account_labels_replace_instance_ids() {
        let (_dir, store) = fixture();
        const MARKER: &str = "sk_test_FAKE_ACTIVITY_METADATA_MARKER";
        append(
            &store,
            vec![
                case(
                    "PROVIDER.QUOTA.UPDATED",
                    json!({"provider_instance_id": "one", "accountId": "one", "provider": "Claude", "account": "Work", "status": "active"}),
                ),
                case(
                    "DECISION.AUDIT.MADE",
                    json!({"auditId": "safe-audit", "decisionKind": "plan_acceptance", "actionId": MARKER, "actionLabel": MARKER, "level": 80, "dial": 85, "outcome": "proceed", "choice": "accept", "decider": "rules", "reasonCode": "decider_overrode_looser"}),
                ),
                case(
                    "PR.LINK.CHANGED",
                    json!({"number": 7, "repo": MARKER, "url": MARKER}),
                ),
                case(
                    "PROVIDER.FAILOVER.SWITCHED",
                    json!({"provider_instance_id": "one", "from": "one", "to": MARKER}),
                ),
                case(
                    "PROVIDER.QUOTA.RECOVERED",
                    json!({"provider_instance_id": MARKER, "switchedFrom": MARKER, "accountId": MARKER, "provider": MARKER, "account": MARKER, "status": "active"}),
                ),
            ],
        );
        let page = call(
            &store,
            "activity.list",
            Some(json!({"project_id": "p1", "limit": 20})),
        )
        .unwrap();
        let wire = page.to_string();
        assert!(!wire.contains(MARKER), "{wire}");
        assert!(wire.contains("Claude Work"), "{wire}");
        assert!(wire.contains("An action"), "{wire}");
    }

    #[test]
    fn update_overflow_and_replay_truncation_have_explicit_cursors() {
        let (_dir, store) = fixture();
        append(
            &store,
            vec![
                case("WORKFLOW.RUN.STARTED", json!({"status": "running"})),
                case("ORC.MESSAGE.APPENDED", json!({"text": "one"})),
                case("ORC.MESSAGE.APPENDED", json!({"text": "two"})),
            ],
        );
        let first = call(
            &store,
            "activity.updates",
            Some(json!({"project_id": "p1", "after_seq": "0", "limit": 1})),
        )
        .unwrap();
        assert_eq!(first["has_more"], true);
        assert_eq!(first["items"][0]["seq"], "1");
        assert_eq!(first["next_after_seq"], "1");
        let second = call(
            &store,
            "activity.updates",
            Some(json!({"project_id": "p1", "after_seq": first["next_after_seq"].clone(), "limit": 1})),
        )
        .unwrap();
        assert_eq!(second["items"][0]["seq"], "2");
        assert_eq!(second["has_more"], true);
        assert_eq!(second["next_after_seq"], "2");

        append(
            &store,
            (0..501)
                .map(|_| {
                    case(
                        "WORKFLOW.RUN.WAITING",
                        json!({"status": "waiting", "stage_id": "plan"}),
                    )
                })
                .collect(),
        );
        let replay = call(
            &store,
            "activity.replay",
            Some(json!({"project_id": "p1", "run_id": "r1"})),
        )
        .unwrap();
        assert_eq!(replay["steps"].as_array().unwrap().len(), MAX_REPLAY_STEPS);
        assert_eq!(replay["truncated"], true);
    }

    #[test]
    fn retained_cache_is_bounded_incremental_and_deep_pages_use_the_store() {
        let (_dir, store) = fixture();
        append(
            &store,
            (0..MAX_ITEMS_PER_PROJECT + 5)
                .map(|_| case("ORC.MESSAGE.APPENDED", json!({"text": "not copied"})))
                .collect(),
        );
        let mut state = ProjectionState::default();
        refresh(&store, &mut state).unwrap();
        let first = list(
            &store,
            &mut state,
            serde_json::from_value(json!({"project_id": "p1", "limit": 50})).unwrap(),
        )
        .unwrap();
        assert_eq!(first["items"].as_array().unwrap().len(), 50);
        assert_eq!(first["facets"]["runs"][0]["label"], "Run 1");
        let project = &state.projects["p1"];
        assert_eq!(project.items.len(), MAX_ITEMS_PER_PROJECT);
        assert!(project.evicted);
        assert_eq!(
            *project.items.first_key_value().unwrap().0,
            Seq::new(6).unwrap()
        );
        let scanned = state.scanned_events;
        assert_eq!(scanned, (MAX_ITEMS_PER_PROJECT + 5) as u64);

        append(
            &store,
            vec![
                case("ORC.MESSAGE.APPENDED", json!({"text": "new one"})),
                case("ORC.MESSAGE.APPENDED", json!({"text": "new two"})),
            ],
        );
        refresh(&store, &mut state).unwrap();
        assert_eq!(state.scanned_events, scanned + 2);
        let live = updates(
            &state,
            serde_json::from_value(json!({"project_id": "p1", "after_seq": first["head"].clone()}))
                .unwrap(),
        );
        assert_eq!(live["items"].as_array().unwrap().len(), 2);

        let older = list(
            &store,
            &mut state,
            serde_json::from_value(json!({"project_id": "p1", "before_seq": "6", "limit": 3}))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(older["items"][0]["seq"], "5");
        assert_eq!(older["items"][1]["seq"], "4");
        assert_eq!(older["items"][2]["seq"], "3");
        assert_eq!(older["has_more"], true);
    }

    #[test]
    fn refresh_resets_a_projection_whose_cursor_is_ahead_of_the_store() {
        let (_dir, store) = fixture();
        append(
            &store,
            vec![
                case("ORC.MESSAGE.APPENDED", json!({"text": "one"})),
                case("ORC.MESSAGE.APPENDED", json!({"text": "two"})),
            ],
        );
        let mut state = ProjectionState::default();
        refresh(&store, &mut state).unwrap();
        assert_eq!(state.scanned_events, 2);
        state.last = Seq::new(50).unwrap();
        refresh(&store, &mut state).unwrap();
        assert_eq!(state.last, Seq::new(2).unwrap());
        assert_eq!(state.scanned_events, 2);
        assert_eq!(state.projects["p1"].items.len(), 2);
    }

    #[test]
    fn tamma_ai_source_and_run_facets_use_human_attribution() {
        let mut context = ProjectionContext::default();
        let normal = case(
            "WORKFLOW.RUN.WAITING",
            json!({"definition_id": "tamma-ai.issue-to-pr", "stage_id": "plan"}),
        );
        assert_eq!(
            project_event(&mut context, &normal).unwrap().title,
            "Run is waiting"
        );
        let cloud = case(
            "WORKFLOW.RUN.WAITING",
            json!({"definition_id": "tamma-ai.issue-to-pr", "source": "tamma_ai", "stage_id": "plan"}),
        );
        assert_eq!(
            project_event(&mut context, &cloud).unwrap().title,
            "Tamma AI paused the run"
        );

        let (_dir, store) = fixture();
        append(
            &store,
            vec![case(
                "WORKFLOW.RUN.STARTED",
                json!({"status": "running", "issue_id": "ISSUE-42"}),
            )],
        );
        let page = call(&store, "activity.list", Some(json!({"project_id": "p1"}))).unwrap();
        assert_eq!(page["facets"]["runs"][0]["label"], "Run ISSUE-42");
        let reason = decision_reason(Some("within_dial"), 75, 85, 1);
        assert_eq!(reason, "within your automation level 85");
        assert!(!reason.contains("dial"));
        let reason = decision_reason(Some("decider_overrode_looser"), 75, 85, 1);
        assert!(!reason.contains("decider"));
    }
}
