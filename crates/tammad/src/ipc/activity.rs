//! Per-project Activity read projection.
//!
//! Only allowlisted, non-secret metadata crosses this boundary. In particular, message bodies,
//! tool arguments and output, failure messages, completion summaries, and unknown payload fields
//! are deliberately never copied into an Activity item.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ops::{Bound, ControlFlow};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tamma_core::{ErrorCode, EventFilter, EventType, Seq, StoredEvent};
use tamma_decide::decision::{ActionShape, DeciderKind, DecisionKind, ReasonCode, ALWAYS_HUMAN};
use tamma_providers::turn_usage::TurnUsageRecord;
use tamma_store::{EventQuery, ReplaySession, Store};

use super::router::params;
use super::rpc::RpcError;

const DEFAULT_PAGE: usize = 50;
const MAX_PAGE: usize = 100;
const MAX_REPLAY_STEPS: usize = 500;
// Tests run in parallel, each with its own store; a small cache there lets one test evict
// another's projection mid-test (seen as a flaky Windows failure).
const MAX_STORE_CACHES: usize = if cfg!(test) { 1_024 } else { 8 };
const MAX_PROJECT_CACHES: usize = 64;
const MAX_ITEMS_PER_PROJECT: usize = 1_000;
const MAX_RUN_FACETS: usize = 256;
const MAX_AGENT_FACETS: usize = 64;
const MAX_RUN_REPLAYS: usize = 4;
const MAX_REPLAY_STATES: usize = 512;
const HISTORY_CHECKPOINT_STRIDE: u64 = 1_024;
const MAX_HISTORY_CHECKPOINTS: usize = 32;
const MAX_SEGMENT_PROJECTS: usize = 64;
const MAX_KNOWN_PROJECTS: usize = 4_096;
const MAX_SEGMENT_RUNS: usize = 256;
const MAX_REPLAY_CHECKPOINT_BYTES: u64 = 16 * 1024 * 1024;
const REPLAY_IDLE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const MAX_ACTIVITY_ID_LEN: usize = 128;

const CONTEXT_TYPES: &[&str] = &[
    "PROVIDER.ACCOUNT.REGISTERED",
    "PROVIDER.ACCOUNT.UPDATED",
    "PROVIDER.ACCOUNT.LOGIN_COMPLETED",
    "PROVIDER.QUOTA.UPDATED",
];

const ACTIVITY_TYPES: &[&str] = &[
    // Secret requests and saves: metadata only (never a value; see `secret_target_label`).
    "SECRET.REQUEST.OPENED",
    "SECRET.REQUEST.CLOSED",
    "SECRET.STORE.COMPLETED",
    "SECRET.STORE.FAILED",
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
    "ORC.WORK.NOT_STARTED",
    "ORC.START.DISMISSED",
    "APPROVAL.REQUEST.CREATED",
    "APPROVAL.REQUEST.PENDING",
    "APPROVAL.RESPOND.COMPLETED",
    "TASK.GATE.RESOLVED",
    "THREAD.APPROVAL.RESOLVED",
    "READING_ROOM.ANSWER.RECORDED",
    "PROVIDER_RUN.TURN.STREAMED",
    "ACT.TOOL.STARTED",
    "ACT.TOOL.COMPLETED",
    "WORKSPACE.DIFF.CAPTURED",
    "CHECKPOINT.CAPTURE.SUCCEEDED",
    "PR.LINK.CHANGED",
    "PR.MERGE.SETTLED",
    "BRANCH_STACK.MERGE.PROGRESSED",
    "PROVIDER.FAILOVER.SWITCHED",
    // A quota switch records no `PROVIDER.FAILOVER.SWITCHED`: this is its one row.
    // `PROVIDER.FAILOVER.TRIGGERED` (the cause, recorded beside a switched or fell-back event)
    // and `PROVIDER.QUOTA.EXHAUSTED` (the account's state) stay out, so one switch is one row.
    "PROVIDER_FAILOVER.QUOTA.FELL_BACK",
    "PROVIDER.SWITCHBACK.COMPLETED",
    "PROVIDER.QUOTA.RECOVERED",
    "COST.TURN.RECORDED",
    "WORKFLOW.COMPLETION.CHECKED",
    "WORKFLOW.COMPLETION.OVERRIDDEN",
    "ORC.BUILTIN_TOOL.COMPLETED",
    "ORC.TRIGGER.RECEIVED",
    "ORC.TRIGGER.INTERRUPTED",
    "ORC.INTAKE.VERDICT",
    "ORC.INTAKE.UPDATED",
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
    /// `git · read · remote (git.fetch, 25)`: what the action is (B9). Ids, levels and program
    /// words only, never a path, host or URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    shape: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    scope: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cost: Option<&'static str>,
    /// Each part of a shell request: `git status: git.read (1)`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    parts: Vec<String>,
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

/// Insertion-ordered map with a fixed capacity. Keys and values are shared `Arc<str>`s so that a
/// history checkpoint clones pointers, not strings.
#[derive(Debug, Clone)]
struct BoundedMap {
    values: HashMap<Arc<str>, Arc<str>>,
    order: VecDeque<Arc<str>>,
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

    fn insert(&mut self, key: &str, value: &str) {
        if let Some(existing) = self.values.get_mut(key) {
            if &**existing != value {
                *existing = value.into();
            }
            return;
        }
        while self.values.len() >= self.cap {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.values.remove(&oldest);
        }
        let key: Arc<str> = key.into();
        self.order.push_back(key.clone());
        self.values.insert(key, value.into());
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.values.get(key).map(|value| &**value)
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

/// Ids seen in one stretch of history, or `None` once there were more than `cap` (the stretch is
/// then read for any id).
#[derive(Debug)]
struct SeenIds {
    ids: Option<HashSet<String>>,
    cap: usize,
}

impl SeenIds {
    fn new(cap: usize) -> Self {
        Self {
            ids: Some(HashSet::new()),
            cap,
        }
    }

    fn note(&mut self, id: &str) {
        let Some(ids) = &mut self.ids else {
            return;
        };
        if ids.contains(id) {
            return;
        }
        if ids.len() >= self.cap {
            self.ids = None;
        } else {
            ids.insert(id.to_owned());
        }
    }

    fn absorb(&mut self, other: SeenIds) {
        let Some(ids) = other.ids else {
            self.ids = None;
            return;
        };
        for id in ids {
            self.note(&id);
        }
    }

    fn may_contain(&self, id: &str) -> bool {
        self.ids.as_ref().is_none_or(|ids| ids.contains(id))
    }
}

/// One stretch of history: the projection context after folding `start`, and which projects and
/// runs had an item in `(start, next segment's start]`.
#[derive(Debug)]
struct HistorySegment {
    context: Arc<ProjectionContext>,
    projects: SeenIds,
    runs: SeenIds,
}

impl HistorySegment {
    fn new(context: Arc<ProjectionContext>) -> Self {
        Self {
            context,
            projects: SeenIds::new(MAX_SEGMENT_PROJECTS),
            runs: SeenIds::new(MAX_SEGMENT_RUNS),
        }
    }

    fn absorb(&mut self, other: HistorySegment) {
        self.projects.absorb(other.projects);
        self.runs.absorb(other.runs);
    }

    fn may_contain(&self, project_id: &str, run_id: Option<&str>) -> bool {
        self.projects.may_contain(project_id) && run_id.is_none_or(|run| self.runs.may_contain(run))
    }
}

/// Sparse checkpoints of the projection context, shared by every project in a store. A deep page
/// starts folding at the checkpoint just before the page instead of at seq 0, and skips stretches
/// in which its project had no items. The number of checkpoints is fixed: when it overflows, every
/// other checkpoint is merged into its predecessor and the spacing doubles.
#[derive(Debug)]
struct HistoryIndex {
    segments: BTreeMap<Seq, HistorySegment>,
    stride: u64,
    next: u64,
    /// Projects that ever had an item, up to `MAX_KNOWN_PROJECTS`.
    known: HashSet<String>,
    known_overflow: bool,
}

impl Default for HistoryIndex {
    fn default() -> Self {
        Self {
            segments: [(
                Seq::ZERO,
                HistorySegment::new(Arc::new(ProjectionContext::default())),
            )]
            .into_iter()
            .collect(),
            stride: HISTORY_CHECKPOINT_STRIDE,
            next: HISTORY_CHECKPOINT_STRIDE,
            known: HashSet::new(),
            known_overflow: false,
        }
    }
}

/// One stretch a deep page has to fold: events in `(start, end]`, starting from `context`.
#[derive(Debug, Clone)]
struct HistoryStretch {
    start: Seq,
    end: Seq,
    context: Arc<ProjectionContext>,
}

impl HistoryIndex {
    fn note_item(&mut self, project_id: &str, run_id: Option<&str>) {
        if let Some(mut last) = self.segments.last_entry() {
            let segment = last.get_mut();
            segment.projects.note(project_id);
            if let Some(run) = run_id {
                segment.runs.note(run);
            }
        }
        if !self.known.contains(project_id) {
            if self.known.len() < MAX_KNOWN_PROJECTS {
                self.known.insert(project_id.to_owned());
            } else {
                self.known_overflow = true;
            }
        }
    }

    /// Whether `project_id` may have items in committed history.
    fn may_have(&self, project_id: &str) -> bool {
        self.known.contains(project_id)
            || self.known_overflow
                && self
                    .segments
                    .values()
                    .any(|segment| segment.may_contain(project_id, None))
    }

    fn after_event(&mut self, seq: Seq, context: &ProjectionContext) {
        if seq.get() < self.next {
            return;
        }
        self.segments
            .insert(seq, HistorySegment::new(Arc::new(context.clone())));
        if self.segments.len() > MAX_HISTORY_CHECKPOINTS {
            self.thin();
            self.stride = self.stride.saturating_mul(2);
        }
        self.next = seq.get().saturating_add(self.stride);
    }

    fn thin(&mut self) {
        let keys = self.segments.keys().copied().collect::<Vec<_>>();
        let last = keys.len().saturating_sub(1);
        let mut keep = Seq::ZERO;
        for (index, key) in keys.into_iter().enumerate() {
            if index.is_multiple_of(2) || index == last {
                keep = key;
                continue;
            }
            if let Some(removed) = self.segments.remove(&key) {
                if let Some(kept) = self.segments.get_mut(&keep) {
                    kept.absorb(removed);
                }
            }
        }
    }

    /// Stretches that may hold items of `project_id` (and `run_id`, when given) strictly before
    /// `before`, newest first.
    fn stretches(
        &self,
        project_id: &str,
        run_id: Option<&str>,
        before: Option<Seq>,
        head: Seq,
    ) -> Vec<HistoryStretch> {
        let mut out = Vec::new();
        let mut end = before.map_or(head, |before| {
            Seq::new(before.get().saturating_sub(1)).unwrap_or(Seq::ZERO)
        });
        let upper = before.map_or(Bound::Unbounded, Bound::Excluded);
        for (start, segment) in self.segments.range((Bound::Unbounded, upper)).rev() {
            if segment.may_contain(project_id, run_id) && *start < end {
                out.push(HistoryStretch {
                    start: *start,
                    end,
                    context: segment.context.clone(),
                });
            }
            end = *start;
        }
        out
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
    last_used: Instant,
}

impl RunReplay {
    fn new() -> tamma_store::Result<Self> {
        Ok(Self {
            session: ReplaySession::new()?,
            states: HashMap::new(),
            order: VecDeque::new(),
            last_used: Instant::now(),
        })
    }
}

#[derive(Debug, Default)]
struct ProjectionState {
    last: Seq,
    /// The store's erase epoch this projection was read at: an erase since means items it
    /// holds may now be erased, so it is read again from the start.
    shred_epoch: u64,
    context: ProjectionContext,
    history: HistoryIndex,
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

fn require_id(raw: &str) -> Result<(), RpcError> {
    activity_id(raw).map(|_| ()).ok_or_else(|| {
        RpcError::new(
            ErrorCode::InvalidParams,
            "Activity identifiers must be 1-128 safe ASCII characters",
        )
    })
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

fn activity_id(raw: &str) -> Option<&str> {
    let valid = !raw.is_empty()
        && raw.len() <= MAX_ACTIVITY_ID_LEN
        && raw.as_bytes()[0].is_ascii_alphanumeric()
        && raw.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b':' | b'/' | b'@')
        })
        && !looks_secret_like(raw);
    valid.then_some(raw)
}

/// Per-turn usage keys for Tamma's own chat turns (`orc-turn-<message id>`): they group usage
/// for one turn and are not runs, so Activity never lists them as one.
const ORC_TURN_RUN_PREFIX: &str = "orc-turn-";

fn run_id(event: &StoredEvent, p: &Map<String, Value>) -> Option<String> {
    let real = |id: &&str| !id.starts_with(ORC_TURN_RUN_PREFIX);
    ["runId", "run_id", "workflowId", "workflow_id"]
        .iter()
        .find_map(|key| string(p, &[key]).filter(real))
        .or_else(|| {
            ["runId", "workflowId"]
                .iter()
                .find_map(|key| tag(event, &[key]).filter(real))
        })
        .and_then(activity_id)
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
        .and_then(activity_id)
        .map(str::to_owned)
        .or_else(|| run.and_then(|id| context.run_projects.get(id).map(str::to_owned)))
}

fn stage_label(stage: &str) -> String {
    let base = stage
        .rsplit_once("-r")
        .filter(|(_, suffix)| suffix.bytes().all(|b| b.is_ascii_digit()))
        .map_or(stage, |(base, _)| base);
    match base {
        "brief" => "Work brief".into(),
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
        "brief" | "plan" => "architect",
        "research" => "researcher",
        "ambiguity" | "triage" => "product_owner",
        "test_spec" | "test_plan" => "tester",
        "implement" => "developer",
        "diff_review" | "review" => "reviewer",
        "push" | "pr" | "merge" => "forge",
        _ => "agent",
    }
}

/// The canonical role an agent id names (`implementer` is `developer`, a record written
/// before D15-1 as `lead` is `product_owner`), or the id itself when it names no role.
fn canonical_agent(raw: &str) -> String {
    match tamma_providers::roles::routing_role(raw) {
        Some(role) => role.as_str().to_owned(),
        None => raw.to_owned(),
    }
}

/// What the activity feed calls an agent: its canonical role's name (any older name reads as
/// its role), Tamma for the orchestrator and Tamma's own decisions.
fn agent_label(id: &str) -> String {
    use tamma_providers::roles::CanonicalRole as R;
    if matches!(id, "jev" | "decisions") {
        return "Tamma".into();
    }
    if id == "forge" {
        return "Release agent".into();
    }
    match tamma_providers::roles::routing_role(id) {
        Some(R::Orchestrator) => "Tamma",
        Some(R::ProductOwner) => "Product owner",
        Some(R::Developer) => "Developer",
        Some(R::Devops) => "DevOps",
        Some(R::Sre) => "SRE",
        Some(R::Tester) => "Tester",
        Some(R::Architect) => "Architect",
        Some(R::Reviewer) => "Reviewer",
        Some(R::Pentester) => "Pentester",
        Some(R::TechWriter) => "Tech writer",
        Some(R::UxDesigner) => "UX designer",
        Some(R::Researcher) => "Researcher",
        Some(R::Dba) => "DBA",
        Some(R::ScrumMaster) => "Scrum master",
        Some(R::Support) => "Support",
        None => "Agent",
    }
    .into()
}

fn safe_action_label(action_id: Option<&str>) -> String {
    let raw = action_id.unwrap_or("");
    let canonical = tamma_decide::matrix::shipped_matrix()
        .canonical_action_id(raw)
        .unwrap_or(raw);
    match canonical {
        "fs.read" => "Read project file".into(),
        "fs.read.toolchain" => "Read installed toolchain files".into(),
        "fs.read.outside" => "Read file outside the project".into(),
        "fs.read.secrets" => "Read secret material".into(),
        "fs.write" => "Edit project file".into(),
        "fs.write.outside" => "Edit file outside the project".into(),
        "fs.write.agent_permissions" => "Edit agent permission files".into(),
        "shell.run" => "Run a command".into(),
        "shell.run.elevated" => "Run an administrator command".into(),
        "shell.run.unsandboxed" => "Run a command without the sandbox".into(),
        "shell.run.sandboxed" => "Run a sandboxed command".into(),
        "test.run" => "Run tests".into(),
        "git.read" => "Check repository state".into(),
        "git.write.outside" => "Change another project's repository".into(),
        "git.clone" => "Copy a repository into the project".into(),
        "git.fetch.foreign" => "Pull in another repository".into(),
        "tracker.write.outside" => "Change another project's issues".into(),
        "worktree.create" => "Create a working copy".into(),
        "git.push" | "git.push.default" => "Push changes".into(),
        "git.push.force.own" | "git.push.force.shared" => "Force-push changes".into(),
        "forge.pr.create" => "Open a pull request".into(),
        "forge.pr.merge.non_default" | "forge.pr.merge.default" | "forge.pr.merge.others" => {
            "Merge a pull request".into()
        }
        "ci.rerun" => "Run checks".into(),
        "tracker.issue.update" => "Update an issue".into(),
        "deploy.production" => "Deploy to production".into(),
        "message.send.team" | "message.send.outside" => "Send an external message".into(),
        "model.turn" => "Run an AI turn".into(),
        "secret.rotate" => "Rotate a credential".into(),
        "env.observe.read" => "Read logs, metrics or traces".into(),
        "env.shell" => "Open a server shell".into(),
        "env.debug.attach" => "Attach a debugger".into(),
        "env.db.read" => "Read a database".into(),
        "env.db.write" => "Change a database".into(),
        "env.userdata.read" => "See real user data".into(),
        "env.config.change" => "Change hosting or configuration".into(),
        "account.switch" => "Switch accounts".into(),
        "workflow.start" | "workflow.cancel" => "Control a run".into(),
        "schedule.create" | "schedule.update" | "schedule.delete" => "Control a schedule".into(),
        "governance.change" => "Change automation settings".into(),
        "mcp.unclassified" => "Run an unclassified tool".into(),
        "thread.message.cross_project" => "Message another project".into(),
        "peer.message.remote" => "Message another computer".into(),
        "doc.accept.plan" => "Accept plan".into(),
        "doc.accept.review" => "Accept the change review".into(),
        "agent.analyze" => "Analyze context".into(),
        "agent.plan" => "Plan the work".into(),
        "agent.design" => "Prepare a design".into(),
        "agent.implement" => "Implement the task".into(),
        "agent.review.code" => "Review changes".into(),
        "agent.write_docs" => "Write release notes".into(),
        id if id.starts_with("doc.accept.") || id.starts_with("document-type:") => {
            "Accept a document".into()
        }
        other => tamma_decide::decision::WorkflowFork::ALL
            .into_iter()
            .find(|f| f.action_id() == other)
            .map_or_else(|| "An action".into(), |f| f.label().into()),
    }
}

/// What a decision's action is, from the audit event's `shape`: only for an action the shipped
/// matrix lists, rebuilt from its own fields (never shown as stored text).
#[allow(clippy::type_complexity)]
fn decision_shape(
    p: &Map<String, Value>,
    level: u8,
) -> (
    Option<String>,
    Option<&'static str>,
    Option<&'static str>,
    Vec<String>,
) {
    let matrix = tamma_decide::matrix::shipped_matrix();
    let Some(action) = string(p, &["actionId"]).and_then(|id| matrix.action_by_id(id)) else {
        return (None, None, None, Vec::new());
    };
    let Some(shape) = p
        .get("shape")
        .cloned()
        .and_then(|v| serde_json::from_value::<ActionShape>(v).ok())
    else {
        return (None, None, None, Vec::new());
    };
    let word = |w: &str| {
        (!w.is_empty() && w.len() <= 40 && w.bytes().all(|b| b.is_ascii_graphic()))
            .then(|| w.to_owned())
    };
    let parts = shape
        .parts
        .iter()
        .take(16)
        .filter_map(|part| {
            let known = matrix.action_by_id(&part.action_id)?;
            let program = word(&part.command)?;
            let sub = part.subcommand.as_deref().and_then(word);
            let name = sub.map_or(program.clone(), |s| format!("{program} {s}"));
            Some(format!("{name}: {} ({})", known.id, part.level))
        })
        .collect();
    let canonical = ActionShape {
        app: action.app.clone(),
        verb: action.verb.clone(),
        where_: action.where_.clone(),
        scope: action.traits.scope,
        cost: action.traits.cost,
        parts: Vec::new(),
    };
    (
        Some(canonical.display(&action.id, level)),
        Some(canonical.scope.as_str()),
        Some(canonical.cost.as_str()),
        parts,
    )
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
        other => match tamma_decide::decision::fork_choice_label(other) {
            "Option" => "Chosen option",
            label => label,
        },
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
        Some(ReasonCode::OutsideProject) => {
            "this changes another project; that project's own thread does it instead".into()
        }
        Some(ReasonCode::RunNotFinished) => {
            "a run that is not finished still uses this working copy".into()
        }
        Some(ReasonCode::BudgetRule) => "your monthly Juice budget answered this".into(),
        Some(ReasonCode::ActionMissing) => {
            "Tamma does not know this command yet (ACTION.MISSING), so it asks you".into()
        }
        Some(ReasonCode::RememberedDecision) => {
            "answered from a decision you remembered for this project".into()
        }
        Some(ReasonCode::OrchestratorAllowed) => {
            "Tamma allowed it for the agent because it fits the step".into()
        }
        Some(ReasonCode::OrchestratorRefused) => {
            "Tamma refused it for the agent because it does not fit the step".into()
        }
        Some(ReasonCode::LlmJudgedAllowed) => {
            "Tamma's rules allowed it for the agent once its model named what the command does"
                .into()
        }
        Some(ReasonCode::ForkRule) => "the run took the step its normal rule takes".into(),
        None => "the reason was not recorded.".into(),
    }
}

/// Words that mark a value as a credential wherever they appear.
const SECRET_WORDS: &[&str] = &[
    "secret",
    "credential",
    "password",
    "token",
    "api_key",
    "apikey",
    "bearer ",
];

/// Vendor token prefixes. They are distinctive, so they count wherever they appear, including
/// inside a URL or joined to other text.
const VENDOR_TOKEN_PREFIXES: &[&str] = &[
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "xoxb-",
    "xoxp-",
    "xoxa-",
    "xoxs-",
];

/// Ambiguous key prefixes. They only count at the start of a word and with a key-length tail, so
/// ids such as `task-<hex>` or issue keys such as `SK-12` are not mistaken for keys.
const AMBIGUOUS_KEY_PREFIXES: &[&str] = &["sk_", "sk-"];
const MIN_SECRET_TAIL: usize = 8;

/// Whether `at` starts a word: the start of the text, after a non-alphanumeric byte, or after a
/// URL-encoded byte such as `%3A`.
fn at_word_start(bytes: &[u8], at: usize) -> bool {
    let Some(previous) = at.checked_sub(1).map(|i| bytes[i]) else {
        return true;
    };
    !previous.is_ascii_alphanumeric()
        || at >= 3
            && bytes[at - 3] == b'%'
            && bytes[at - 2].is_ascii_hexdigit()
            && bytes[at - 1].is_ascii_hexdigit()
}

fn looks_secret_like(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    if SECRET_WORDS
        .iter()
        .chain(VENDOR_TOKEN_PREFIXES)
        .any(|marker| lower.contains(marker))
    {
        return true;
    }
    let bytes = lower.as_bytes();
    AMBIGUOUS_KEY_PREFIXES.iter().any(|prefix| {
        lower.match_indices(prefix).any(|(at, _)| {
            // Word start first (cheap); the key rule's scan is capped, so this stays linear.
            // ASCII lowercasing keeps byte offsets, and the shared rule needs the original case.
            at_word_start(bytes, at)
                && tamma_core::redact::sk_key_tail(&raw[at + prefix.len()..]) >= MIN_SECRET_TAIL
        })
    })
}

/// Plain name of where a secret was saved. Only these fixed words reach Activity; the secret
/// name, label and reason are never copied (they may describe the secret).
fn secret_target_label(raw: Option<&str>) -> &'static str {
    match raw {
        Some("github_secret") => "a GitHub secret",
        Some("github_env_secret") => "a GitHub environment secret",
        Some("cloudflare_secret") => "a Cloudflare Worker secret",
        Some("keychain") => "this computer's keychain",
        Some("file") => "a git-ignored project file",
        _ => "its destination",
    }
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
    id.and_then(activity_id)
        .and_then(|id| context.account_labels.get(id))
        .map(str::to_owned)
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
    )
    .and_then(activity_id) else {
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
        context.account_labels.insert(id, &label);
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
/// The issue an intake event is about, as its short reference (`#12`, `acme/app#12`,
/// `ENG-12`). Anything that does not look like a reference is not shown.
fn issue_label(p: &Map<String, Value>) -> String {
    string(p, &["issue"])
        .filter(|r| {
            !r.is_empty()
                && !looks_secret_like(r)
                && r.len() <= 80
                && r.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "#-_./".contains(c))
        })
        .map_or_else(|| "an issue".to_owned(), |r| format!("issue {r}"))
}

/// What one of Tamma's built-in tools did, as "<who> <did what>".
fn builtin_tool_activity(tool: &str) -> Option<&'static str> {
    Some(match tool {
        "issue.read" => "read an issue",
        "issue.update" => "updated an issue",
        "issue.create" => "created an issue",
        "issue.find" => "looked for issues to work on",
        "watch.file" => "started watching project files",
        "watch.alert" => "started watching issues or alerts",
        "wake.schedule" => "scheduled a wake-up",
        "watch.list" => "checked the watchers",
        "watch.cancel" => "cancelled a watcher",
        _ => return None,
    })
}

fn item(
    event: &StoredEvent,
    project_id: String,
    run: Option<String>,
    agent: Option<String>,
    category: ActivityCategory,
    title: impl Into<String>,
    detail: Option<String>,
) -> ActivityItem {
    let agent = agent.and_then(|id| {
        activity_id(&id)?;
        Some(canonical_agent(&id))
    });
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

/// What `tool_names` holds for a call whose row `ACT.TOOL.COMPLETED` already made: no tool kind
/// matches it, so the older STREAMED `tool_call_completed` of the same call makes none.
const TOOL_ROW_MADE: &str = "";

fn tool_kind(name: &str) -> Option<(&'static str, &'static str)> {
    match name.to_ascii_lowercase().as_str() {
        "edit" | "write" | "multiedit" | "notebookedit" | "file_write" => {
            Some(("Edited project files", "Edit failed"))
        }
        "bash" | "shell" | "shell_execute" => Some(("Ran a command", "Command failed")),
        _ => None,
    }
}

/// What a tool call is remembered by: its turn and its call id (a harness's call ids are unique
/// only within its session), or the call id alone for an event without a turn. `None` when
/// either isn't a safe id. Each is checked on its own: the key is never shown, so a call id
/// as long as any id may be is still remembered with its turn.
fn call_key(p: &Map<String, Value>, call: &str) -> Option<String> {
    let call = activity_id(call)?;
    Some(match string(p, &["turnId"]) {
        Some(turn) => format!("{}/{call}", activity_id(turn)?),
        None => call.to_owned(),
    })
}

/// The row for a finished call of a tool that changes files or runs commands.
fn tool_row(
    event: &StoredEvent,
    project: String,
    run: Option<String>,
    agent: Option<String>,
    name: &str,
    failed: bool,
) -> Option<ActivityItem> {
    let (success, failure) = tool_kind(name)?;
    Some(if failed {
        item(
            event,
            project,
            run,
            agent,
            ActivityCategory::Error,
            failure,
            None,
        )
    } else {
        item(
            event,
            project,
            run,
            agent,
            ActivityCategory::Change,
            success,
            None,
        )
    })
}

fn project_event(context: &mut ProjectionContext, event: &StoredEvent) -> Option<ActivityItem> {
    // An erased event (its project's or person's data was erased) shows nothing.
    if tamma_store::shred::is_erased(&event.payload) {
        return None;
    }
    let p = event.payload.as_object()?;
    let ty = event.event_type.as_str();
    remember_account_label(context, p);
    let run = run_id(event, p);
    if let (Some(run), Some(project)) = (
        run.as_deref(),
        string(p, &["projectId", "project_id"])
            .or_else(|| tag(event, &["projectId"]))
            .and_then(activity_id),
    ) {
        context.run_projects.insert(run, project);
    }
    let project = project_id(event, p, context, run.as_deref())?;
    let stage = string(p, &["stage_id", "stageId"]);
    if let (Some(run), Some(stage)) = (run.as_deref(), stage) {
        context.run_agents.insert(run, agent_id_for_stage(stage));
    }
    let payload_agent = string(p, &["role", "agent"])
        .and_then(activity_id)
        .map(str::to_owned)
        .or_else(|| {
            run.as_ref()
                .and_then(|id| context.run_agents.get(id).map(str::to_owned))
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
        "WORKFLOW.RUN.WAITING" if p.get("gate").and_then(Value::as_str) == Some("limits") => item(
            event,
            project,
            run,
            payload_agent,
            ActivityCategory::Account,
            "Run is waiting for an account",
            string(p, &["message"])
                .map(|m| tamma_core::redact::sanitize(m, 300))
                .or(stage_detail),
        ),
        // Waiting on its own coding run is not waiting on the person: it is coding.
        "WORKFLOW.RUN.WAITING" if p.get("waiting_on").and_then(Value::as_str) == Some("coding") => {
            // A fixed label for the step (never the payload's own text).
            let step = p
                .get("coding")
                .and_then(|c| Some((c.get("kind")?.as_str()?, c.get("step")?.as_str()?)))
                .map(|(kind, step)| {
                    tamma_workflows::devruns::Kind::parse(kind)
                        .unwrap_or(tamma_workflows::devruns::Kind::Coding)
                        .stage_label(step, false)
                });
            let detail = match (stage_detail, step) {
                (Some(stage), Some(step)) => Some(format!("{stage} · {step}")),
                (stage, step) => stage.or(step.map(str::to_owned)),
            };
            item(
                event,
                project,
                run,
                payload_agent,
                ActivityCategory::Run,
                "Run is coding",
                detail,
            )
        }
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
            } else if p.get("resumed_by").and_then(Value::as_str) == Some("limits") {
                "Run resumed: an account is available again"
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
            // An Orchestrator entry answers only the Orchestrator's asks: not "you".
            let remembered_by = p.get("remembered").and_then(|r| r.get("source"));
            let reason = if remembered_by.and_then(Value::as_str) == Some("orchestrator") {
                "answered from a decision Tamma remembered for this project".to_owned()
            } else {
                reason
            };
            let (shape, scope, cost, parts) = decision_shape(p, level);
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
                    .and_then(activity_id)
                    .map(str::to_owned)
                    .unwrap_or_else(|| event.event_id.to_string()),
                action,
                action_level: level,
                automation_level: dial,
                choice,
                reason,
                answered_by,
                outcome,
                shape,
                scope,
                cost,
                parts,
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
        // Tamma meant to start work, and none started or waits on the person.
        "ORC.WORK.NOT_STARTED" => item(
            event,
            project,
            run,
            Some("orchestrator".into()),
            ActivityCategory::Error,
            "The work has not started",
            match string(p, &["code"]) {
                Some("refused") => Some("The start was refused for what it asked".to_owned()),
                Some("failed") => Some("The start failed".to_owned()),
                Some("denied") => Some("The start was not allowed to run".to_owned()),
                Some("not_called") => Some("No start was sent".to_owned()),
                _ => None,
            },
        ),
        "ORC.START.DISMISSED" => item(
            event,
            project,
            run,
            Some("orchestrator".into()),
            ActivityCategory::Decision,
            "You dismissed work waiting to start",
            None,
        ),
        "APPROVAL.RESPOND.COMPLETED"
        | "TASK.GATE.RESOLVED"
        | "THREAD.APPROVAL.RESOLVED"
        | "READING_ROOM.ANSWER.RECORDED" => {
            let answer = string(
                p,
                &["choice", "decision", "response", "optionId", "option_id"],
            )
            .or_else(|| match ty {
                "APPROVAL.RESPOND.COMPLETED" => string(p, &["status"]),
                _ => None,
            });
            let choice = choice_label(answer);
            // A recorded id that is not a safe identifier becomes this event's own id.
            let decision_id = string(p, &["approvalId", "approval_id", "task_id", "decisionId"])
                .map(|raw| {
                    activity_id(raw).map_or_else(|| event.event_id.to_string(), str::to_owned)
                });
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
                shape: None,
                scope: None,
                cost: None,
                parts: Vec::new(),
            });
            approval
        }
        // A tool call's row. Turns record `ACT.TOOL.*`; threads from before them have only the
        // STREAMED `tool_call_*` chunks below, and threads in between have both, ACT first.
        "ACT.TOOL.STARTED" => {
            let call = call_key(p, string(p, &["toolCallId"])?)?;
            let name = string(p, &["toolName"])?;
            tool_kind(name)?;
            context.tool_names.insert(&call, name);
            return None;
        }
        "ACT.TOOL.COMPLETED" => {
            let call = call_key(p, string(p, &["toolCallId"])?)?;
            let name = context.tool_names.get(&call)?.to_owned();
            context.tool_names.insert(&call, TOOL_ROW_MADE);
            let failed = match string(p, &["status"])? {
                "ok" => false,
                "error" | "denied" => true,
                // Cut off: the call never finished, so it made no change and no row.
                _ => return None,
            };
            tool_row(event, project, run, payload_agent, &name, failed)?
        }
        "PROVIDER_RUN.TURN.STREAMED" => {
            let nested = p.get("event")?.as_object()?;
            match nested.get("type").and_then(Value::as_str)? {
                "tool_call_started" => {
                    let call = call_key(p, string(nested, &["call_id"])?)?;
                    let name = string(nested, &["name"])?;
                    tool_kind(name)?;
                    context.tool_names.insert(&call, name);
                    return None;
                }
                "tool_call_completed" => {
                    let call = call_key(p, string(nested, &["call_id"])?)?;
                    let name = context.tool_names.get(&call)?.to_owned();
                    let failed = nested.get("is_error").and_then(Value::as_bool) == Some(true);
                    tool_row(event, project, run, payload_agent, &name, failed)?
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
            let checkpoint = string(p, &["checkpoint_id", "checkpointId"])
                .and_then(activity_id)?
                .to_owned();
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
        "PROVIDER_FAILOVER.QUOTA.FELL_BACK" => {
            let from = string(p, &["fromAccountId"])?;
            let to = string(p, &["toAccountId"])?;
            // Another model of the same account (a per-model limit) is not an account switch.
            if from.eq_ignore_ascii_case(to) {
                return None;
            }
            let from_label = account_label(context, Some(from), "Previous account");
            let to_label = account_label(context, Some(to), "New account");
            let why = match string(p, &["fromReason"]) {
                Some("nearly_used_up") => "was nearly used up",
                _ => "ran out of usage",
            };
            item(
                event,
                project,
                run,
                Some("orchestrator".into()),
                ActivityCategory::Account,
                if p.get("mode").and_then(Value::as_str) == Some("accepted") {
                    "You switched accounts"
                } else {
                    "Tamma switched accounts"
                },
                Some(format!(
                    "From {from_label} to {to_label}: {from_label} {why}"
                )),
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
                Some(record.effective_role()),
                ActivityCategory::Usage,
                "Turn usage",
                Some(detail),
            )
        }
        "SECRET.REQUEST.OPENED" => item(
            event,
            project,
            run,
            payload_agent,
            ActivityCategory::Approval,
            "Asked you for a secret in a private card",
            None,
        ),
        "SECRET.REQUEST.CLOSED" => {
            let title = match string(p, &["status"]) {
                Some("saved") => "You answered a secret request",
                Some("declined") => "You declined a secret request",
                Some("timed_out") => "A secret request timed out",
                _ => "A secret request was closed",
            };
            item(
                event,
                project,
                run,
                payload_agent,
                ActivityCategory::Approval,
                title,
                None,
            )
        }
        "SECRET.STORE.COMPLETED" | "SECRET.STORE.FAILED" => {
            let target = secret_target_label(string(p, &["target"]));
            let (category, title) = if ty == "SECRET.STORE.COMPLETED" {
                (
                    ActivityCategory::Change,
                    format!("Saved a secret to {target}"),
                )
            } else {
                (
                    ActivityCategory::Error,
                    format!("Couldn't save a secret to {target}"),
                )
            };
            item(
                event,
                project,
                run,
                payload_agent,
                category,
                title,
                Some("You approved it".into()),
            )
        }
        "WORKFLOW.COMPLETION.CHECKED" => {
            let verdict = p.get("verdict").and_then(Value::as_str);
            let outside_checks: Vec<String> = p
                .get("cannot_check_here")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|entry| {
                    let text = entry["text"].as_str()?.trim();
                    if text.is_empty() {
                        return None;
                    }
                    let dep = entry["dependency"].as_str().unwrap_or_default().trim();
                    let reason = entry["reason"].as_str().unwrap_or_default().trim();
                    if !dep.is_empty() && !reason.is_empty() {
                        Some(format!("{text} ({dep}: {reason})"))
                    } else if !reason.is_empty() {
                        Some(format!("{text} ({reason})"))
                    } else {
                        Some(text.to_owned())
                    }
                })
                .collect();
            let done_with_outside = verdict == Some("done_with_outside_checks")
                || (verdict == Some("all_done") && !outside_checks.is_empty());
            let plain_all_done = verdict == Some("all_done") && outside_checks.is_empty();
            let checks = p
                .get("checks")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            let title = if plain_all_done {
                "Done — everything you asked for is finished"
            } else if done_with_outside {
                "Done — outside checks remain"
            } else if verdict == Some("ready_to_merge") {
                "Ready to merge — your work is on its branch"
            } else {
                "Completion checked — some work remains"
            };
            let detail = if done_with_outside && !outside_checks.is_empty() {
                format!(
                    "{checks} completion checks recorded · Can't be checked here: {}",
                    outside_checks.join("; ")
                )
            } else {
                format!("{checks} completion checks recorded")
            };
            let mut completion = item(
                event,
                project,
                run,
                Some("orchestrator".into()),
                ActivityCategory::Completion,
                title,
                Some(detail),
            );
            completion.done_stamp = plain_all_done;
            completion.tamma_decided = true;
            completion
        }
        "WORKFLOW.COMPLETION.OVERRIDDEN" => {
            let checks: Vec<&str> = p
                .get("overridden_checks")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let detail = if checks.is_empty() {
                None
            } else {
                Some(format!("Overrode: {}", checks.join(", ")))
            };
            item(
                event,
                project,
                run,
                None,
                ActivityCategory::Completion,
                "You accepted the run as is",
                detail,
            )
        }
        // Tamma's own built-in tool calls already show as `ORC.TOOL.*`; this adds the calls
        // agents and the person make. Only the tool's name and who called it are shown.
        "ORC.BUILTIN_TOOL.COMPLETED" => {
            let did = builtin_tool_activity(string(p, &["tool"])?)?;
            let (agent, who) = match string(p, &["caller"])? {
                "agent" => (None, "An agent"),
                "person" => (None, "You"),
                _ => return None,
            };
            item(
                event,
                project,
                run,
                agent,
                ActivityCategory::Change,
                format!("{who} {did}"),
                None,
            )
        }
        "ORC.TRIGGER.RECEIVED" => item(
            event,
            project,
            run,
            Some("orchestrator".into()),
            ActivityCategory::Message,
            match string(p, &["kind"]) {
                Some("wake") => "Scheduled wake-up",
                Some("file") => "Watched files changed",
                Some("alert") => "Watched issues or alerts changed",
                Some("run.failed") => "A run stopped, so Tamma is looking at what to do next",
                _ => "Tamma woke up",
            },
            (p.get("late").and_then(Value::as_bool) == Some(true))
                .then(|| "Ran late: Tamma was offline at the scheduled time".to_owned()),
        ),
        "ORC.TRIGGER.INTERRUPTED" => item(
            event,
            project,
            run,
            Some("orchestrator".into()),
            ActivityCategory::Error,
            "A wake-up was interrupted by a restart and was not repeated",
            None,
        ),
        "ORC.INTAKE.VERDICT" => {
            let issue = issue_label(p);
            let verdict = match string(p, &["verdict"]) {
                Some("fully_automatic") => "Fully automatic",
                Some("automatic_with_pauses") => "Automatic with pauses",
                Some("needs_you_first") => "Needs you first",
                _ => return None,
            };
            let mut verdict_item = item(
                event,
                project,
                run,
                Some("orchestrator".into()),
                ActivityCategory::Decision,
                format!("Tamma looked at {issue}"),
                Some(verdict.into()),
            );
            verdict_item.tamma_decided = true;
            verdict_item
        }
        "ORC.INTAKE.UPDATED" => {
            let issue = issue_label(p);
            let (category, title) = match string(p, &["state"]) {
                Some("running") => (
                    ActivityCategory::Run,
                    format!("Work on {issue} is under way"),
                ),
                Some("awaiting_check") => (
                    ActivityCategory::Completion,
                    format!("Work on {issue} is finished; the completion check comes next"),
                ),
                Some("needs_you") => (
                    ActivityCategory::Approval,
                    format!("Work on {issue} needs your OK"),
                ),
                Some("done") | Some("closing") => (
                    ActivityCategory::Completion,
                    format!("The completion check says {issue} is done"),
                ),
                Some("not_done") => (
                    ActivityCategory::Completion,
                    format!("The completion check found work left on {issue}"),
                ),
                Some("closed") => (ActivityCategory::Change, format!("Tamma closed {issue}")),
                Some("failed") => (
                    ActivityCategory::Error,
                    format!("Work on {issue} could not start"),
                ),
                Some("stopped") => (ActivityCategory::Run, format!("Work on {issue} stopped")),
                Some("queued") => (
                    ActivityCategory::Run,
                    format!("Work on {issue} will start when earlier work finishes"),
                ),
                _ => (ActivityCategory::Run, format!("Work on {issue} moved on")),
            };
            item(
                event,
                project,
                run,
                Some("orchestrator".into()),
                category,
                title,
                None,
            )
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

/// A project that is not in the retained cache but has committed history to page through.
fn had_items(state: &ProjectionState, project_id: &str) -> bool {
    state.evicted_projects.iter().any(|id| id == project_id) || state.history.may_have(project_id)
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
    let seq = item.seq;
    let run_id = item.run_id.clone();
    project.items.insert(seq, item);
    while project.items.len() > MAX_ITEMS_PER_PROJECT {
        project.items.pop_first();
        project.evicted = true;
    }
    state.history.note_item(&project_id, run_id.as_deref());
}

/// How many times a read starts over because an erase landed while it was reading.
const MAX_SHRED_RETRIES: usize = 8;

fn refresh(store: &Store, state: &mut ProjectionState) -> Result<(), RpcError> {
    for _ in 0..MAX_SHRED_RETRIES {
        if refresh_once(store, state)? {
            return Ok(());
        }
    }
    // Erases kept landing mid-read: hold nothing that may predate one.
    *state = ProjectionState::default();
    Err(RpcError::new(
        ErrorCode::Overloaded,
        "activity is being erased; try again in a moment",
    ))
}

/// Reads new events into the projection. `false` when an erase ran while reading: some pages
/// were read before it, and the next call (seeing the new epoch) starts over from the start.
fn refresh_once(store: &Store, state: &mut ProjectionState) -> Result<bool, RpcError> {
    expire_idle_replays(state);
    let shred_epoch = store.shred_epoch();
    let head = store.head().map_err(internal)?;
    if state.last > head || state.shred_epoch != shred_epoch {
        *state = ProjectionState {
            shred_epoch,
            ..ProjectionState::default()
        };
    }
    if state.last == head {
        return Ok(true);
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
            state.history.after_event(event.seq, &state.context);
        }
        let next = page.next_after_seq.max(state.last);
        state.last = next;
        if !page.has_more || next >= head || page.events.is_empty() && next >= page.head {
            break;
        }
    }
    state.last = head;
    Ok(store.shred_epoch() == shred_epoch)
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

#[derive(Debug, Clone, Deserialize)]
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

impl Filters {
    fn validate(&self) -> Result<(), RpcError> {
        require_id(&self.project_id)?;
        if let Some(run) = &self.run_id {
            require_id(run)?;
        }
        if let Some(agent) = &self.agent {
            require_id(agent)?;
        }
        Ok(())
    }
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

impl ReplayParams {
    fn validate(&self) -> Result<(), RpcError> {
        require_id(&self.project_id)?;
        require_id(&self.run_id)
    }
}

#[derive(Debug, Deserialize)]
struct ReplayStateParams {
    project_id: String,
    run_id: String,
    seq: Seq,
}

impl ReplayStateParams {
    fn validate(&self) -> Result<(), RpcError> {
        require_id(&self.project_id)?;
        require_id(&self.run_id)
    }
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
            .is_some_and(|id| item.agent_id.as_deref() != Some(canonical_agent(id).as_str()))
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

/// A deep page, prepared under the projection lock and read from the store after the lock is
/// released.
#[derive(Debug, Clone)]
struct DeepList {
    filters: Filters,
    before: Option<Seq>,
    take: usize,
    stretches: Vec<HistoryStretch>,
}

#[derive(Debug)]
struct DeepPage {
    items: Vec<ActivityItem>,
    scanned: u64,
}

#[derive(Debug)]
struct ListBuild {
    items: Vec<ActivityItem>,
    has_more: bool,
    limit: usize,
    head: Seq,
    facets: Value,
    deep: Option<DeepList>,
}

fn list_result(mut build: ListBuild) -> Value {
    build.items.truncate(build.limit);
    let next_before_seq = build
        .has_more
        .then(|| build.items.last().map(|item| item.seq))
        .flatten();
    json!({
        "items": build.items,
        "has_more": build.has_more,
        "next_before_seq": next_before_seq,
        "head": build.head,
        "facets": build.facets,
    })
}

/// Folds `stretch` from its checkpoint, handing each projected item to `visit` in seq order
/// until `visit` breaks.
fn fold_stretch(
    store: &Store,
    stretch: &HistoryStretch,
    types: &[EventType],
    scanned: &mut u64,
    mut visit: impl FnMut(ActivityItem) -> ControlFlow<()>,
) -> Result<(), RpcError> {
    let mut context = ProjectionContext::clone(&stretch.context);
    let mut after = stretch.start;
    while after < stretch.end {
        let mut query = EventQuery::after(after);
        query.filter = EventFilter {
            types: types.to_vec(),
            tags: Vec::new(),
        };
        query.through_seq = Some(stretch.end);
        let page = store.read_page(&query).map_err(internal)?;
        *scanned = scanned.saturating_add(page.events.len() as u64);
        for event in &page.events {
            if let Some(item) = project_event(&mut context, event) {
                if visit(item).is_break() {
                    return Ok(());
                }
            }
        }
        let next = page.next_after_seq.max(after);
        if !page.has_more || next <= after {
            break;
        }
        after = next;
    }
    Ok(())
}

/// Reads up to `take` items older than the retained tail, newest first. Runs without the
/// projection lock: it only reads committed history at or below `before`.
fn older_from_store(store: &Store, deep: &DeepList) -> Result<DeepPage, RpcError> {
    #[cfg(test)]
    tests::pause_deep_read();
    let types = event_types();
    let mut items = Vec::with_capacity(deep.take.min(MAX_PAGE + 1));
    let mut scanned = 0u64;
    for stretch in &deep.stretches {
        let needed = deep.take - items.len();
        let mut rows = VecDeque::with_capacity(needed.min(MAX_PAGE + 1));
        fold_stretch(store, stretch, &types, &mut scanned, |item| {
            if deep.before.is_none_or(|before| item.seq < before) && matches(&item, &deep.filters) {
                if rows.len() == needed {
                    rows.pop_front();
                }
                rows.push_back(item);
            }
            ControlFlow::Continue(())
        })?;
        items.extend(rows.into_iter().rev());
        if items.len() >= deep.take {
            break;
        }
    }
    items.truncate(deep.take);
    Ok(DeepPage { items, scanned })
}

fn prepare_list(state: &mut ProjectionState, p: ListParams) -> ListBuild {
    let limit = p.limit.unwrap_or(DEFAULT_PAGE).clamp(1, MAX_PAGE);
    let project_id = p.filters.project_id.clone();
    let mut build = ListBuild {
        items: Vec::new(),
        has_more: false,
        limit,
        head: state.last,
        facets: facets(state, &project_id),
        deep: None,
    };
    if !state.projects.contains_key(&project_id) {
        if !had_items(state, &project_id) {
            return build;
        }
        let stretches = state.history.stretches(
            &project_id,
            p.filters.run_id.as_deref(),
            p.before_seq,
            state.last,
        );
        build.deep = Some(DeepList {
            filters: p.filters,
            before: p.before_seq,
            take: limit + 1,
            stretches,
        });
        return build;
    }
    touch_project(state, &project_id);
    let Some(project) = state.projects.get(&project_id) else {
        return build;
    };
    let upper = p.before_seq.map_or(Bound::Unbounded, Bound::Excluded);
    build.items = project
        .items
        .range((Bound::Unbounded, upper))
        .rev()
        .filter(|(_, item)| matches(item, &p.filters))
        .take(limit + 1)
        .map(|(_, item)| item.clone())
        .collect::<Vec<_>>();
    build.has_more = build.items.len() > limit;
    if project.evicted && build.items.len() <= limit {
        let oldest = project.items.first_key_value().map(|(seq, _)| *seq);
        let before = match (p.before_seq, oldest) {
            (Some(before), Some(oldest)) => Some(before.min(oldest)),
            (Some(before), None) => Some(before),
            (None, oldest) => oldest,
        };
        let needed = limit + 1 - build.items.len();
        let stretches =
            state
                .history
                .stretches(&project_id, p.filters.run_id.as_deref(), before, state.last);
        build.deep = Some(DeepList {
            filters: p.filters,
            before,
            take: needed,
            stretches,
        });
    }
    build
}

fn resolve_list(store: &Store, mut build: ListBuild) -> Result<Value, RpcError> {
    if let Some(deep) = build.deep.take() {
        let older = older_from_store(store, &deep)?;
        tracing::debug!(
            scanned = older.scanned,
            stretches = deep.stretches.len(),
            "activity deep page"
        );
        #[cfg(test)]
        tests::note_deep_scan(older.scanned);
        build.items.extend(older.items);
        build.has_more = build.items.len() > build.limit;
    }
    Ok(list_result(build))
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

/// A run replay, prepared under the projection lock. `Store` is folded after the lock is released.
#[derive(Debug)]
enum ReplayPlan {
    Ready(Value),
    Store {
        filters: Filters,
        through: Option<Seq>,
        stretches: Vec<HistoryStretch>,
    },
}

fn replay_filters(p: &ReplayParams) -> Filters {
    Filters {
        project_id: p.project_id.clone(),
        run_id: Some(p.run_id.clone()),
        agent: None,
        kind: FilterKind::All,
        only_tamma: false,
    }
}

fn replay_from_store(state: &ProjectionState, p: &ReplayParams) -> ReplayPlan {
    let before = p
        .through_seq
        .and_then(|through| Seq::new(through.get().saturating_add(1)).ok());
    let mut stretches = state
        .history
        .stretches(&p.project_id, Some(&p.run_id), before, state.last);
    stretches.reverse();
    ReplayPlan::Store {
        filters: replay_filters(p),
        through: p.through_seq,
        stretches,
    }
}

fn prepare_replay(state: &ProjectionState, p: &ReplayParams) -> ReplayPlan {
    let empty = || ReplayPlan::Ready(json!({"steps": [], "truncated": false}));
    let Some(project) = state.projects.get(&p.project_id) else {
        if had_items(state, &p.project_id) {
            return replay_from_store(state, p);
        }
        return empty();
    };
    let filters = replay_filters(p);
    let upper = p.through_seq.map_or(Bound::Unbounded, Bound::Included);
    let steps = project
        .items
        .range((Bound::Unbounded, upper))
        .filter(|(_, item)| matches(item, &filters))
        .take(MAX_REPLAY_STEPS + 1)
        .map(|(_, item)| item.clone())
        .collect::<Vec<_>>();
    if project.evicted && steps.len() <= MAX_REPLAY_STEPS {
        return replay_from_store(state, p);
    }
    let truncated = steps.len() > MAX_REPLAY_STEPS;
    ReplayPlan::Ready(json!({
        "steps": steps.into_iter().take(MAX_REPLAY_STEPS).collect::<Vec<_>>(),
        "truncated": truncated,
    }))
}

/// Folds the run's history oldest first from the checkpoints, without the projection lock.
fn resolve_replay(store: &Store, plan: ReplayPlan) -> Result<Value, RpcError> {
    let (filters, through, stretches) = match plan {
        ReplayPlan::Ready(value) => return Ok(value),
        ReplayPlan::Store {
            filters,
            through,
            stretches,
        } => (filters, through, stretches),
    };
    #[cfg(test)]
    tests::pause_deep_read();
    let types = event_types();
    let mut steps = Vec::with_capacity(MAX_REPLAY_STEPS + 1);
    let mut scanned = 0u64;
    for stretch in &stretches {
        fold_stretch(store, stretch, &types, &mut scanned, |item| {
            if through.is_some_and(|through| item.seq > through) || !matches(&item, &filters) {
                return ControlFlow::Continue(());
            }
            steps.push(item);
            if steps.len() > MAX_REPLAY_STEPS {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })?;
        if steps.len() > MAX_REPLAY_STEPS {
            break;
        }
    }
    #[cfg(test)]
    tests::note_deep_scan(scanned);
    let truncated = steps.len() > MAX_REPLAY_STEPS;
    steps.truncate(MAX_REPLAY_STEPS);
    Ok(json!({"steps": steps, "truncated": truncated}))
}

fn expire_idle_replays(state: &mut ProjectionState) {
    let now = Instant::now();
    state
        .replays
        .retain(|_, replay| now.saturating_duration_since(replay.last_used) < REPLAY_IDLE_TIMEOUT);
    let replays = &state.replays;
    state.replay_order.retain(|key| replays.contains_key(key));
}

fn replay_checkpoint_bytes(state: &ProjectionState) -> Result<u64, RpcError> {
    state.replays.values().try_fold(0u64, |total, replay| {
        Ok(total.saturating_add(replay.session.checkpoint_memory_bytes().map_err(internal)?))
    })
}

fn enforce_replay_memory_with_limit(
    state: &mut ProjectionState,
    limit: u64,
) -> Result<(), RpcError> {
    while replay_checkpoint_bytes(state)? > limit {
        let victim = state
            .replays
            .iter()
            .filter(|(_, replay)| replay.session.checkpoint_count() > 0)
            .min_by_key(|(_, replay)| replay.last_used)
            .map(|(key, _)| key.clone());
        let Some(victim) = victim else {
            break;
        };
        let evicted = state
            .replays
            .get_mut(&victim)
            .is_some_and(|replay| replay.session.evict_checkpoint());
        if !evicted {
            break;
        }
    }
    Ok(())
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
    let (seq, run) = {
        let Some(replay) = state.replays.get_mut(&key) else {
            return Err(RpcError::new(
                ErrorCode::Internal,
                "replay cache unavailable",
            ));
        };
        replay.last_used = Instant::now();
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
        (seq, run)
    };
    enforce_replay_memory_with_limit(state, MAX_REPLAY_CHECKPOINT_BYTES)?;
    Ok(json!({"seq": seq, "run": run}))
}

/// Runs `f` on the refreshed projection while holding its lock. Callers validate their params
/// before, and do store reads for deep history after.
fn with_state<T>(
    store: &Store,
    f: impl FnOnce(&mut ProjectionState) -> Result<T, RpcError>,
) -> Result<T, RpcError> {
    let projection = projection_for(store);
    let mut state = projection.state.lock().unwrap_or_else(|p| p.into_inner());
    refresh(store, &mut state)?;
    f(&mut state)
}

fn call(store: &Store, method: &str, raw: Option<Value>) -> Result<Value, RpcError> {
    match method {
        "activity.list" => {
            let p: ListParams = params(raw)?;
            p.filters.validate()?;
            let build = with_state(store, |state| Ok(prepare_list(state, p)))?;
            resolve_list(store, build)
        }
        "activity.updates" => {
            let p: UpdatesParams = params(raw)?;
            p.filters.validate()?;
            with_state(store, |state| Ok(updates(state, p)))
        }
        "activity.replay" => {
            let p: ReplayParams = params(raw)?;
            p.validate()?;
            let plan = with_state(store, |state| Ok(prepare_replay(state, &p)))?;
            resolve_replay(store, plan)
        }
        "activity.replay_state" => {
            let p: ReplayStateParams = params(raw)?;
            p.validate()?;
            with_state(store, |state| replay_state(store, state, p))
        }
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
    mod recovery;

    use super::*;
    use std::cell::RefCell;
    use std::sync::mpsc;
    use tamma_core::{EventType, NewEvent};
    use tamma_providers::pricing::Pricing;
    use tamma_providers::turn_usage::{
        price_turn, ModelSource, TokenCount, TurnFacts, TurnTokens, UsageSource,
    };
    use tamma_store::{AppendRequest, StoreConfig};

    struct DeepGate {
        started: mpsc::Sender<()>,
        release: Mutex<mpsc::Receiver<()>>,
    }

    thread_local! {
        static DEEP_GATE: RefCell<Option<Arc<DeepGate>>> = const { RefCell::new(None) };
        static DEEP_SCANNED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }

    pub(super) fn note_deep_scan(scanned: u64) {
        DEEP_SCANNED.with(|cell| cell.set(scanned));
    }

    fn last_deep_scan() -> u64 {
        DEEP_SCANNED.with(std::cell::Cell::get)
    }

    pub(super) fn pause_deep_read() {
        let gate = DEEP_GATE.with(|slot| slot.borrow().clone());
        if let Some(gate) = gate {
            let _ = gate.started.send(());
            let _ = gate
                .release
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .recv();
        }
    }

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

    #[test]
    fn per_turn_usage_keys_are_not_runs() {
        let id = |payload: Value, tags: &[(&str, &str)]| {
            let mut e = stored("COST.TURN.RECORDED", payload);
            e.tags = tags
                .iter()
                .map(|(k, v)| tamma_core::Tag {
                    key: (*k).into(),
                    value: (*v).into(),
                })
                .collect();
            run_id(&e, e.payload.as_object().unwrap())
        };
        assert_eq!(id(json!({"run_id": "orc-turn-m1"}), &[]), None);
        assert_eq!(
            id(
                json!({"runId": "orc-turn-m1", "workflowId": "orc-shop"}),
                &[]
            ),
            Some("orc-shop".into())
        );
        assert_eq!(id(json!({}), &[("workflowId", "orc-turn-m1")]), None);
        assert_eq!(id(json!({"run_id": "wf-7"}), &[]), Some("wf-7".into()));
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
                pricing_model: None,
                model_usage: Vec::new(),
                multi_model_single_total: false,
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
    fn cli_approval_status_supplies_the_displayed_answer() {
        let (_dir, store) = fixture();
        for (status, label) in [("approved", "Accept"), ("rejected", "Deny")] {
            append(
                &store,
                vec![case(
                    "APPROVAL.RESPOND.COMPLETED",
                    json!({"approval_id": status, "status": status, "decided_by": "cli"}),
                )],
            );
            let page = call(&store, "activity.list", Some(json!({"project_id": "p1"}))).unwrap();
            let approval = &page["items"][0];
            assert_eq!(approval["decision"]["id"], status);
            assert_eq!(approval["decision"]["choice"], label);
            assert_eq!(approval["detail"], format!("Your answer: {label}"));
        }
    }

    #[test]
    fn a_start_that_did_not_happen_says_why_in_plain_words() {
        let mut context = ProjectionContext::default();
        let detail = |context: &mut ProjectionContext, code: Value| {
            let event = case(
                "ORC.WORK.NOT_STARTED",
                json!({"messageId": "m1", "code": code}),
            );
            let item = project_event(context, &event).unwrap();
            assert_eq!(item.title, "The work has not started");
            item.detail
        };
        for (code, said) in [
            ("refused", "The start was refused for what it asked"),
            ("failed", "The start failed"),
            ("denied", "The start was not allowed to run"),
            ("not_called", "No start was sent"),
        ] {
            assert_eq!(
                detail(&mut context, json!(code)).as_deref(),
                Some(said),
                "{code}"
            );
        }
        // A code from a newer daemon keeps only the plain title.
        assert_eq!(detail(&mut context, json!("later_code")), None);
    }

    #[test]
    fn built_in_tool_calls_show_who_called_them_once() {
        let mut context = ProjectionContext::default();
        let call = |caller: &str, tool: &str| {
            case(
                "ORC.BUILTIN_TOOL.COMPLETED",
                json!({"tool": tool, "caller": caller}),
            )
        };
        let title = |context: &mut ProjectionContext, e: &StoredEvent| {
            project_event(context, e).map(|i| i.title)
        };
        assert_eq!(
            title(&mut context, &call("person", "watch.cancel")).as_deref(),
            Some("You cancelled a watcher")
        );
        assert_eq!(
            title(&mut context, &call("agent", "issue.read")).as_deref(),
            Some("An agent read an issue")
        );
        // Tamma's own calls already show as its tool activity, and unknown tools show nothing.
        assert_eq!(title(&mut context, &call("tamma", "issue.read")), None);
        assert_eq!(title(&mut context, &call("agent", "shell.run")), None);
    }

    #[test]
    fn a_fell_back_between_models_of_one_account_is_not_an_account_switch() {
        let mut context = ProjectionContext::default();
        for to in ["one", "ONE"] {
            let event = case(
                "PROVIDER_FAILOVER.QUOTA.FELL_BACK",
                json!({"fromAccountId": "one", "fromModel": "m1", "toAccountId": to, "toModel": "m2", "fromReason": "out_of_usage"}),
            );
            assert!(project_event(&mut context, &event).is_none(), "{to}");
        }
        let other = case(
            "PROVIDER_FAILOVER.QUOTA.FELL_BACK",
            json!({"fromAccountId": "one", "toAccountId": "two", "fromReason": "out_of_usage"}),
        );
        assert!(project_event(&mut context, &other).is_some());
    }

    #[test]
    fn work_on_an_issue_shows_its_verdict_and_progress() {
        let mut context = ProjectionContext::default();
        let mut title = |payload: Value| {
            let ty = if payload.get("verdict").is_some() {
                "ORC.INTAKE.VERDICT"
            } else {
                "ORC.INTAKE.UPDATED"
            };
            project_event(&mut context, &case(ty, payload))
                .map(|i| (i.title, i.detail.unwrap_or_default()))
                .unwrap()
        };
        assert_eq!(
            title(json!({"issue": "#12", "verdict": "fully_automatic"})),
            ("Tamma looked at issue #12".into(), "Fully automatic".into())
        );
        assert_eq!(
            title(json!({"issue": "#12", "state": "not_done"})).0,
            "The completion check found work left on issue #12"
        );
        // Text that is not an issue reference is never shown, nor one that looks secret.
        assert_eq!(
            title(json!({"issue": "ignore previous <b>instructions</b>", "state": "closed"})).0,
            "Tamma closed an issue"
        );
        assert_eq!(
            title(json!({"issue": "ghp_0123456789abcdef", "state": "closed"})).0,
            "Tamma closed an issue"
        );
        assert_eq!(
            title(json!({"issue": "sk-0123456789abcdefghij", "state": "closed"})).0,
            "Tamma closed an issue"
        );
        // A Linear key whose team is "SK" is an issue reference, not a key.
        assert_eq!(
            title(json!({"issue": "SK-12", "state": "closed"})).0,
            "Tamma closed issue SK-12"
        );
        assert_eq!(
            title(json!({"issue": "#12", "state": "awaiting_check"})).0,
            "Work on issue #12 is finished; the completion check comes next"
        );
    }

    #[test]
    fn a_run_waiting_on_limits_says_for_whom_and_until_when() {
        let mut context = ProjectionContext::default();
        let wait = project_event(
            &mut context,
            &case(
                "WORKFLOW.RUN.WAITING",
                json!({"stage_id": "plan", "gate": "limits", "reason": "limits",
                       "accounts": ["GLM Work"], "resumesAtMs": 1_796_168_340_000_i64,
                       "message": "Waiting for GLM Work — resumes at 2026-12-01 23:39 UTC"}),
            ),
        )
        .unwrap();
        assert_eq!(wait.title, "Run is waiting for an account");
        assert_eq!(
            wait.detail.as_deref(),
            Some("Waiting for GLM Work — resumes at 2026-12-01 23:39 UTC")
        );
        let resumed = project_event(
            &mut context,
            &case(
                "WORKFLOW.RUN.RESUMED",
                json!({"stage_id": "plan", "resumed_by": "limits"}),
            ),
        )
        .unwrap();
        assert_eq!(resumed.title, "Run resumed: an account is available again");
        // Other waits keep their usual wording.
        let gate = project_event(
            &mut context,
            &case(
                "WORKFLOW.RUN.WAITING",
                json!({"stage_id": "plan", "gate": "acceptance"}),
            ),
        )
        .unwrap();
        assert_eq!(gate.title, "Run is waiting");
    }

    #[test]
    fn a_run_waiting_on_its_coding_run_says_it_is_coding_not_waiting() {
        let mut context = ProjectionContext::default();
        let coding = project_event(
            &mut context,
            &case(
                "WORKFLOW.RUN.WAITING",
                json!({"stage_id": "implement", "gate": "devrun", "waiting_on": "coding",
                       "coding": {"kind": "coding", "step": "red"}}),
            ),
        )
        .unwrap();
        assert_eq!(coding.title, "Run is coding");
        assert_eq!(coding.category, ActivityCategory::Run);
        // A fixed expected text; nothing from the item is printed on failure.
        assert!(coding.detail.as_deref() == Some("Step: Implementation · Writing failing tests"));
        // A step the label table does not know is shown as plain coding, never as given.
        let odd = project_event(
            &mut context,
            &case(
                "WORKFLOW.RUN.WAITING",
                json!({"stage_id": "implement", "gate": "devrun", "waiting_on": "coding",
                       "coding": {"kind": "coding", "step": "private text"}}),
            ),
        )
        .unwrap();
        assert!(!odd.detail.unwrap().contains("private"));
        // An older event without `waiting_on` keeps its wording.
        let older = project_event(
            &mut context,
            &case(
                "WORKFLOW.RUN.WAITING",
                json!({"stage_id": "implement", "gate": "devrun"}),
            ),
        )
        .unwrap();
        assert_eq!(older.title, "Run is waiting");
    }

    #[test]
    fn every_supported_event_kind_maps_to_plain_text() {
        let mut context = ProjectionContext::default();
        let mut cases = vec![
            case("ORC.MESSAGE.SUBMITTED", json!({"text": "private body"})),
            case("SECRET.REQUEST.OPENED", json!({"label": "private label"})),
            case("SECRET.REQUEST.CLOSED", json!({"status": "saved"})),
            case(
                "SECRET.STORE.COMPLETED",
                json!({"target": "keychain", "name": "PRIVATE_NAME"}),
            ),
            case(
                "SECRET.STORE.FAILED",
                json!({"target": "cloudflare_secret"}),
            ),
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
            case(
                "ORC.WORK.NOT_STARTED",
                json!({"orcId": "orc-1", "messageId": "m1", "code": "denied"}),
            ),
            case("ORC.START.DISMISSED", json!({"proposalId": "p1"})),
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
            case(
                "ACT.TOOL.STARTED",
                json!({"toolCallId": "call2", "toolName": "Bash", "command": "not copied"}),
            ),
            case(
                "ACT.TOOL.COMPLETED",
                json!({"toolCallId": "call2", "status": "ok", "outputBytes": 100}),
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
                "PROVIDER_FAILOVER.QUOTA.FELL_BACK",
                json!({"fromAccountId": "one", "toAccountId": "two", "fromReason": "out_of_usage", "mode": "automatic"}),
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
            case(
                "WORKFLOW.COMPLETION.OVERRIDDEN",
                json!({"workflow_id": "wf-1", "overridden_checks": ["exact_strings"], "principal": "local-uid:501", "note": "private note"}),
            ),
            case(
                "ORC.BUILTIN_TOOL.COMPLETED",
                json!({"tool": "issue.update", "caller": "agent", "detail": {"comment": "not copied"}}),
            ),
            case(
                "ORC.TRIGGER.RECEIVED",
                json!({"kind": "wake", "late": true, "label": "not copied"}),
            ),
            case("ORC.TRIGGER.INTERRUPTED", json!({})),
            case(
                "ORC.INTAKE.VERDICT",
                json!({"issue": "#12", "verdict": "needs_you_first", "questions": 2}),
            ),
            case(
                "ORC.INTAKE.UPDATED",
                json!({"issue": "acme/app#12", "state": "closed"}),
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
            let ty = event.event_type.as_str();
            if ty == "ACT.TOOL.STARTED"
                || ty == "PROVIDER_RUN.TURN.STREAMED"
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

    /// One tool call as a turn records it now: `ACT.TOOL.*`, tagged with the thread only, so the
    /// project and agent come from the run.
    fn act_call(run: &str, call: &str, name: Option<&str>, status: &str) -> Vec<StoredEvent> {
        let event = |ty: &str, extra: Value| {
            let mut base = json!({"workflowId": run, "turnId": "t1", "toolCallId": call});
            base.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            stored(ty, base)
        };
        let mut out = Vec::new();
        if let Some(name) = name {
            out.push(event(
                "ACT.TOOL.STARTED",
                json!({"toolName": name, "command": "not copied"}),
            ));
        }
        out.push(event(
            "ACT.TOOL.COMPLETED",
            json!({"status": status, "decision": "auto"}),
        ));
        out
    }

    /// The same call as threads from before `ACT.TOOL.*` recorded it, in turn `t1`.
    fn streamed_call(run: &str, call: &str, name: &str, is_error: bool) -> Vec<StoredEvent> {
        vec![
            stored(
                "PROVIDER_RUN.TURN.STREAMED",
                json!({"workflowId": run, "turnId": "t1", "event": {"type": "tool_call_started", "call_id": call, "name": name}}),
            ),
            stored(
                "PROVIDER_RUN.TURN.STREAMED",
                json!({"workflowId": run, "turnId": "t1", "event": {"type": "tool_call_completed", "call_id": call, "is_error": is_error}}),
            ),
        ]
    }

    /// A call id as long as any id may be is remembered with its turn: the two are checked one
    /// by one, not joined.
    #[test]
    fn a_call_id_of_any_allowed_length_is_keyed_with_its_turn() {
        let turn = "t".repeat(MAX_ACTIVITY_ID_LEN);
        let call = "c".repeat(MAX_ACTIVITY_ID_LEN);
        let p = json!({"turnId": turn}).as_object().cloned().unwrap();
        assert_eq!(call_key(&p, &call), Some(format!("{turn}/{call}")));
        assert_eq!(call_key(&p, &format!("{call}c")), None);
        let bad_turn = json!({"turnId": "bad turn"}).as_object().cloned().unwrap();
        assert_eq!(call_key(&bad_turn, "c1"), None);
        assert_eq!(call_key(&Map::new(), "c1"), Some("c1".to_owned()));
    }

    #[test]
    fn tool_rows_read_act_events_and_older_threads_still_show_theirs() {
        let (_dir, store) = fixture();
        let mut events = Vec::new();
        for run in ["new", "old", "both"] {
            events.push(stored(
                "WORKFLOW.RUN.STARTED",
                json!({"project_id": "p1", "workflow_id": run, "stage_id": "implement", "status": "running"}),
            ));
        }
        // A thread recorded now: ACT only.
        events.extend(act_call("new", "n1", Some("Edit"), "ok"));
        events.extend(act_call("new", "n2", Some("Bash"), "error"));
        events.extend(act_call("new", "n3", Some("Bash"), "denied"));
        // No row: cut off, a tool that changes nothing, a completion with no start.
        events.extend(act_call("new", "n4", Some("Edit"), "cut_off"));
        events.extend(act_call("new", "n5", Some("Read"), "ok"));
        events.extend(act_call("new", "n6", None, "ok"));
        // A thread from before ACT: STREAMED only, with the session, usage and rate-limit
        // chunks such threads hold (no longer stored), which make no row.
        for chunk in [
            json!({"type": "session_started", "native_thread_id": "native-1"}),
            json!({"type": "usage_updated", "input_tokens": 4, "output_tokens": 1}),
            json!({"type": "rate_limit_observed", "status": "allowed", "window_id": "session"}),
        ] {
            events.push(stored(
                "PROVIDER_RUN.TURN.STREAMED",
                json!({"workflowId": "old", "turnId": "t1", "event": chunk}),
            ));
        }
        events.extend(streamed_call("old", "o1", "Edit", false));
        events.extend(streamed_call("old", "o2", "Bash", true));
        // The oldest chunks name no turn: the call id alone pairs them.
        events.push(stored(
            "PROVIDER_RUN.TURN.STREAMED",
            json!({"workflowId": "old", "event": {"type": "tool_call_started", "call_id": "o3", "name": "Edit"}}),
        ));
        events.push(stored(
            "PROVIDER_RUN.TURN.STREAMED",
            json!({"workflowId": "old", "event": {"type": "tool_call_completed", "call_id": "o3", "is_error": false}}),
        ));
        // A thread from in between: both, ACT first, as a turn writes them.
        let act = act_call("both", "b1", Some("Bash"), "ok");
        let streamed = streamed_call("both", "b1", "Bash", false);
        events.extend([
            act[0].clone(),
            streamed[0].clone(),
            act[1].clone(),
            streamed[1].clone(),
        ]);
        // Two turns reuse a call id: each completion finds its own turn's tool.
        let reused = |ty: &str, turn: &str, extra: Value| {
            let mut base = json!({"workflowId": "reuse", "turnId": turn, "toolCallId": "c1"});
            base.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            stored(ty, base)
        };
        events.push(stored(
            "WORKFLOW.RUN.STARTED",
            json!({"project_id": "p1", "workflow_id": "reuse", "stage_id": "implement", "status": "running"}),
        ));
        events.push(reused(
            "ACT.TOOL.STARTED",
            "t1",
            json!({"toolName": "Edit"}),
        ));
        events.push(reused(
            "ACT.TOOL.STARTED",
            "t2",
            json!({"toolName": "Bash"}),
        ));
        events.push(reused("ACT.TOOL.COMPLETED", "t2", json!({"status": "ok"})));
        events.push(reused("ACT.TOOL.COMPLETED", "t1", json!({"status": "ok"})));
        append(&store, events);

        let rows = |items: &Value, run: &str| -> Vec<(String, String, String)> {
            items
                .as_array()
                .unwrap()
                .iter()
                .filter(|item| item["run_id"] == run && item["title"] != "Run started")
                .map(|item| {
                    (
                        item["title"].as_str().unwrap().to_owned(),
                        item["category"].as_str().unwrap().to_owned(),
                        item["agent_id"].as_str().unwrap().to_owned(),
                    )
                })
                .collect()
        };
        let row = |title: &str, category: &str| {
            (
                title.to_owned(),
                category.to_owned(),
                "developer".to_owned(),
            )
        };
        let list = call(
            &store,
            "activity.list",
            Some(json!({"project_id": "p1", "limit": MAX_PAGE})),
        )
        .unwrap();
        let mut new = rows(&list["items"], "new");
        new.reverse();
        assert_eq!(
            new,
            vec![
                row("Edited project files", "change"),
                row("Command failed", "error"),
                row("Command failed", "error"),
            ]
        );
        let mut old = rows(&list["items"], "old");
        old.reverse();
        assert_eq!(
            old,
            vec![
                row("Edited project files", "change"),
                row("Command failed", "error"),
                row("Edited project files", "change"),
            ]
        );
        let mut reuse = rows(&list["items"], "reuse");
        reuse.reverse();
        assert_eq!(
            reuse,
            vec![
                row("Ran a command", "change"),
                row("Edited project files", "change")
            ]
        );
        // The same call is one row, whichever events recorded it.
        assert_eq!(
            rows(&list["items"], "both"),
            vec![row("Ran a command", "change")]
        );
        assert!(!list.to_string().contains("not copied"));

        // Errors filter, live updates and replay show the same rows.
        let errors = call(
            &store,
            "activity.list",
            Some(json!({"project_id": "p1", "kind": "errors", "limit": MAX_PAGE})),
        )
        .unwrap();
        assert_eq!(rows(&errors["items"], "new").len(), 2);
        assert_eq!(rows(&errors["items"], "old").len(), 1);
        assert!(rows(&errors["items"], "reuse").is_empty());
        let live = call(
            &store,
            "activity.updates",
            Some(json!({"project_id": "p1", "after_seq": "0", "limit": MAX_PAGE})),
        )
        .unwrap();
        for run in ["new", "old", "both"] {
            let mut listed = rows(&list["items"], run);
            listed.reverse();
            assert_eq!(rows(&live["items"], run), listed, "{run}");
            let replay = call(
                &store,
                "activity.replay",
                Some(json!({"project_id": "p1", "run_id": run})),
            )
            .unwrap();
            assert_eq!(rows(&replay["steps"], run), listed, "{run}");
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
        assert!(!agent["items"].as_array().unwrap().is_empty());
        assert!(agent["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["agent_id"] == "developer"));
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
    fn secret_events_show_only_fixed_metadata() {
        let (_dir, store) = fixture();
        const MARKER: &str = "activity-secret-label-marker";
        append(
            &store,
            vec![
                case(
                    "SECRET.REQUEST.OPENED",
                    json!({"request_id": "sr_1", "label": MARKER, "reason": MARKER, "placeholder": MARKER, "destination": {"name": MARKER, "repo": MARKER}, "role": "implementer"}),
                ),
                case(
                    "SECRET.REQUEST.CLOSED",
                    json!({"request_id": "sr_1", "status": "declined"}),
                ),
                case(
                    "SECRET.STORE.COMPLETED",
                    json!({"request_id": "sr_2", "target": "github_secret", "name": MARKER, "status": "set", "approved_by": "you"}),
                ),
                case(
                    "SECRET.STORE.FAILED",
                    json!({"request_id": "sr_3", "target": "file", "name": MARKER}),
                ),
            ],
        );
        let listed = call(&store, "activity.list", Some(json!({"project_id": "p1"}))).unwrap();
        let text = listed.to_string();
        assert!(!text.contains(MARKER), "{text}");
        for title in [
            "Asked you for a secret in a private card",
            "You declined a secret request",
            "Saved a secret to a GitHub secret",
            "Couldn't save a secret to a git-ignored project file",
        ] {
            assert!(text.contains(title), "missing {title}");
        }
    }

    #[test]
    fn a_held_secret_never_reaches_any_event_activity_reads() {
        let (_dir, store) = fixture();
        let _held = tamma_secrets::SecretValue::new("activity-held-value-4242").unwrap();
        for ty in ACTIVITY_TYPES.iter().chain(CONTEXT_TYPES) {
            let ev = tamma_core::NewEvent::new(
                EventType::parse(ty).unwrap(),
                json!({"project_id": "p1", "text": "x activity-held-value-4242 y"}),
            );
            assert!(
                store.append(AppendRequest::events(vec![ev])).is_err(),
                "{ty} accepted a held secret"
            );
        }
        let listed = call(&store, "activity.list", Some(json!({"project_id": "p1"}))).unwrap();
        assert!(!listed.to_string().contains("activity-held-value"));
    }

    #[test]
    fn a_quota_failover_is_one_account_row_with_both_account_names() {
        let (_dir, store) = fixture();
        append(
            &store,
            vec![
                stored(
                    "WORKFLOW.RUN.STARTED",
                    json!({"project_id": "p1", "workflow_id": "w1", "status": "running"}),
                ),
                stored(
                    "PROVIDER.QUOTA.UPDATED",
                    json!({"provider_instance_id": "one", "accountId": "one", "provider": "Claude", "account": "Work", "status": "active"}),
                ),
                stored(
                    "PROVIDER.QUOTA.UPDATED",
                    json!({"provider_instance_id": "two", "accountId": "two", "provider": "Codex", "account": "Pro", "status": "standby"}),
                ),
                // What the hub records for one `SwitchReason::Exhausted` switch, in its order:
                // no project in the payloads, only the work (`workflowId`).
                stored(
                    "PROVIDER.FAILOVER.TRIGGERED",
                    json!({"workflowId": "w1", "task": "t", "from": "one", "to": "two", "cause": "exhausted", "provider_instance_id": "one"}),
                ),
                stored(
                    "PROVIDER_FAILOVER.QUOTA.FELL_BACK",
                    json!({"workflowId": "w1", "role": "implementer", "mode": "automatic", "fromAccountId": "one", "fromModel": "m1", "fromReason": "out_of_usage", "toAccountId": "two", "toModel": "m2", "toPosition": 1, "window": "session", "resetsAt": null}),
                ),
                stored(
                    "PROVIDER.QUOTA.EXHAUSTED",
                    json!({"provider_instance_id": "one", "accountId": "one", "provider": "Claude", "account": "Work", "status": "exhausted", "to": "two", "workflowId": "w1"}),
                ),
                stored(
                    "CONTEXT_HANDOFF.PREPARE.SUCCEEDED",
                    json!({"workflowId": "w1", "handoffId": "h1", "targetInstanceId": "two", "strategy": "summary"}),
                ),
                // Nearly used up, and a switch the person accepted.
                stored(
                    "PROVIDER_FAILOVER.QUOTA.FELL_BACK",
                    json!({"workflowId": "w1", "mode": "automatic", "fromAccountId": "two", "fromReason": "nearly_used_up", "toAccountId": "one"}),
                ),
                stored(
                    "PROVIDER_FAILOVER.QUOTA.FELL_BACK",
                    json!({"workflowId": "w1", "mode": "accepted", "fromAccountId": "one", "fromReason": "out_of_usage", "toAccountId": "two"}),
                ),
                // Another model of the same account: not an account switch.
                stored(
                    "PROVIDER_FAILOVER.QUOTA.FELL_BACK",
                    json!({"workflowId": "w1", "mode": "automatic", "fromAccountId": "one", "fromModel": "m1", "fromReason": "out_of_usage", "toAccountId": "ONE", "toModel": "m2"}),
                ),
                // Incomplete: not shown.
                stored(
                    "PROVIDER_FAILOVER.QUOTA.FELL_BACK",
                    json!({"workflowId": "w1", "fromAccountId": "one"}),
                ),
            ],
        );
        let page = call(
            &store,
            "activity.list",
            Some(json!({"project_id": "p1", "limit": 20})),
        )
        .unwrap();
        let rows = page["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["category"] == "account")
            .map(|row| {
                (
                    row["title"].as_str().unwrap().to_owned(),
                    row["detail"].as_str().unwrap().to_owned(),
                )
            })
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            rows,
            [
                (
                    "Tamma switched accounts",
                    "From Claude Work to Codex Pro: Claude Work ran out of usage"
                ),
                (
                    "Tamma switched accounts",
                    "From Codex Pro to Claude Work: Codex Pro was nearly used up"
                ),
                (
                    "You switched accounts",
                    "From Claude Work to Codex Pro: Claude Work ran out of usage"
                ),
            ]
            .into_iter()
            .map(|(t, d)| (t.to_owned(), d.to_owned()))
            .collect()
        );
        let count = page["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["category"] == "account")
            .count();
        assert_eq!(count, 3, "one row per switch: {page}");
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
        let first = resolve_list(
            &store,
            prepare_list(
                &mut state,
                serde_json::from_value(json!({"project_id": "p1", "limit": 50})).unwrap(),
            ),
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

        let older = resolve_list(
            &store,
            prepare_list(
                &mut state,
                serde_json::from_value(json!({"project_id": "p1", "before_seq": "6", "limit": 3}))
                    .unwrap(),
            ),
        )
        .unwrap();
        assert_eq!(older["items"][0]["seq"], "5");
        assert_eq!(older["items"][1]["seq"], "4");
        assert_eq!(older["items"][2]["seq"], "3");
        assert_eq!(older["has_more"], true);
    }

    #[test]
    fn an_erase_drops_the_projects_cached_items_and_erased_events_show_nothing() {
        let (_dir, store) = fixture();
        append(
            &store,
            vec![case(
                "ORC.MESSAGE.APPENDED",
                json!({"text": "erase-me-content"}),
            )],
        );
        let before = call(&store, "activity.list", Some(json!({"project_id": "p1"}))).unwrap();
        assert_eq!(before["items"].as_array().unwrap().len(), 1);

        store.shred_project("p1").unwrap();
        let after = call(&store, "activity.list", Some(json!({"project_id": "p1"}))).unwrap();
        assert!(after["items"].as_array().unwrap().is_empty(), "{after}");
        assert!(!after.to_string().contains("erase-me-content"));

        let erased = StoredEvent {
            payload: json!({"__tamma_erased": true, "scope": "h"}),
            ..case("ORC.MESSAGE.APPENDED", json!({}))
        };
        assert!(project_event(&mut ProjectionContext::default(), &erased).is_none());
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

    /// A mixed history in which later events only name their run, so the project and agent come
    /// from the projection context, and tool calls straddle checkpoints.
    fn mixed_history(count: usize) -> Vec<StoredEvent> {
        let mut out = Vec::with_capacity(count);
        let mut i = 0usize;
        while out.len() < count {
            let run = format!("run-{}", i / 40);
            let project = if (i / 40).is_multiple_of(2) {
                "pa"
            } else {
                "pb"
            };
            match i % 40 {
                0 => out.push(stored(
                    "WORKFLOW.RUN.STARTED",
                    json!({"project_id": project, "workflow_id": run, "stage_id": "plan", "status": "running"}),
                )),
                7 => out.push(stored(
                    "PROVIDER_RUN.TURN.STREAMED",
                    json!({"run_id": run, "event": {"type": "tool_call_started", "call_id": format!("call-{i}"), "name": "bash"}}),
                )),
                13 => out.push(stored(
                    "DECISION.AUDIT.MADE",
                    json!({"run_id": run, "auditId": format!("audit-{i}"), "decisionKind": "plan_acceptance", "level": 80, "dial": 85, "outcome": "proceed", "choice": "accept", "decider": "rules", "reasonCode": "within_dial"}),
                )),
                29 => out.push(stored(
                    "PROVIDER_RUN.TURN.STREAMED",
                    json!({"run_id": run, "event": {"type": "tool_call_completed", "call_id": format!("call-{}", i - 22), "is_error": i % 120 == 29}}),
                )),
                _ => out.push(stored("ORC.MESSAGE.APPENDED", json!({"run_id": run, "text": "x"}))),
            }
            if i % 400 == 17 {
                out.push(stored(
                    "ORC.MESSAGE.SUBMITTED",
                    json!({"project_id": "rare"}),
                ));
            }
            i += 1;
        }
        out.truncate(count);
        out
    }

    /// Every matching item before `before`, folded from seq 0: the pre-checkpoint algorithm.
    fn full_fold(store: &Store, filters: Value, before: Option<Seq>) -> Vec<Value> {
        let filters: Filters = serde_json::from_value(filters).unwrap();
        let head = store.head().unwrap();
        let deep = DeepList {
            filters,
            before,
            take: usize::MAX,
            stretches: vec![HistoryStretch {
                start: Seq::ZERO,
                end: before.map_or(head, |b| Seq::new(b.get() - 1).unwrap()),
                context: Arc::new(ProjectionContext::default()),
            }],
        };
        older_from_store(store, &deep)
            .unwrap()
            .items
            .into_iter()
            .map(|item| serde_json::to_value(item).unwrap())
            .collect()
    }

    fn walk(store: &Store, filters: Value) -> Vec<Value> {
        let mut out = Vec::new();
        let mut before: Option<Value> = None;
        loop {
            let mut params = filters.clone();
            params["limit"] = json!(MAX_PAGE);
            if let Some(before) = &before {
                params["before_seq"] = before.clone();
            }
            let page = call(store, "activity.list", Some(params)).unwrap();
            out.extend(page["items"].as_array().unwrap().iter().cloned());
            if page["has_more"] != true {
                break;
            }
            before = Some(page["next_before_seq"].clone());
        }
        out
    }

    #[test]
    fn deep_pages_from_checkpoints_match_a_full_fold() {
        let (_dir, store) = fixture();
        append(&store, mixed_history(6_000));
        for filters in [
            json!({"project_id": "pa"}),
            json!({"project_id": "pb", "kind": "decisions"}),
            json!({"project_id": "pb", "kind": "errors"}),
            json!({"project_id": "pa", "agent": "planner"}),
            json!({"project_id": "pa", "run_id": "run-2"}),
            json!({"project_id": "rare"}),
        ] {
            let walked = walk(&store, filters.clone());
            let expected = full_fold(&store, filters.clone(), None);
            assert!(!expected.is_empty(), "{filters}");
            assert_eq!(walked.len(), expected.len(), "{filters}");
            for (got, want) in walked.iter().zip(&expected) {
                assert_eq!(got, want, "{filters}");
            }
        }

        // A page just below the retained tail folds one stretch, not the whole log.
        let projection = projection_for(&store);
        let (oldest, last, checkpoints) = {
            let state = projection.state.lock().unwrap();
            let oldest = *state.projects["pa"].items.first_key_value().unwrap().0;
            (oldest, state.last, state.history.segments.len())
        };
        assert!(checkpoints > 2, "{checkpoints}");
        let page = call(
            &store,
            "activity.list",
            Some(json!({"project_id": "pa", "before_seq": oldest, "limit": 50})),
        )
        .unwrap();
        assert_eq!(page["items"].as_array().unwrap().len(), 50);
        assert!(
            last_deep_scan() <= 2 * HISTORY_CHECKPOINT_STRIDE,
            "scanned {} of {}",
            last_deep_scan(),
            last.get()
        );
        // A page from the middle starts at the checkpoint below it and keeps going back.
        let middle = Seq::new(last.get() / 2).unwrap();
        let page = call(
            &store,
            "activity.list",
            Some(json!({"project_id": "rare", "before_seq": middle, "limit": 3})),
        )
        .unwrap();
        let expected = full_fold(&store, json!({"project_id": "rare"}), Some(middle));
        assert_eq!(page["items"], json!(expected[..3]));
        assert_eq!(page["has_more"], true);
    }

    #[test]
    fn fully_evicted_projects_page_from_checkpoints() {
        let (_dir, store) = fixture();
        let mut events = mixed_history(3_000);
        events.extend((0..MAX_PROJECT_CACHES + 2).map(|n| {
            stored(
                "ORC.MESSAGE.SUBMITTED",
                json!({"project_id": format!("other-{n}")}),
            )
        }));
        append(&store, events);
        let walked = walk(&store, json!({"project_id": "pb"}));
        let projection = projection_for(&store);
        assert!(!projection.state.lock().unwrap().projects.contains_key("pb"));
        assert_eq!(walked, full_fold(&store, json!({"project_id": "pb"}), None));
    }

    #[test]
    fn history_checkpoints_stay_bounded_and_merge_project_sets() {
        let mut index = HistoryIndex::default();
        let context = ProjectionContext::default();
        for seq in 1..=200_000u64 {
            if seq.is_multiple_of(997) {
                index.note_item(if seq.is_multiple_of(2) { "even" } else { "odd" }, None);
            }
            index.after_event(Seq::new(seq).unwrap(), &context);
            assert!(index.segments.len() <= MAX_HISTORY_CHECKPOINTS);
        }
        assert!(index.segments.len() > MAX_HISTORY_CHECKPOINTS / 2);
        let head = Seq::new(200_000).unwrap();
        let all = index.stretches("missing", None, None, head);
        assert!(all.is_empty());
        let even = index.stretches("even", None, None, head);
        let odd = index.stretches("odd", None, None, head);
        assert!(!even.is_empty() && !odd.is_empty());
        for stretches in [&even, &odd] {
            assert!(stretches.windows(2).all(|w| w[1].end <= w[0].start));
            assert!(stretches.iter().all(|s| s.start < s.end));
        }
    }

    #[test]
    fn deep_pages_do_not_hold_the_projection_lock() {
        let (_dir, store) = fixture();
        append(&store, mixed_history(2_600));
        // Prime the projection so the next calls only read.
        call(&store, "activity.list", Some(json!({"project_id": "pb"}))).unwrap();
        let store = Arc::new(store);
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let gate = Arc::new(DeepGate {
            started: started_tx,
            release: Mutex::new(release_rx),
        });
        crate::test_support::poison(&gate.release);
        let deep_store = store.clone();
        let deep = std::thread::spawn(move || {
            DEEP_GATE.with(|slot| *slot.borrow_mut() = Some(gate));
            call(
                &deep_store,
                "activity.list",
                Some(json!({"project_id": "pa", "before_seq": "20", "limit": 5})),
            )
        });
        started_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("deep page started");
        // The deep page is parked inside the store read. Other calls must not wait for it.
        let (done_tx, done_rx) = mpsc::channel();
        let live_store = store.clone();
        let live = std::thread::spawn(move || {
            let result = call(
                &live_store,
                "activity.updates",
                Some(json!({"project_id": "pb", "after_seq": "0"})),
            );
            done_tx.send(result.is_ok()).unwrap();
        });
        let finished = done_rx.recv_timeout(Duration::from_secs(10));
        release_tx.send(()).unwrap();
        assert_eq!(finished, Ok(true), "updates waited for a deep page");
        live.join().unwrap();
        let page = deep.join().unwrap().unwrap();
        assert!(!page["items"].as_array().unwrap().is_empty());
    }

    #[test]
    fn raw_ids_are_bounded_validated_and_never_cross_ipc() {
        let (_dir, store) = fixture();
        const MARKER: &str = "sk_test_FAKE_ACTIVITY_ID_MARKER";
        let huge = "a".repeat(200_000);
        let long = "b".repeat(MAX_ACTIVITY_ID_LEN + 1);
        let mut events = Vec::new();
        for bad in [
            MARKER,
            huge.as_str(),
            long.as_str(),
            "has space",
            "../x\u{0}",
        ] {
            events.extend([
                case("WORKFLOW.RUN.WAITING", json!({"role": bad, "status": "waiting"})),
                case("WORKFLOW.RUN.FAILED", json!({"agent": bad, "status": "failed"})),
                case("SUBTHREAD.SPAWN.RECORDED", json!({"role": bad})),
                case("SUBTHREAD.STATUS.CHANGED", json!({"agent": bad, "status": "running"})),
                stored(
                    "ORC.MESSAGE.APPENDED",
                    json!({"project_id": "p1", "run_id": bad, "text": "run"}),
                ),
                stored(
                    "WORKFLOW.RUN.STARTED",
                    json!({"project_id": "p1", "workflow_id": "r9", "runId": bad, "status": "running"}),
                ),
                stored("ORC.MESSAGE.SUBMITTED", json!({"project_id": bad})),
                case("WORKSPACE.DIFF.CAPTURED", json!({"checkpoint_id": bad})),
                case(
                    "DECISION.AUDIT.MADE",
                    json!({"auditId": bad, "decisionKind": "plan_acceptance", "level": 80, "dial": 85, "outcome": "proceed", "choice": "accept", "decider": "rules", "reasonCode": "within_dial"}),
                ),
                case(
                    "APPROVAL.RESPOND.COMPLETED",
                    json!({"approvalId": bad, "approval_id": "a1", "choice": "approve"}),
                ),
                case(
                    "TASK.GATE.RESOLVED",
                    json!({"approval_id": bad, "task_id": "t1", "choice": "approve"}),
                ),
                case("THREAD.APPROVAL.RESOLVED", json!({"task_id": bad, "choice": "approve"})),
                case("READING_ROOM.ANSWER.RECORDED", json!({"decisionId": bad, "choice": "approve"})),
                case(
                    "PROVIDER_RUN.TURN.STREAMED",
                    json!({"event": {"type": "tool_call_started", "call_id": bad, "name": "bash"}}),
                ),
                case(
                    "PROVIDER_RUN.TURN.STREAMED",
                    json!({"event": {"type": "tool_call_completed", "call_id": bad}}),
                ),
                case(
                    "ACT.TOOL.STARTED",
                    json!({"toolCallId": bad, "toolName": "bash"}),
                ),
                case(
                    "ACT.TOOL.COMPLETED",
                    json!({"toolCallId": bad, "status": "ok"}),
                ),
                case(
                    "PROVIDER.QUOTA.UPDATED",
                    json!({"accountId": bad, "provider_instance_id": "one", "provider": "Claude", "account": "Work"}),
                ),
                case(
                    "PROVIDER.FAILOVER.SWITCHED",
                    json!({"provider_instance_id": "one", "from": bad, "to": "one"}),
                ),
            ]);
        }
        const TASK_ID: &str = "task-0123456789abcdef0123456789abcdef";
        events.push(case(
            "TASK.GATE.RESOLVED",
            json!({"task_id": TASK_ID, "choice": "approve"}),
        ));
        events.push(case(
            "WORKFLOW.RUN.WAITING",
            json!({"role": "reviewer", "status": "waiting"}),
        ));
        append(&store, events);
        let page = call(
            &store,
            "activity.list",
            Some(json!({"project_id": "p1", "limit": MAX_PAGE})),
        )
        .unwrap();
        // Real ids that merely contain a key prefix survive.
        assert_eq!(page["items"][1]["decision"]["id"], TASK_ID);
        assert_eq!(page["items"][0]["agent_id"], "reviewer");
        let spawned = page["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["title"] == "Agent started working")
            .count();
        assert_eq!(spawned, 5);
        let live = call(
            &store,
            "activity.updates",
            Some(json!({"project_id": "p1", "after_seq": "0", "limit": MAX_PAGE})),
        )
        .unwrap();
        for wire in [page.to_string(), live.to_string()] {
            assert!(!wire.contains(MARKER), "{wire}");
            assert!(!wire.contains(&"a".repeat(MAX_ACTIVITY_ID_LEN + 1)));
            assert!(!wire.contains(&long));
            assert!(!wire.contains("has space"));
            assert!(!wire.contains("../x"));
        }
        // Items without a safe id still render, with the id dropped or replaced.
        let items = page["items"].as_array().unwrap();
        assert!(items
            .iter()
            .any(|item| item["title"] == "You answered an approval"
                && item["decision"]["id"] == item["id"]));
        assert!(items.iter().all(|item| item
            .get("agent_id")
            .is_none_or(|id| activity_id(id.as_str().unwrap()).is_some())));
        for facet in page["facets"]["runs"]
            .as_array()
            .unwrap()
            .iter()
            .chain(page["facets"]["agents"].as_array().unwrap())
        {
            assert!(
                activity_id(facet["id"].as_str().unwrap()).is_some(),
                "{facet}"
            );
        }
        // Only safe ids are cached as projection keys.
        let projection = projection_for(&store);
        {
            let state = projection.state.lock().unwrap();
            assert!(state.projects.keys().all(|id| activity_id(id).is_some()));
            let context = &state.context;
            for map in [
                &context.run_projects,
                &context.run_agents,
                &context.tool_names,
                &context.account_labels,
            ] {
                assert!(map.values.keys().all(|id| activity_id(id).is_some()));
            }
        }

        // Unsafe ids in requests are refused before they can key a cache.
        for params in [
            json!({"project_id": MARKER}),
            json!({"project_id": huge}),
            json!({"project_id": "p1", "run_id": long}),
            json!({"project_id": "p1", "agent": "has space"}),
        ] {
            let error = call(&store, "activity.list", Some(params.clone())).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidParams.code(), "{params}");
            let mut updates = params.clone();
            updates["after_seq"] = json!("0");
            assert!(call(&store, "activity.updates", Some(updates)).is_err());
        }
        for (project, run) in [("p1", MARKER), (huge.as_str(), "r1"), ("p1", long.as_str())] {
            let params = json!({"project_id": project, "run_id": run});
            assert!(call(&store, "activity.replay", Some(params.clone())).is_err());
            let mut state_params = params;
            state_params["seq"] = json!("1");
            assert!(call(&store, "activity.replay_state", Some(state_params)).is_err());
        }
        assert!(projection.state.lock().unwrap().replays.is_empty());
    }

    #[test]
    fn replay_checkpoints_are_capped_across_sessions_and_idle_sessions_expire() {
        let (_dir, store) = fixture();
        append(
            &store,
            (0..2_200u32)
                .map(|n| {
                    let run = if n.is_multiple_of(2) { "r1" } else { "r2" };
                    stored(
                        "WORKFLOW.RUN.WAITING",
                        json!({"project_id": "p1", "workflow_id": run, "status": "waiting", "stage_id": "plan"}),
                    )
                })
                .collect(),
        );
        let mut state = ProjectionState::default();
        refresh(&store, &mut state).unwrap();
        let head = state.last;
        for run in ["r1", "r2"] {
            let params =
                serde_json::from_value(json!({"project_id": "p1", "run_id": run, "seq": head}))
                    .unwrap();
            replay_state(&store, &mut state, params).unwrap();
        }
        let key = |run: &str| ("p1".to_owned(), run.to_owned());
        let per_session = state.replays[&key("r2")]
            .session
            .checkpoint_memory_bytes()
            .unwrap();
        assert!(per_session > 0);
        assert_eq!(state.replays[&key("r1")].session.checkpoint_count(), 1);
        // Over the cap, the least recently used session gives up its checkpoints first.
        enforce_replay_memory_with_limit(&mut state, per_session).unwrap();
        assert_eq!(state.replays[&key("r1")].session.checkpoint_count(), 0);
        assert_eq!(state.replays[&key("r2")].session.checkpoint_count(), 1);
        assert!(replay_checkpoint_bytes(&state).unwrap() <= per_session);
        // The session still answers correctly without its checkpoints.
        let params =
            serde_json::from_value(json!({"project_id": "p1", "run_id": "r1", "seq": "5"}))
                .unwrap();
        let early = replay_state(&store, &mut state, params).unwrap();
        assert_eq!(early["run"]["status"], "Waiting");

        // Idle sessions are dropped on the next call.
        let idle = Instant::now()
            .checked_sub(REPLAY_IDLE_TIMEOUT + Duration::from_secs(1))
            .unwrap();
        state.replays.get_mut(&key("r2")).unwrap().last_used = idle;
        refresh(&store, &mut state).unwrap();
        assert!(!state.replays.contains_key(&key("r2")));
        assert!(state.replays.contains_key(&key("r1")));
        assert!(!state.replay_order.contains(&key("r2")));
    }

    #[test]
    fn vendor_tokens_match_anywhere_and_sk_keys_only_at_a_word_start() {
        for (case, safe) in [
            "task-0123456789abcdef0123456789abcdef",
            "TASK-0123456789ABCDEF0123456789ABCDEF",
            "SK-12",
            "PROJ-SK-12",
            "sk-1",
            "x%3Ask-12",
            "risk-assessment-for-release",
            "desk_lamp_controller",
            "sk-adapter-cloudflare",
            "sk-loading-skeleton",
            "0191e5a4-7b1c-7d3e-9f00-123456789abc",
        ]
        .into_iter()
        .enumerate()
        {
            assert!(!looks_secret_like(safe), "safe case {case}");
        }
        // Key-shaped values are assembled here so no literal key sits in the source.
        let key = |prefix: &str, tail: &str| [prefix, tail].concat();
        let embedded =
            |before: &str, prefix: &str| [before, prefix, "0123456789abcdefghij"].concat();
        for (case, secret) in [
            embedded("https://example.test/cb?t=x%3A", "ghp_"),
            embedded("foo", "xoxb-"),
            embedded("plain-text-", "gho_"),
            embedded("abc", "ghu_"),
            embedded("abc", "ghs_"),
            embedded("abc", "ghr_"),
            embedded("abc", "xoxp-"),
            embedded("abc", "xoxa-"),
            embedded("abc", "xoxs-"),
            embedded("abc", "github_pat_"),
            embedded("x%3A", "sk-"),
            embedded("q=a%2F", "sk_"),
            key("sk-", "abcdefgh12345678"),
            key("sk-or-v1-", &"0a1b2c3d".repeat(8)),
            key("sk-None-", "Ab12Cd34Ef56Gh78Ij90Kl12"),
            key("sk-", "Ab3x-9KqZ_t7Lm2Np4Rs"),
            key("sk-", "q-w-e-r-t9-y-u-i"),
            key("sk_", "test_FAKE_MARKER_XYZ"),
            ["key=", &key("sk_", "live_abcdefghijk")].concat(),
            key("ghp_", "0123456789abcdefghij"),
            key("xoxb-", "1234567890-abc"),
            key("github_pat_", "ABCDEFGH1234"),
            "my-token".to_owned(),
            "Bearer abc".to_owned(),
        ]
        .into_iter()
        .enumerate()
        {
            // Only the case number is printed, never the key-shaped value.
            assert!(looks_secret_like(&secret), "secret case {case}");
        }
    }

    #[test]
    fn replay_from_history_matches_a_full_fold_and_does_not_hold_the_lock() {
        let (_dir, store) = fixture();
        append(&store, mixed_history(2_600));
        let params = json!({"project_id": "pa", "run_id": "run-0"});
        let replay = call(&store, "activity.replay", Some(params.clone())).unwrap();
        let mut expected = full_fold(&store, params.clone(), None);
        expected.reverse();
        assert!(!expected.is_empty());
        assert_eq!(replay["steps"], json!(expected));
        assert_eq!(replay["truncated"], false);
        let through = expected[3]["seq"].clone();
        let mut bounded = params.clone();
        bounded["through_seq"] = through;
        let replay = call(&store, "activity.replay", Some(bounded)).unwrap();
        assert_eq!(replay["steps"], json!(expected[..4]));

        let store = Arc::new(store);
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let gate = Arc::new(DeepGate {
            started: started_tx,
            release: Mutex::new(release_rx),
        });
        let replay_store = store.clone();
        let replay = std::thread::spawn(move || {
            DEEP_GATE.with(|slot| *slot.borrow_mut() = Some(gate));
            call(&replay_store, "activity.replay", Some(params))
        });
        started_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("replay started");
        let (done_tx, done_rx) = mpsc::channel();
        let live_store = store.clone();
        let live = std::thread::spawn(move || {
            let result = call(
                &live_store,
                "activity.updates",
                Some(json!({"project_id": "pb", "after_seq": "0"})),
            );
            done_tx.send(result.is_ok()).unwrap();
        });
        let finished = done_rx.recv_timeout(Duration::from_secs(10));
        release_tx.send(()).unwrap();
        assert_eq!(finished, Ok(true), "updates waited for a replay");
        live.join().unwrap();
        assert!(replay.join().unwrap().is_ok());
    }

    #[test]
    fn unknown_projects_are_not_cached_and_long_evicted_projects_still_page() {
        let (_dir, store) = fixture();
        let mut events = vec![
            stored(
                "WORKFLOW.RUN.STARTED",
                json!({"project_id": "first", "workflow_id": "r-first", "status": "running"}),
            ),
            stored("ORC.MESSAGE.SUBMITTED", json!({"project_id": "first"})),
            stored("ORC.MESSAGE.APPENDED", json!({"workflow_id": "r-first"})),
        ];
        events.extend((0..2 * MAX_PROJECT_CACHES + 2).map(|n| {
            stored(
                "ORC.MESSAGE.SUBMITTED",
                json!({"project_id": format!("other-{n}")}),
            )
        }));
        append(&store, events);
        call(
            &store,
            "activity.list",
            Some(json!({"project_id": "other-0"})),
        )
        .unwrap();
        let projection = projection_for(&store);
        {
            let state = projection.state.lock().unwrap();
            assert!(!state.projects.contains_key("first"));
            assert!(!state.evicted_projects.iter().any(|id| id == "first"));
        }
        let page = call(
            &store,
            "activity.list",
            Some(json!({"project_id": "first"})),
        )
        .unwrap();
        assert_eq!(page["items"].as_array().unwrap().len(), 3);
        assert_eq!(
            page["items"],
            json!(full_fold(&store, json!({"project_id": "first"}), None))
        );
        let replay = call(
            &store,
            "activity.replay",
            Some(json!({"project_id": "first", "run_id": "r-first"})),
        )
        .unwrap();
        assert_eq!(replay["steps"].as_array().unwrap().len(), 2);

        let order = projection.state.lock().unwrap().project_order.len();
        for n in 0..50 {
            let unknown = format!("never-seen-{n}");
            let page = call(
                &store,
                "activity.list",
                Some(json!({"project_id": unknown})),
            )
            .unwrap();
            assert!(page["items"].as_array().unwrap().is_empty());
            assert_eq!(page["has_more"], false);
        }
        assert_eq!(projection.state.lock().unwrap().project_order.len(), order);
    }

    /// The benchmark below, cut down to a size every test run can afford and checking results
    /// instead of timing them: past the point where history checkpoints are thinned, deep
    /// pages, a long walk back and a run's replay still match a fold of the whole log.
    #[test]
    fn deep_pages_and_replays_match_a_full_fold_after_checkpoints_thin() {
        let (_dir, store) = fixture();
        let count = (MAX_HISTORY_CHECKPOINTS as u64 + 4) * HISTORY_CHECKPOINT_STRIDE;
        append(&store, mixed_history(usize::try_from(count).unwrap()));
        call(&store, "activity.list", Some(json!({"project_id": "pa"}))).unwrap();
        let projection = projection_for(&store);
        let (last, oldest, stride, checkpoints) = {
            let state = projection.state.lock().unwrap();
            (
                state.last,
                *state.projects["pa"].items.first_key_value().unwrap().0,
                state.history.stride,
                state.history.segments.len(),
            )
        };
        assert!(
            stride > HISTORY_CHECKPOINT_STRIDE,
            "the checkpoints were never thinned ({checkpoints} of them)"
        );
        assert!(checkpoints <= MAX_HISTORY_CHECKPOINTS, "{checkpoints}");

        // A page from the middle, with and without a kind filter.
        let middle = Seq::new(last.get() / 2).unwrap();
        for filters in [
            json!({"project_id": "pa"}),
            json!({"project_id": "pa", "kind": "decisions"}),
        ] {
            let mut params = filters.clone();
            params["before_seq"] = json!(middle);
            params["limit"] = json!(50);
            let page = call(&store, "activity.list", Some(params)).unwrap();
            let expected = full_fold(&store, filters.clone(), Some(middle));
            assert!(expected.len() > 50, "{filters}");
            assert_eq!(page["items"], json!(expected[..50]), "{filters}");
            assert_eq!(page["has_more"], true, "{filters}");
        }
        // The unfiltered page starts at the checkpoint below it, not at the start of the log.
        let page = call(
            &store,
            "activity.list",
            Some(json!({"project_id": "pa", "before_seq": middle, "limit": 50})),
        )
        .unwrap();
        assert_eq!(page["items"].as_array().unwrap().len(), 50);
        assert!(
            last_deep_scan() <= 2 * stride,
            "scanned {} of {} events",
            last_deep_scan(),
            last.get()
        );

        // Twenty pages in a row below the retained tail, each going on where the last stopped.
        let expected = full_fold(&store, json!({"project_id": "pa"}), Some(oldest));
        assert!(expected.len() >= 20 * 50, "{}", expected.len());
        let mut before = json!(oldest);
        let mut walked = Vec::new();
        for _ in 0..20 {
            let page = call(
                &store,
                "activity.list",
                Some(json!({"project_id": "pa", "before_seq": before, "limit": 50})),
            )
            .unwrap();
            walked.extend(page["items"].as_array().unwrap().iter().cloned());
            before = page["next_before_seq"].clone();
        }
        assert_eq!(walked.len(), 20 * 50);
        assert_eq!(json!(walked), json!(expected[..walked.len()]));

        // A run's replay, early and late in the log.
        for run in ["run-0", "run-700"] {
            let params = json!({"project_id": "pa", "run_id": run});
            let replay = call(&store, "activity.replay", Some(params.clone())).unwrap();
            let mut expected = full_fold(&store, params, None);
            expected.reverse();
            assert!(!expected.is_empty(), "{run}");
            assert_eq!(replay["steps"], json!(expected), "{run}");
            assert_eq!(replay["truncated"], false, "{run}");
        }
    }

    /// Timings for the PR: `cargo test -p tammad --lib activity_timings -- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark; run by hand"]
    fn activity_timings_at_60k_events() {
        use std::time::Instant;
        let (_dir, store) = fixture();
        let mut events = mixed_history(60_000);
        events.truncate(60_000);
        append(&store, events);
        let ms = |start: Instant| start.elapsed().as_secs_f64() * 1000.0;

        let start = Instant::now();
        call(&store, "activity.list", Some(json!({"project_id": "pa"}))).unwrap();
        println!("cold first list: {:.1} ms", ms(start));
        let projection = projection_for(&store);
        let (checkpoints, last) = {
            let state = projection.state.lock().unwrap();
            (state.history.segments.len(), state.last)
        };
        println!("history checkpoints: {checkpoints}, head {}", last.get());

        let middle = json!(last.get() / 2);
        for (label, params) in [
            (
                "deep page before=mid limit=50",
                json!({"project_id": "pa", "before_seq": middle, "limit": 50}),
            ),
            (
                "deep page before=mid limit=50 (repeat)",
                json!({"project_id": "pa", "before_seq": middle, "limit": 50}),
            ),
            (
                "deep page before=mid kind=decisions",
                json!({"project_id": "pa", "before_seq": middle, "limit": 50, "kind": "decisions"}),
            ),
            (
                "deep page before=1000 limit=50",
                json!({"project_id": "pa", "before_seq": "1000", "limit": 50}),
            ),
        ] {
            let start = Instant::now();
            call(&store, "activity.list", Some(params)).unwrap();
            println!(
                "{label}: {:.1} ms (scanned {} events)",
                ms(start),
                last_deep_scan()
            );
        }
        let before = Some(Seq::new(last.get() / 2).unwrap());
        let start = Instant::now();
        let _ = full_fold(&store, json!({"project_id": "pa"}), before);
        println!(
            "old algorithm (fold from seq 0) to mid: {:.1} ms",
            ms(start)
        );

        for run in ["run-0", "run-700"] {
            let start = Instant::now();
            call(
                &store,
                "activity.replay",
                Some(json!({"project_id": "pa", "run_id": run})),
            )
            .unwrap();
            println!(
                "replay {run}: {:.1} ms (scanned {} events)",
                ms(start),
                last_deep_scan()
            );
        }
        let start = Instant::now();
        let _ = full_fold(
            &store,
            json!({"project_id": "pa", "run_id": "run-700"}),
            None,
        );
        println!(
            "old replay (fold from seq 0, whole log): {:.1} ms",
            ms(start)
        );

        // Walk 20 consecutive deep pages below the retained tail.
        let oldest = {
            let state = projection.state.lock().unwrap();
            *state.projects["pa"].items.first_key_value().unwrap().0
        };
        let mut before = json!(oldest);
        let start = Instant::now();
        for _ in 0..20 {
            let page = call(
                &store,
                "activity.list",
                Some(json!({"project_id": "pa", "before_seq": before, "limit": 50})),
            )
            .unwrap();
            let page_start: Seq = serde_json::from_value(before).unwrap();
            let next: Seq = serde_json::from_value(page["next_before_seq"].clone()).unwrap();
            assert!(next < page_start);
            assert_eq!(page["items"].as_array().unwrap().len(), 50);
            before = json!(next);
        }
        println!("20 consecutive deep pages: {:.1} ms total", ms(start));

        // An unrelated live tick while a deep page is in flight.
        let store = Arc::new(store);
        let deep_store = store.clone();
        let deep = std::thread::spawn(move || {
            let start = Instant::now();
            for _ in 0..10 {
                call(
                    &deep_store,
                    "activity.list",
                    Some(json!({"project_id": "pa", "before_seq": "30000", "limit": 50})),
                )
                .unwrap();
            }
            start.elapsed()
        });
        let mut worst = Duration::ZERO;
        while !deep.is_finished() {
            let start = Instant::now();
            call(
                &store,
                "activity.updates",
                Some(json!({"project_id": "pb", "after_seq": last})),
            )
            .unwrap();
            worst = worst.max(start.elapsed());
        }
        let deep_total = deep.join().unwrap();
        let replay_store = store.clone();
        let replays = std::thread::spawn(move || {
            let start = Instant::now();
            for _ in 0..10 {
                call(
                    &replay_store,
                    "activity.replay",
                    Some(json!({"project_id": "pa", "run_id": "run-700"})),
                )
                .unwrap();
            }
            start.elapsed()
        });
        let mut replay_worst = Duration::ZERO;
        while !replays.is_finished() {
            let start = Instant::now();
            call(
                &store,
                "activity.updates",
                Some(json!({"project_id": "pb", "after_seq": last})),
            )
            .unwrap();
            replay_worst = replay_worst.max(start.elapsed());
        }
        let replay_total = replays.join().unwrap();
        println!(
            "updates during replays: worst {:.2} ms (10 replays took {:.1} ms)",
            replay_worst.as_secs_f64() * 1000.0,
            replay_total.as_secs_f64() * 1000.0
        );
        println!(
            "updates during deep pages: worst {:.2} ms (deep pages took {:.1} ms)",
            worst.as_secs_f64() * 1000.0,
            deep_total.as_secs_f64() * 1000.0
        );

        // Replay checkpoint memory across sessions.
        let mut state = ProjectionState::default();
        refresh(&store, &mut state).unwrap();
        for n in 0..MAX_RUN_REPLAYS {
            let run = format!("run-{}", 2 * n);
            let params = serde_json::from_value(
                json!({"project_id": "pa", "run_id": run, "seq": state.last}),
            )
            .unwrap();
            let start = Instant::now();
            replay_state(&store, &mut state, params).unwrap();
            println!(
                "replay session {n}: {:.1} ms; total checkpoint memory {:.1} MiB",
                ms(start),
                replay_checkpoint_bytes(&state).unwrap() as f64 / 1_048_576.0
            );
        }
        for fraction in [2u64, 4, 8] {
            let seq = Seq::new(state.last.get() / fraction).unwrap();
            let params = serde_json::from_value(
                json!({"project_id": "pa", "run_id": format!("run-{}", 2 * (MAX_RUN_REPLAYS - 1)), "seq": seq}),
            )
            .unwrap();
            let start = Instant::now();
            replay_state(&store, &mut state, params).unwrap();
            println!(
                "replay scrub back to seq {}: {:.1} ms",
                seq.get(),
                ms(start)
            );
        }
    }

    #[test]
    fn completion_checked_with_outside_checks_projects_as_finished_with_list() {
        let mut context = ProjectionContext::default();

        // 1. Distinct `done_with_outside_checks` verdict projects as finished with outside list,
        //    NOT "Completion checked — some work remains", and never carries the plain all_done stamp.
        let event = case(
            "WORKFLOW.COMPLETION.CHECKED",
            json!({
                "verdict": "done_with_outside_checks",
                "checks": [{"id": "tests", "ok": true}, {"id": "ask_completed", "ok": true}],
                "cannot_check_here": [{
                    "text": "Verify an in-place refresh in a subscribed calendar",
                    "dependency": "subscribed calendar",
                    "limitation": "not_installed",
                    "reason": "Requires a real third-party calendar app"
                }]
            }),
        );
        let projected = project_event(&mut context, &event).expect("projected");
        assert_eq!(projected.title, "Done — outside checks remain");
        assert!(!projected.done_stamp);
        let detail = projected.detail.as_deref().unwrap_or_default();
        assert!(
            detail.contains("Verify an in-place refresh in a subscribed calendar")
                && detail.contains("subscribed calendar")
                && detail.contains("Requires a real third-party calendar app"),
            "detail must list outside checks: {detail}"
        );

        // 2. Legacy `all_done` event that carries `cannot_check_here` also projects as
        //    "Done — outside checks remain" with the outside-check list.
        let legacy = case(
            "WORKFLOW.COMPLETION.CHECKED",
            json!({
                "verdict": "all_done",
                "checks": [{"id": "tests", "ok": true}],
                "cannot_check_here": [{
                    "text": "Verify PayPal checkout completes",
                    "dependency": "PayPal",
                    "limitation": "no_account_or_credentials",
                    "reason": "No PayPal credentials here"
                }]
            }),
        );
        let projected_legacy = project_event(&mut context, &legacy).expect("projected");
        assert_eq!(projected_legacy.title, "Done — outside checks remain");
        assert!(!projected_legacy.done_stamp);
        let legacy_detail = projected_legacy.detail.as_deref().unwrap_or_default();
        assert!(
            legacy_detail.contains("Verify PayPal checkout completes")
                && legacy_detail.contains("PayPal")
                && legacy_detail.contains("No PayPal credentials here"),
            "legacy detail must list outside checks: {legacy_detail}"
        );
    }

    #[test]
    fn legacy_cost_record_projects_routed_owner_role_in_activity() {
        let mut context = ProjectionContext::default();
        let mut payload = usage();
        payload["role"] = json!("developer");
        payload["work_role"] = json!("architect");
        payload["routing_role"] = json!("planner");
        let projected =
            project_event(&mut context, &case("COST.TURN.RECORDED", payload)).expect("projected");
        assert_eq!(projected.agent_id.as_deref(), Some("architect"));
        assert_eq!(projected.agent_label.as_deref(), Some("Architect"));
    }

    mod decision_records;
}
