//! A loopback mock of `tamma-brain` for integration tests (feature `mock`).
//!
//! It is deliberately strict where the real server is: it verifies the bearer, every DPoP
//! proof (method, path, `ath`, time window, single-use `jti`, Ed25519 strict signature against
//! the registered device key), revocation, run-token freshness and child fan-in completion
//! proofs. Requests are bounded (16 KiB of headers, 256 KiB of body) before any parsing.
//!
//! Scenario for `workflow_id = "feature.v1"`:
//! 1. `start` → step 1 (`plan`) with all four `ExactCall` kinds and a brief containing the
//!    configured sentinel;
//! 2. `next-step` → `spawn_sub_workflows` with two depth-1 children;
//! 3. each child's `next-step` → `complete`;
//! 4. parent fan-in `next-step` carrying both `completion_proof`s → `complete`.
//!
//! `workflow_id = "provider_turn.v1"` gets one step carrying a single restricted
//! `ProviderTurn { allowed_tools: ["read"], max_turns: 3 }` and then `complete`.
//!
//! The start body is checked like a v1-only server (unknown fields, `protocol_version` among
//! them, are refused); v2 is negotiated with the `x-tamma-protocol-version: v2` header, which
//! [`MockBrain::set_v1_only`] makes the mock ignore.
//!
//! `workflow_id = "await-human.v1"` started with v2: `plan` → an
//! `await_human` question (`wait_id = "wait-1"`, options `approve` / `reject`) → after
//! `POST /v1/workflows/respond`, an `implement` step → `complete`. `"await-human-expire.v1"`
//! asks the same question with a 100 ms expiry: once it has passed, `/v1/workflows/events`
//! reports `run.human_wait_expired` and `run.finished` (the cell's own timer closed it).
//! `"await-human-child.v1"` / `"await-human-child-expire.v1"` run the `feature.v1` parent but
//! fan out to one child that asks (or lets expire) that question.
//! Every run records ids-only events readable through `POST /v1/workflows/events`.
//!
//! `POST /v1/workflows/cancel` ends a root or a child run (the owning seat may cancel either).
//! It is idempotent: a repeat cancel, or a cancel of a run that already ended, answers with
//! that run's terminal decision (`halt` for a cancelled run). A parent's cancel ends its open
//! children; a parent whose child ended without completing escalates `child_not_completed` at
//! its fan-in.
//!
//! Any other `workflow_id` gets one default-turn step (no `exact_calls`) and then `complete`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use ed25519_dalek::{Signature, VerifyingKey};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

use crate::device::{access_hash, b64d, now_ms, sha256_hex, DpopClaims};
use crate::protocol::{
    limits, ActionOutcome, AwaitHumanDirective, ChildOutcome, ChildRunSummary, Decision, ErrorCode,
    EscalationDirective, ExactCall, HumanWaitKind, ModelTier, NextStepRequest, ReceiptStatus,
    RespondRequest, Role, RunSummary, SpawnSubWorkflows, StepDirective, SubWorkflowSpawn,
    WaitOption, WorkflowCatalogEntry, WorkflowCatalogResponse, WorkflowCatalogTier, DPOP_HEADER,
    PROTOCOL_VERSION, PROTOCOL_VERSION_HEADER, PROTOCOL_VERSION_V2,
};

const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_SKEW_MS: u64 = 60_000;

/// The seat values the mock Brain currently accepts. Shared with
/// [`crate::mock_auth::MockAuthServer`] so freshly minted (or rotated) seats are honoured and
/// expired ones are rejected with `401`.
#[derive(Debug, Clone, Default)]
pub struct SeatLedger(Arc<Mutex<HashSet<String>>>);

impl SeatLedger {
    pub fn with(seat: &str) -> Self {
        let l = SeatLedger::default();
        l.allow(seat);
        l
    }

    pub fn allow(&self, seat: &str) {
        if let Ok(mut g) = self.0.lock() {
            g.insert(seat.to_owned());
        }
    }

    /// Stops accepting `seat` (simulates server-side expiry).
    pub fn revoke(&self, seat: &str) {
        if let Ok(mut g) = self.0.lock() {
            g.remove(seat);
        }
    }

    pub fn accepts(&self, seat: &str) -> bool {
        self.0.lock().map(|g| g.contains(seat)).unwrap_or(false)
    }
}

/// One request the mock received (method + path only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    pub method: String,
    pub path: String,
    pub status: u16,
}

#[derive(Debug, Default)]
struct RunState {
    token: String,
    counter: u32,
    parent: Option<String>,
    children: Vec<String>,
    phase: u8,
    scenario_full: bool,
    repeat_turn: bool,
    steps: VecDeque<StepDirective>,
    /// The installed playbook as the run started (see [`MockBrain::set_playbook`]).
    playbook: Vec<StepDirective>,
    /// How the playbook leaves its straight path (see [`MockBrain::set_playbook_routes`]).
    routes: PlaybookRoutes,
    /// Backward jumps so far, as the cell counts them (`loop_count`): bounds the repair rounds
    /// a delivery whose done checks failed gets.
    loop_count: u32,
    last_verify: Option<StepDirective>,
    last_sync: Option<StepDirective>,
    sync_loops: u8,
    repair_loops: u8,
    protocol_v2: bool,
    /// 0: no question; 1: asks after `plan`; 2: asks with a 100 ms expiry.
    human_scenario: u8,
    human_asked: bool,
    /// `(wait_id, expires_at_ms)` of the open wait.
    waiting: Option<(String, u64)>,
    /// Who may answer the open wait, saved with it as the cell saves it, and its options.
    wait_rule: (AnswerRule, Vec<WaitOption>),
    events: Vec<Value>,
    /// The cell lost the run's history: its events read back empty, marked incomplete.
    history_incomplete: bool,
    /// Parent only: the human scenario its children run.
    child_human: u8,
    /// `coding-child.v1`: the fan-out is one `desktop-coding` child with these labels.
    coding_child: Option<Vec<String>>,
    /// Run a `review` (`Role::Reviewer`) step after `fan-in` completes before finishing.
    review_after_fan_in: bool,
    /// The run's terminal decision once it ended (completed, cancelled, or escalated). A
    /// later cancel answers with it.
    ended: Option<Value>,
    /// Tokens the run held before its current one (see [`DevRun::spent`]).
    spent: Vec<String>,
    /// Optional `not_delivered` reason_code to emit on terminal `Complete` (Engine 9 test hook).
    not_delivered_reason: Option<String>,
    /// The decision (`{kind, body}`) the run was last given: what a resume gives back and what
    /// `/workflows/active` reports.
    current: Option<Value>,
    /// Waits the test scripted (see [`MockBrain::set_playbook_waits`]): `(after stage, wait)`.
    scripted_waits: VecDeque<(String, AwaitHumanDirective)>,
    /// The open wait is a scripted one: `respond` takes any choice and goes on with the
    /// playbook.
    scripted_open: bool,
    /// Lite: the wait the run's token was last given for, and when it opened (on the mock's
    /// Lite clock). A wait shown again keeps it: the token dies 48 hours after the wait opened.
    wait_opened: Option<(String, u64)>,
    /// The delivery step an open `action_needs_approval` wait runs again once approved, as
    /// the cell runs the stage again with its action approved.
    approve_again: Option<StepDirective>,
}

impl RunState {
    fn event(&mut self, mut e: Value) {
        let seq = self.events.len() as u64 + 1;
        e["seq"] = json!(seq);
        e["at_ms"] = json!(now_ms());
        self.events.push(e);
    }
}

#[derive(Debug, Default)]
struct State {
    seen: Vec<Seen>,
    devices: HashMap<String, VerifyingKey>,
    revoked: HashSet<String>,
    jtis: HashSet<String>,
    runs: HashMap<String, RunState>,
    next_run: u32,
    injected: VecDeque<(String, u16, ErrorCode)>,
    fan_in_verified: bool,
    receipts: Vec<Value>,
    request_bodies: Vec<Value>,
    request_paths: Vec<String>,
    request_headers: Vec<HashMap<String, String>>,
    playbooks: HashMap<String, VecDeque<StepDirective>>,
    /// Scripted waits per playbook (see [`MockBrain::set_playbook_waits`]).
    playbook_waits: HashMap<String, Vec<(String, AwaitHumanDirective)>>,
    /// Approvals come from flow versions without routes (see [`MockBrain::unrouted_flows`]).
    unrouted_flows: bool,
    routes: HashMap<String, PlaybookRoutes>,
    v1_only: bool,
    gh: GhMock,
    /// `desktop-requirements` runs (see [`requirements_next`]).
    req_runs: HashMap<String, ReqRun>,
    /// `run_context` of every v2 start, by run id.
    run_contexts: HashMap<String, Value>,
    /// The policy behind `desktop-debug` and `desktop-coding` (see [`DevPolicy`]).
    dev_policy: Option<Arc<dyn DevPolicy>>,
    dev_runs: HashMap<String, DevRun>,
    /// Workflows configured to spawn a `desktop-coding` child after `plan` and run `review`
    /// (`Role::Reviewer`) after `fan-in`.
    coding_child_workflows: HashSet<String>,
    /// Optional explicit playbook catalog served by `GET /v1/lite/workflows/catalog` and
    /// `GET /v1/workflows/catalog`. `None` uses the default built-in test catalog.
    catalog_entries: Option<Vec<WorkflowCatalogEntry>>,
    /// Optional explicit playbook catalog served only by `GET /v1/workflows/catalog` (overrides
    /// `catalog_entries` on the Full catalog path so tests can serve an empty or distinct Full
    /// catalog alongside Lite).
    full_catalog_entries: Option<Vec<WorkflowCatalogEntry>>,
    /// When `true`, `GET /v1/lite/workflows/catalog` and `/v1/workflows/catalog` return 404.
    catalog_not_found: bool,
    /// When `true`, only `GET /v1/workflows/catalog` returns 404 (mirrors Hetzner before follow-up).
    full_catalog_not_found: bool,
    /// Per-workflow overrides for `StartRunResponse.delivers_changes`.
    start_delivers_changes: HashMap<String, Option<bool>>,
    /// When `true`, `POST /workflows/start` replays the original response (including its `run_id`)
    /// whenever the same `client_request_id` is sent again.
    idempotent_start_replay: bool,
    /// Cached `StartRunResponse` per `client_request_id` when `idempotent_start_replay` is enabled.
    start_responses_by_client_request_id: HashMap<String, Value>,
    /// Stages whose next `next-step` is never answered and never seen (see
    /// [`MockBrain::hold_next_step`]).
    held_stages: HashSet<String>,
    /// How many `next-step` requests were held.
    held_hits: usize,
    /// How a generic run's next answered wait ends it instead of going on (see
    /// [`MockBrain::end_on_answer`]).
    end_on_answer: Option<String>,
    /// `await-human.v1`'s question has no deadline (`expires_at_ms: 0`).
    waits_without_deadline: bool,
    /// The seat is on Tamma AI Lite (see [`MockBrain::lite`]).
    lite: bool,
    /// Engine 21: a resume of a finished run answers with its ending, with `ended_by_cell`
    /// when this is `Some(true)` (see [`MockBrain::answer_resumes_with_endings`]).
    endings_on_resume: Option<bool>,
    /// Live runs `/workflows/active` leaves out (see [`MockBrain::unlist`]).
    unlisted: HashSet<String>,
    /// How far the test moved the Lite clock past the real one.
    lite_clock_ms: u64,
    /// Lite: the reply a resume of a run not at a wait gave, by the token it was sent with,
    /// so a repeat replays it.
    lite_replies: HashMap<String, Value>,
}

/// How the cell's compiled workflow leaves the playbook's straight path, as far as the mock
/// follows it (see [`MockBrain::set_playbook_routes`]).
#[derive(Debug, Clone, Default)]
struct PlaybookRoutes {
    /// Each verify stage that sends a failed verification back by `goto`, and where to.
    on_fail: Vec<(String, String)>,
    /// The workflow's `limits.max_loops`.
    max_loops: u32,
}

/// The GitHub App routes' state (see [`MockBrain::github_ticket`] and friends).
#[derive(Debug, Default)]
struct GhMock {
    /// Installations linked to the tenant.
    linked: Vec<u64>,
    /// Repositories each installation may bind.
    repos: HashMap<u64, Vec<u64>>,
    /// One-time tickets waiting for confirmation.
    pending: HashMap<String, (u64, Vec<u64>)>,
    /// `port` of each `/install` call (`None` without one).
    install_ports: Vec<Option<u16>>,
    bindings: HashSet<(u64, u64)>,
    queue: VecDeque<Value>,
    next_seq: u64,
    /// A gap is reported until a cursor at or past this seq acknowledges it.
    gap_through: Option<u64>,
    /// The cursor each `GET /v2/events` acknowledged.
    acks: Vec<u64>,
    /// Routes answered only after this many milliseconds.
    delays: HashMap<String, u64>,
}

/// Running mock server.
#[derive(Debug)]
pub struct MockBrain {
    addr: SocketAddr,
    state: Arc<Mutex<State>>,
    stop: CancellationToken,
    ledger: SeatLedger,
}

#[derive(Clone)]
struct Ctx {
    ledger: SeatLedger,
    marker: Arc<String>,
    state: Arc<Mutex<State>>,
}

impl MockBrain {
    /// Starts on `127.0.0.1:0`. `expected_seat` is the only accepted seat value; `marker`
    /// is embedded in every `compiled_brief` (disk-forensics sentinel).
    pub async fn start(expected_seat: &str, marker: &str) -> std::io::Result<Self> {
        Self::start_with_ledger(SeatLedger::with(expected_seat), marker).await
    }

    /// Starts with a shared seat ledger (see [`SeatLedger`]).
    pub async fn start_with_ledger(ledger: SeatLedger, marker: &str) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let state = Arc::new(Mutex::new(State::default()));
        let stop = CancellationToken::new();
        let ctx = Ctx {
            ledger: ledger.clone(),
            marker: Arc::new(marker.to_owned()),
            state: state.clone(),
        };
        let token = stop.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = token.cancelled() => break,
                    accepted = listener.accept() => {
                        if let Ok((stream, _)) = accepted {
                            let ctx = ctx.clone();
                            tokio::spawn(async move { let _ = serve(stream, ctx).await; });
                        }
                    }
                }
            }
        });
        Ok(MockBrain {
            addr,
            state,
            stop,
            ledger,
        })
    }

    /// `http://127.0.0.1:<port>`.
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// The seat values this mock accepts.
    pub fn ledger(&self) -> &SeatLedger {
        &self.ledger
    }

    /// Every request received so far.
    pub fn seen(&self) -> Vec<Seen> {
        self.state
            .lock()
            .map(|s| s.seen.clone())
            .unwrap_or_default()
    }

    /// Install a playbook's wire-level directives for a daemon integration test.
    pub fn set_playbook(&self, id: &str, stages: Vec<(&str, Role, Vec<ExactCall>)>, marker: &str) {
        let steps = stages
            .into_iter()
            .enumerate()
            .map(|(i, (stage, role, calls))| directive(marker, i as u32 + 1, stage, role, calls))
            .collect();
        self.state
            .lock()
            .expect("mock state")
            .playbooks
            .insert(id.into(), steps);
    }

    /// Configures the entries returned by `GET /v1/lite/workflows/catalog` and
    /// `GET /v1/workflows/catalog`.
    pub fn set_catalog(&self, entries: Vec<WorkflowCatalogEntry>) {
        self.state.lock().expect("mock state").catalog_entries = Some(entries);
    }

    /// Configures the entries returned only by `GET /v1/workflows/catalog` (Full).
    pub fn set_full_catalog(&self, entries: Vec<WorkflowCatalogEntry>) {
        self.state.lock().expect("mock state").full_catalog_entries = Some(entries);
    }

    /// Makes both catalog endpoints return `404 Not Found`.
    pub fn set_catalog_not_found(&self, not_found: bool) {
        self.state.lock().expect("mock state").catalog_not_found = not_found;
    }

    /// Makes `GET /v1/workflows/catalog` return `404 Not Found` while keeping Lite catalog on.
    pub fn set_full_catalog_not_found(&self, not_found: bool) {
        self.state
            .lock()
            .expect("mock state")
            .full_catalog_not_found = not_found;
    }

    /// Overrides `StartRunResponse.delivers_changes` for `workflow_id`.
    pub fn set_start_delivers_changes(&self, workflow_id: &str, delivers_changes: Option<bool>) {
        self.state
            .lock()
            .expect("mock state")
            .start_delivers_changes
            .insert(workflow_id.to_owned(), delivers_changes);
    }

    /// Makes `/workflows/start` replay the original `StartRunResponse` (same `run_id`) when a
    /// client reuses an earlier `client_request_id`, matching an idempotent Brain gateway.
    pub fn enable_idempotent_start_replay(&self) {
        self.state
            .lock()
            .expect("mock state")
            .idempotent_start_replay = true;
    }

    /// Install custom [`StepDirective`]s for a playbook (e.g. D15-2 `review_vote` /
    /// `output_schema` and D15-2b `labels.write` Brain-supplied `labels`).
    pub fn set_playbook_directives(&self, id: &str, steps: Vec<StepDirective>) {
        self.state
            .lock()
            .expect("mock state")
            .playbooks
            .insert(id.into(), steps.into());
    }

    /// Script waits for a playbook: after the receipt of stage `after`, the run asks `wait`
    /// as given (its `expires_at_ms`, `question_fill`, `questions_from` and `reads_stages`
    /// untouched; `expires_at_ms: 0` never expires). `/respond` takes any choice the cell's
    /// answer rule allows, or an Engine 9 `answer_not_shown` (`answered_by: auto` with a
    /// `reason_code` and no choice), and goes on with the playbook's next step, or completes
    /// the run.
    pub fn set_playbook_waits(&self, id: &str, waits: Vec<(&str, AwaitHumanDirective)>) {
        self.state
            .lock()
            .expect("mock state")
            .playbook_waits
            .insert(
                id.into(),
                waits
                    .into_iter()
                    .map(|(after, w)| (after.to_owned(), w))
                    .collect(),
            );
    }

    /// Approvals from now on come from flow versions without routes, in runs the client
    /// started: the cell then refuses only an automatic `approve` (`CatalogAnswerRules.Unrouted`).
    pub fn unrouted_flows(&self) {
        self.state.lock().expect("mock state").unrouted_flows = true;
    }

    /// Install where a playbook's verify stages send a failure (`verify` → `repair` in
    /// `issue-to-pr`, `check` → `fix` in `bugfix-fast`) and its `max_loops`. A delivery whose
    /// done checks failed is routed by these, as the cell routes it; a playbook without them
    /// treats that failure as any other failed delivery.
    pub fn set_playbook_routes(&self, id: &str, on_fail: &[(&str, &str)], max_loops: u32) {
        let routes = PlaybookRoutes {
            on_fail: on_fail
                .iter()
                .map(|(v, t)| ((*v).to_owned(), (*t).to_owned()))
                .collect(),
            max_loops,
        };
        self.state
            .lock()
            .expect("mock state")
            .routes
            .insert(id.into(), routes);
    }

    /// Mark a workflow id (such as `"issue-to-pr"`) as spawning a `desktop-coding` child after
    /// its initial `plan` step, then running a `review` (`Role::Reviewer`) step after fan-in.
    pub fn enable_coding_child_with_review(&self, workflow_id: &str) {
        self.state
            .lock()
            .expect("mock state")
            .coding_child_workflows
            .insert(workflow_id.into());
    }

    pub fn request_count(&self) -> usize {
        self.state.lock().map(|s| s.seen.len()).unwrap_or(0)
    }

    pub fn count(&self, path: &str) -> usize {
        self.seen().iter().filter(|s| s.path == path).count()
    }

    /// Whether the parent fan-in arrived with valid completion proofs for every child.
    pub fn fan_in_verified(&self) -> bool {
        self.state
            .lock()
            .map(|s| s.fan_in_verified)
            .unwrap_or(false)
    }

    pub fn orc_calls(&self) -> u32 {
        self.count("/v1/orc/decide") as u32
    }

    /// Workflow API JSON bodies, excluding authentication headers.
    pub fn request_bodies(&self) -> Vec<Value> {
        self.state
            .lock()
            .map(|s| s.request_bodies.clone())
            .unwrap_or_default()
    }

    /// Workflow API requests as `(path, JSON body)`, excluding authentication headers.
    pub fn requests(&self) -> Vec<(String, Value)> {
        self.state
            .lock()
            .map(|s| {
                s.request_paths
                    .iter()
                    .cloned()
                    .zip(s.request_bodies.iter().cloned())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Workflow API request headers alongside paths (excluding authorization/DPoP secrets).
    pub fn request_headers(&self) -> Vec<(String, HashMap<String, String>)> {
        self.state
            .lock()
            .map(|s| {
                s.request_paths
                    .iter()
                    .cloned()
                    .zip(s.request_headers.iter().cloned())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The `run_context` a v2 run started with.
    pub fn run_context(&self, run_id: &str) -> Option<Value> {
        let s = self.state.lock().ok()?;
        s.run_contexts
            .get(run_id)
            .cloned()
            .or_else(|| s.req_runs.get(run_id).map(|r| r.context.clone()))
    }

    /// The ids of the `desktop-requirements` runs started so far.
    pub fn requirements_runs(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .state
            .lock()
            .map(|s| s.req_runs.keys().cloned().collect())
            .unwrap_or_default();
        ids.sort();
        ids
    }

    /// Whether a `desktop-requirements` run has ended on the server (approved, escalated or
    /// cancelled).
    pub fn requirements_run_ended(&self, run_id: &str) -> bool {
        self.state
            .lock()
            .is_ok_and(|s| s.req_runs.get(run_id).is_some_and(|r| r.finished))
    }

    /// Appends an event to a run's log (a test cell can misbehave this way).
    pub fn push_event(&self, run_id: &str, event: Value) {
        if let Ok(mut s) = self.state.lock() {
            if let Some(r) = s.runs.get_mut(run_id) {
                r.event(event);
            }
        }
    }

    /// A run's recorded events.
    pub fn events(&self, run_id: &str) -> Vec<Value> {
        self.state
            .lock()
            .ok()
            .and_then(|s| s.runs.get(run_id).map(|r| r.events.clone()))
            .unwrap_or_default()
    }

    /// Behave like a Brain before protocol v2: the version header is ignored.
    pub fn set_v1_only(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.v1_only = true;
        }
    }

    /// Every step receipt received (as JSON), for shape assertions.
    pub fn receipts(&self) -> Vec<Value> {
        self.state
            .lock()
            .map(|s| s.receipts.clone())
            .unwrap_or_default()
    }

    /// The next request to `path` fails with `status` / `code` (queued, one per call). A
    /// `status` of `200` answers a body no client can read (`code` is then unused).
    pub fn inject(&self, path: &str, status: u16, code: ErrorCode) {
        if let Ok(mut s) = self.state.lock() {
            s.injected.push_back((path.to_owned(), status, code));
        }
    }

    pub fn stop(&self) {
        self.stop.cancel();
    }

    fn gh<T>(&self, f: impl FnOnce(&mut GhMock) -> T) -> T {
        let mut st = self.state.lock().expect("mock state");
        f(&mut st.gh)
    }

    /// Lets `installation_id` bind `repo_ids` (as if the app were installed on them).
    pub fn github_allow(&self, installation_id: u64, repo_ids: &[u64]) {
        self.gh(|g| {
            g.repos.insert(installation_id, repo_ids.to_vec());
        });
    }

    /// Links `installation_id` to the tenant (as if another seat had connected it).
    pub fn github_link(&self, installation_id: u64) {
        self.gh(|g| g.linked.push(installation_id));
    }

    /// Simulates the GitHub callback: a verified install waiting behind a one-time ticket.
    pub fn github_ticket(&self, installation_id: u64, repo_ids: &[u64]) -> String {
        let n = self.gh(|g| g.pending.len() + 1);
        let ticket = format!("TKT{n:02}-ABCDE");
        self.gh(|g| {
            g.repos.insert(installation_id, repo_ids.to_vec());
            g.pending
                .insert(ticket.clone(), (installation_id, repo_ids.to_vec()));
        });
        ticket
    }

    /// The `port` of every `/install` call so far.
    pub fn github_install_ports(&self) -> Vec<Option<u16>> {
        self.gh(|g| g.install_ports.clone())
    }

    /// Current `(installation_id, repo_id)` bindings.
    pub fn github_bindings(&self) -> Vec<(u64, u64)> {
        let mut v: Vec<_> = self.gh(|g| g.bindings.iter().copied().collect());
        v.sort_unstable();
        v
    }

    /// Queues an event (its `seq` is assigned here) and returns the seq.
    pub fn github_push(&self, mut event: Value) -> u64 {
        self.gh(|g| {
            g.next_seq += 1;
            event["seq"] = json!(g.next_seq.to_string());
            g.queue.push_back(event);
            g.next_seq
        })
    }

    /// Drops every queued event and reports a gap (queue overflow).
    pub fn github_drop_queue(&self) {
        self.gh(|g| {
            g.queue.clear();
            g.gap_through = Some(g.next_seq);
        });
    }

    /// Answers `path` (without its query) only after `ms` milliseconds.
    pub fn github_delay(&self, path: &str, ms: u64) {
        self.gh(|g| {
            g.delays.insert(path.to_owned(), ms);
        });
    }

    /// Events still waiting (not acknowledged).
    pub fn github_queue_len(&self) -> usize {
        self.gh(|g| g.queue.len())
    }

    /// The cursor each events request acknowledged, in order.
    pub fn github_acks(&self) -> Vec<u64> {
        self.gh(|g| g.acks.clone())
    }

    /// The next `next-step` for `stage_id` is held: never answered, and the mock does nothing
    /// with it (a receipt lost on its way, as when Tamma stops while sending it).
    pub fn hold_next_step(&self, stage_id: &str) {
        if let Ok(mut s) = self.state.lock() {
            s.held_stages.insert(stage_id.to_owned());
        }
    }

    /// Every open wait expires now, as the cell's timer closes it at its deadline.
    pub fn expire_waits(&self) {
        if let Ok(mut s) = self.state.lock() {
            for r in s.runs.values_mut() {
                if let Some((_, expires)) = r.waiting.as_mut() {
                    *expires = 1;
                }
            }
        }
    }

    /// The next answer to a generic run's wait ends the run: `escalate` (the cell escalates
    /// it) or `halt` (the cell halts it), instead of going on to `implement`.
    pub fn end_on_answer(&self, how: &str) {
        if let Ok(mut s) = self.state.lock() {
            s.end_on_answer = Some(how.to_owned());
        }
    }

    /// `await-human.v1`'s question has no deadline from now on: only a person may answer it.
    pub fn waits_without_deadline(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.waits_without_deadline = true;
        }
    }

    /// The seat is on Tamma AI Lite (tamma-brain #113): there is no `/workflows/active` list
    /// (404), and `respond {run_token, resume_state}` at a question or approval gives the same
    /// wait back with the token it was sent with, caches nothing and records no event. A token
    /// the run moved on from is `409 stale_step`; a token dies 48 hours after its wait opened
    /// (`401 run_token_expired`), a wait shown again not renewing it. A run not at a wait gets
    /// its step again with a higher step sequence, cached: a repeat replays it.
    pub fn lite(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.lite = true;
        }
    }

    /// `/workflows/active` leaves out `run_id` while it is still live, as the gateway drops a
    /// run it cannot read (tamma-brain #115).
    pub fn unlist(&self, run_id: &str) {
        if let Ok(mut s) = self.state.lock() {
            s.unlisted.insert(run_id.to_owned());
        }
    }

    /// Moves the Lite clock on by `ms` (see [`Self::lite`]).
    pub fn advance_lite_clock(&self, ms: u64) {
        if let Ok(mut s) = self.state.lock() {
            s.lite_clock_ms += ms;
        }
    }

    /// Ends `run_id` as [`Self::expire_run`] does, and loses its history: its events read back
    /// empty with `history_incomplete`, so nothing says how it ended.
    pub fn expire_run_losing_history(&self, run_id: &str) {
        self.expire_run(run_id);
        self.lose_history(run_id);
    }

    /// The cell loses `run_id`'s history, and nothing else: its events read back empty with
    /// `history_incomplete`; the run goes on as it was.
    pub fn lose_history(&self, run_id: &str) {
        if let Ok(mut s) = self.state.lock() {
            if let Some(r) = s.runs.get_mut(run_id) {
                r.events.clear();
                r.history_incomplete = true;
            }
        }
    }

    /// The cell is on engine 21 (tamma #874): a resume of a finished run answers `200` with
    /// how it ended instead of `409 instance_finished`, marked `ended_by_cell` when `by_cell`.
    pub fn answer_resumes_with_endings(&self, by_cell: bool) {
        if let Ok(mut s) = self.state.lock() {
            s.endings_on_resume = Some(by_cell);
        }
    }

    /// `run_id` completes on the cell now, as a receipt Tamma sent before it stopped would
    /// have completed it: it is listed no more.
    pub fn complete_run(&self, run_id: &str) {
        if let Ok(mut s) = self.state.lock() {
            if let Some(r) = s.runs.get_mut(run_id) {
                r.waiting = None;
                r.event(json!({"kind": "run.finished", "outcome": "completed"}));
                r.current = Some(json!({"kind": "complete", "body": {
                    "run_id": run_id, "steps_executed": 1,
                    "receipt_chain_hash": "c".repeat(64)}}));
            }
        }
    }

    /// `run_id` runs past its time limit now: the cell ends it (`run.finished` with outcome
    /// `run_expired`) and lists it no more.
    pub fn expire_run(&self, run_id: &str) {
        if let Ok(mut s) = self.state.lock() {
            if let Some(r) = s.runs.get_mut(run_id) {
                r.waiting = None;
                r.event(json!({"kind": "run.finished", "outcome": "run_expired"}));
                r.current = Some(json!({"kind": "halt",
                    "body": {"code": "run_expired", "message": "The run expired."}}));
            }
        }
    }

    /// How many `next-step` requests were held (see [`Self::hold_next_step`]).
    pub fn held_hits(&self) -> usize {
        self.state.lock().map(|s| s.held_hits).unwrap_or(0)
    }

    /// The `run.resumed` events of `run_id` that a `resume_state` resume recorded.
    pub fn resumes(&self, run_id: &str) -> usize {
        self.events(run_id)
            .iter()
            .filter(|e| e["kind"] == "run.resumed" && e["reason_code"].is_string())
            .count()
    }
}

impl Drop for MockBrain {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

pub(crate) struct Request {
    pub method: String,
    pub path: String,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

/// Reads one bounded HTTP/1.1 request (16 KiB of headers, `MAX_BODY_BYTES` of body).
pub(crate) async fn read_request(stream: &mut TcpStream) -> std::io::Result<Option<Request>> {
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if buf.len() > MAX_HEADER_BYTES {
            return Ok(None);
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split(' ');
    let method = first.next().unwrap_or_default().to_owned();
    let path = first.next().unwrap_or_default().to_owned();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    let len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if len > limits::MAX_BODY_BYTES {
        return Ok(None);
    }
    let mut body = buf[header_end + 4..].to_vec();
    while body.len() < len {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(len);
    Ok(Some(Request {
        method,
        path,
        headers,
        body,
    }))
}

async fn serve(mut stream: TcpStream, ctx: Ctx) -> std::io::Result<()> {
    let Some(req) = read_request(&mut stream).await? else {
        return Ok(());
    };
    let delay = ctx.state.lock().ok().and_then(|s| {
        s.gh.delays
            .get(req.path.split('?').next().unwrap_or_default())
            .copied()
    });
    if let Some(ms) = delay {
        tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
    }
    if req.path == "/v1/workflows/next-step" {
        let stage = serde_json::from_slice::<Value>(&req.body)
            .ok()
            .and_then(|b| b["stage_id"].as_str().map(str::to_owned));
        let held = ctx.state.lock().is_ok_and(|mut s| {
            let held = stage.is_some_and(|st| s.held_stages.remove(&st));
            if held {
                s.held_hits += 1;
            }
            held
        });
        if held {
            // Never answered and never handled: the caller gives up (or stops) with no answer.
            // Bounded, so a test that fails while one is held still ends.
            tokio::time::sleep(std::time::Duration::from_secs(120)).await;
            return Ok(());
        }
    }
    let (mut status, mut body, resp_etag) = handle_with_headers(&ctx, &req);
    if status == 200 && req.method == "GET" && req.path.starts_with("/v2/events") {
        // Long-poll: hold until something is queued or `wait` runs out.
        let wait = query_u64(&req.path, "wait").unwrap_or(30).min(55);
        let cursor = query_u64(&req.path, "cursor").unwrap_or(0);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(wait);
        while body["events"].as_array().is_some_and(Vec::is_empty)
            && body["gap"] != json!(true)
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            if let Ok(mut st) = ctx.state.lock() {
                (status, body) = gh_read(&mut st.gh, cursor, false);
            }
        }
    }
    if let Ok(mut s) = ctx.state.lock() {
        s.seen.push(Seen {
            method: req.method.clone(),
            path: req.path.clone(),
            status,
        });
    }
    let etag_hdr = resp_etag
        .map(|t| format!("etag: {t}\r\n"))
        .unwrap_or_default();
    let reply = if status == 304 {
        format!(
            "HTTP/1.1 304 Not Modified\r\n{etag_hdr}content-length: 0\r\nconnection: close\r\n\r\n"
        )
    } else {
        let text = body.to_string();
        format!(
            "HTTP/1.1 {status} MOCK\r\ncontent-type: application/json\r\n{etag_hdr}content-length: {}\r\nconnection: close\r\n\r\n{text}",
            text.len()
        )
    };
    stream.write_all(reply.as_bytes()).await?;
    stream.shutdown().await
}

fn default_catalog_entries(tier: WorkflowCatalogTier) -> Vec<WorkflowCatalogEntry> {
    let mut entries = vec![
        WorkflowCatalogEntry {
            id: "bugfix-fast".into(),
            title: "Bugfix fast".into(),
            description: Some("Focused repair for a bug or regression".into()),
            workflow_version: Some("2.0.0".into()),
            tier,
            delivers_changes: true,
            roles: vec![Role::Developer, Role::Tester, Role::Reviewer],
            available: true,
            unavailable_reason: None,
        },
        WorkflowCatalogEntry {
            id: "issue-to-pr".into(),
            title: "Issue to pull request".into(),
            description: Some("Plan, implement, verify, and open a pull request".into()),
            workflow_version: Some("2.0.0".into()),
            tier,
            delivers_changes: true,
            roles: vec![
                Role::Architect,
                Role::Developer,
                Role::Tester,
                Role::Reviewer,
            ],
            available: true,
            unavailable_reason: None,
        },
    ];
    if tier == WorkflowCatalogTier::Full {
        entries.push(WorkflowCatalogEntry {
            id: "parallel-feature".into(),
            title: "Parallel feature".into(),
            description: Some("Independent feature tasks worked in parallel".into()),
            workflow_version: Some("2.0.0".into()),
            tier,
            delivers_changes: true,
            roles: vec![
                Role::Architect,
                Role::Developer,
                Role::Tester,
                Role::Reviewer,
            ],
            available: true,
            unavailable_reason: None,
        });
    }
    entries.sort_by(|a, b| a.id.cmp(&b.id));
    entries
}

fn handle_with_headers(ctx: &Ctx, req: &Request) -> (u16, Value, Option<String>) {
    if req.method == "GET"
        && matches!(
            req.path.as_str(),
            "/v1/workflows/catalog" | "/v1/lite/workflows/catalog"
        )
    {
        let Ok(mut st) = ctx.state.lock() else {
            let (s, b) = err(500, ErrorCode::Internal, "poisoned");
            return (s, b, None);
        };
        if let Some(i) = st.injected.iter().position(|(p, _, _)| *p == req.path) {
            if let Some((_, status, code)) = st.injected.remove(i) {
                let (s, b) = err(status, code, "injected");
                return (s, b, None);
            }
        }
        let auth = req
            .headers
            .get("authorization")
            .cloned()
            .unwrap_or_default();
        let bearer = match auth.strip_prefix("Bearer ") {
            Some(b) if ctx.ledger.accepts(b) => b.to_owned(),
            _ => {
                let (s, b) = err(401, ErrorCode::Unauthorized, "invalid bearer");
                return (s, b, None);
            }
        };
        st.request_bodies.push(Value::Null);
        st.request_paths.push(req.path.clone());
        st.request_headers.push(
            req.headers
                .iter()
                .filter(|(k, _)| k.as_str() != "authorization" && k.as_str() != DPOP_HEADER)
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        );
        let proof = req.headers.get(DPOP_HEADER).cloned().unwrap_or_default();
        if let Err((s, b)) = verify_proof(&mut st, &proof, "GET", &req.path, &bearer, None) {
            return (s, b, None);
        }
        if st.catalog_not_found
            || (req.path == "/v1/workflows/catalog" && st.full_catalog_not_found)
        {
            let (s, b) = err(404, ErrorCode::NotFound, "catalog not available");
            return (s, b, None);
        }
        let tier = if req.path == "/v1/lite/workflows/catalog" {
            WorkflowCatalogTier::Lite
        } else {
            WorkflowCatalogTier::Full
        };
        let mut entries = if tier == WorkflowCatalogTier::Full {
            st.full_catalog_entries
                .clone()
                .or_else(|| st.catalog_entries.clone())
                .unwrap_or_else(|| default_catalog_entries(tier))
        } else {
            st.catalog_entries
                .clone()
                .unwrap_or_else(|| default_catalog_entries(tier))
        };
        entries.sort_by(|a, b| a.id.cmp(&b.id));
        let pack_version = if entries.is_empty() && tier == WorkflowCatalogTier::Full {
            None
        } else if tier == WorkflowCatalogTier::Lite {
            Some("reference@2.0.0".to_owned())
        } else {
            Some("tamma-elsa@1.0.0".to_owned())
        };
        let catalog = WorkflowCatalogResponse {
            protocol_version: PROTOCOL_VERSION_V2.to_owned(),
            pack_version,
            workflows: entries,
        };
        let value = serde_json::to_value(&catalog).unwrap_or_default();
        let etag = format!("\"{}\"", &sha256_hex(value.to_string().as_bytes())[..16]);
        if req.headers.get("if-none-match").map(String::as_str) == Some(etag.as_str()) {
            return (304, Value::Null, Some(etag));
        }
        return (200, value, Some(etag));
    }
    let (status, body) = handle(ctx, req);
    (status, body, None)
}

fn err(status: u16, code: ErrorCode, message: &str) -> (u16, Value) {
    (status, json!({"code": code, "message": message}))
}

fn handle(ctx: &Ctx, req: &Request) -> (u16, Value) {
    if req.method == "GET" && req.path == "/healthz" {
        return (200, json!({"status": "ok"}));
    }
    if req.path.starts_with("/v2/") {
        return gh_handle(ctx, req);
    }
    if req.method != "POST" {
        return err(404, ErrorCode::NotFound, "route");
    }
    let Ok(mut st) = ctx.state.lock() else {
        return err(500, ErrorCode::Internal, "poisoned");
    };
    if let Some(i) = st.injected.iter().position(|(p, _, _)| *p == req.path) {
        if let Some((_, status, code)) = st.injected.remove(i) {
            if status == 200 {
                return (200, json!({"unreadable": true}));
            }
            return err(status, code, "injected");
        }
    }
    let auth = req
        .headers
        .get("authorization")
        .cloned()
        .unwrap_or_default();
    let bearer = match auth.strip_prefix("Bearer ") {
        Some(b) if ctx.ledger.accepts(b) => b.to_owned(),
        _ => return err(401, ErrorCode::Unauthorized, "invalid bearer"),
    };
    let body: Value = match serde_json::from_slice(&req.body) {
        Ok(v) => v,
        Err(_) => return err(400, ErrorCode::BadRequest, "malformed json"),
    };
    st.request_bodies.push(body.clone());
    st.request_paths.push(req.path.clone());
    st.request_headers.push(
        req.headers
            .iter()
            .filter(|(k, _)| k.as_str() != "authorization" && k.as_str() != DPOP_HEADER)
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    );
    let proof = req.headers.get(DPOP_HEADER).cloned().unwrap_or_default();
    // The explicit-Lite paths are served like the ordinary ones here; the proof still has to
    // name the path it was sent to (the choice is signed).
    let register_key = if matches!(
        req.path.as_str(),
        "/v1/devices/register" | "/v1/lite/devices/register"
    ) {
        let raw = body["public_key"]
            .as_str()
            .and_then(b64d)
            .and_then(|b| <[u8; 32]>::try_from(b).ok());
        match raw.and_then(|r| VerifyingKey::from_bytes(&r).ok()) {
            Some(k) => Some(k),
            None => return err(400, ErrorCode::BadRequest, "public_key"),
        }
    } else {
        None
    };
    let claims = match verify_proof(&mut st, &proof, "POST", &req.path, &bearer, register_key) {
        Ok(c) => c,
        Err(e) => return e,
    };
    match req.path.as_str() {
        "/v1/devices/register" | "/v1/lite/devices/register" => {
            let Some(k) = register_key else {
                return err(400, ErrorCode::BadRequest, "public_key");
            };
            if body["device_id"].as_str() != Some(claims.device_id.as_str()) {
                return err(401, ErrorCode::Unauthorized, "invalid dpop proof");
            }
            if st.revoked.contains(&claims.device_id) {
                return err(403, ErrorCode::Forbidden, "device has been revoked");
            }
            st.devices.insert(claims.device_id.clone(), k);
            (
                201,
                json!({
                    "device_id": claims.device_id,
                    "key_thumbprint": crate::device::key_thumbprint(&k),
                    "registered_at_ms": now_ms(),
                }),
            )
        }
        "/v1/devices/revoke" => {
            let Some(target) = body["device_id"].as_str() else {
                return err(400, ErrorCode::BadRequest, "device_id");
            };
            let revoked = st.devices.remove(target).is_some();
            if revoked {
                st.revoked.insert(target.to_owned());
            }
            (200, json!({"revoked": revoked}))
        }
        "/v1/workflows/start" | "/v1/lite/workflows/start" => {
            let asked_v2 = req
                .headers
                .get(PROTOCOL_VERSION_HEADER)
                .is_some_and(|v| v == PROTOCOL_VERSION_V2);
            let out = start(ctx, &mut st, &body, asked_v2);
            record_current(&mut st, out)
        }
        "/v1/workflows/next-step" if req_run_of(&st, &body).is_some() => {
            requirements_next(ctx, &mut st, &body)
        }
        "/v1/workflows/respond" if req_run_of(&st, &body).is_some() => {
            requirements_respond(ctx, &mut st, &body)
        }
        "/v1/workflows/next-step" if dev_run_of(&st, &body).is_some() => {
            dev_next(ctx, &mut st, &body)
        }
        "/v1/workflows/respond" if dev_run_of(&st, &body).is_some() => {
            dev_respond(ctx, &mut st, &body)
        }
        "/v1/workflows/cancel" if dev_cancel_target(&st, &body).is_some() => {
            let id = dev_cancel_target(&st, &body).unwrap_or_default();
            dev_cancel(&mut st, &id)
        }
        "/v1/workflows/cancel" if cycle_run_of(&st, &body).is_some() => {
            let id = cycle_run_of(&st, &body).unwrap_or_default();
            cycle_cancel(&mut st, &id)
        }
        "/v1/workflows/next-step" => {
            let out = next_step(ctx, &mut st, &body);
            note_wait(&mut st, &out);
            record_current(&mut st, out)
        }
        "/v1/workflows/respond"
            if st.lite && body.get("resume_state").is_some_and(|v| !v.is_null()) =>
        {
            lite_resume(&mut st, &body)
        }
        "/v1/workflows/respond" if body.get("resume_state").is_some_and(|v| !v.is_null()) => {
            resume(&mut st, &body)
        }
        "/v1/workflows/respond" => {
            let out = respond(ctx, &mut st, &body);
            record_current(&mut st, out)
        }
        "/v1/workflows/active" if st.lite => err(404, ErrorCode::NotFound, "not found"),
        "/v1/workflows/active" => {
            let generic = generic_active(&mut st, &body);
            let (code, mut out) = requirements_active(&st, &body);
            if let Some(runs) = out["runs"].as_array_mut() {
                runs.extend(generic);
            }
            (code, out)
        }
        "/v1/workflows/cancel" => requirements_cancel(&mut st, &body),
        "/v1/workflows/events" => run_events(&mut st, &body),
        "/v1/workflows/evaluate" => {
            // Mirrors `BrainCellBridgeService.EvaluateAsync`: any kind other than `ambiguity`
            // requires a receipt before the cell looks up the instance.
            if body["kind"] != "ambiguity" && body.get("receipt").is_none_or(Value::is_null) {
                err(400, ErrorCode::BadRequest, "receipt_required")
            } else {
                (
                    200,
                    json!({"protocol_version": PROTOCOL_VERSION, "kind": body["kind"], "verdict": "pass",
                           "score": 0.9, "proceed_autonomously": true, "findings": []}),
                )
            }
        }
        _ => err(404, ErrorCode::NotFound, "route"),
    }
}

fn verify_proof(
    st: &mut State,
    proof: &str,
    method: &str,
    path: &str,
    bearer: &str,
    register_key: Option<VerifyingKey>,
) -> Result<DpopClaims, (u16, Value)> {
    let bad = || err(401, ErrorCode::Unauthorized, "invalid dpop proof");
    let (payload_b64, sig_b64) = proof.split_once('.').ok_or_else(bad)?;
    let claims: DpopClaims =
        serde_json::from_slice(&b64d(payload_b64).ok_or_else(bad)?).map_err(|_| bad())?;
    let sig: [u8; 64] = b64d(sig_b64)
        .ok_or_else(bad)?
        .try_into()
        .map_err(|_| bad())?;
    if !(16..=128).contains(&claims.jti.len())
        || claims.htm != method
        || claims.htu != path
        || claims.ath != access_hash(bearer)
    {
        return Err(bad());
    }
    if now_ms().abs_diff(claims.iat_ms) > MAX_SKEW_MS {
        return Err(err(
            401,
            ErrorCode::Unauthorized,
            "dpop proof outside time window",
        ));
    }
    if st.revoked.contains(&claims.device_id) && register_key.is_none() {
        return Err(err(401, ErrorCode::Unauthorized, "unknown device"));
    }
    let k = match register_key {
        Some(k) => k,
        None => *st
            .devices
            .get(&claims.device_id)
            .ok_or_else(|| err(401, ErrorCode::Unauthorized, "unknown device"))?,
    };
    k.verify_strict(payload_b64.as_bytes(), &Signature::from_bytes(&sig))
        .map_err(|_| bad())?;
    if !st
        .jtis
        .insert(format!("{}\0{}", claims.device_id, claims.jti))
    {
        return Err(err(403, ErrorCode::ReplayDetected, "replay"));
    }
    Ok(claims)
}

fn query_u64(target: &str, key: &str) -> Option<u64> {
    let (_, query) = target.split_once('?')?;
    query
        .split('&')
        .find_map(|kv| kv.strip_prefix(key)?.strip_prefix('='))
        .and_then(|v| v.parse().ok())
}

/// The GitHub App routes, strict like the gateway: seat bearer, a DPoP proof over the method
/// and the path without its query, and ids-only bodies.
fn gh_handle(ctx: &Ctx, req: &Request) -> (u16, Value) {
    let Ok(mut st) = ctx.state.lock() else {
        return err(500, ErrorCode::Internal, "poisoned");
    };
    let path = req.path.split('?').next().unwrap_or_default().to_owned();
    if let Some(i) = st.injected.iter().position(|(p, _, _)| *p == path) {
        if let Some((_, status, code)) = st.injected.remove(i) {
            return err(status, code, "injected");
        }
    }
    let auth = req
        .headers
        .get("authorization")
        .cloned()
        .unwrap_or_default();
    let bearer = match auth.strip_prefix("Bearer ") {
        Some(b) if ctx.ledger.accepts(b) => b.to_owned(),
        _ => return err(401, ErrorCode::Unauthorized, "invalid bearer"),
    };
    let proof = req.headers.get(DPOP_HEADER).cloned().unwrap_or_default();
    if let Err(e) = verify_proof(&mut st, &proof, &req.method, &path, &bearer, None) {
        return e;
    }
    let body: Value = if req.method == "POST" {
        match serde_json::from_slice(&req.body) {
            Ok(v) => v,
            Err(_) => return err(400, ErrorCode::BadRequest, "malformed json"),
        }
    } else {
        Value::Null
    };
    if req.method == "POST" {
        st.request_bodies.push(body.clone());
        st.request_paths.push(req.path.clone());
        st.request_headers.push(
            req.headers
                .iter()
                .filter(|(k, _)| k.as_str() != "authorization" && k.as_str() != DPOP_HEADER)
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        );
    }
    let json_accept = req
        .headers
        .get("accept")
        .is_some_and(|a| a.contains("application/json"));
    let g = &mut st.gh;
    match (req.method.as_str(), path.as_str()) {
        ("GET", "/v2/github/install") => {
            if !json_accept {
                return err(
                    400,
                    ErrorCode::BadRequest,
                    "expected Accept: application/json",
                );
            }
            let port = query_u64(&req.path, "port").and_then(|p| u16::try_from(p).ok());
            g.install_ports.push(port);
            (
                200,
                json!({
                    "install_url": format!("https://github.com/apps/tamma-desktop-worker/installations/new?state=s{}", g.install_ports.len()),
                    "expires_at_ms": now_ms() + 600_000,
                }),
            )
        }
        ("POST", "/v2/github/installations") => {
            let ticket = body["ticket"].as_str().unwrap_or_default();
            match g.pending.remove(ticket) {
                Some((inst, repos)) => {
                    if !g.linked.contains(&inst) {
                        g.linked.push(inst);
                    }
                    (200, json!({"installation_id": inst, "repo_ids": repos}))
                }
                None => err(404, ErrorCode::NotFound, "ticket"),
            }
        }
        ("GET", "/v2/github/installations") => (200, json!({"installation_ids": g.linked})),
        ("POST", "/v2/github/bindings") => {
            let (Some(inst), Some(repo)) =
                (body["installation_id"].as_u64(), body["repo_id"].as_u64())
            else {
                return err(400, ErrorCode::BadRequest, "binding");
            };
            if !g.linked.contains(&inst) {
                return err(403, ErrorCode::Forbidden, "installation not linked");
            }
            if !g.repos.get(&inst).is_some_and(|r| r.contains(&repo)) {
                return err(404, ErrorCode::NotFound, "repo not in installation");
            }
            g.bindings.insert((inst, repo));
            (
                201,
                json!({"installation_id": inst, "repo_id": repo, "bound": true}),
            )
        }
        ("DELETE", "/v2/github/bindings") => {
            let (Some(inst), Some(repo)) = (
                query_u64(&req.path, "installation_id"),
                query_u64(&req.path, "repo_id"),
            ) else {
                return err(400, ErrorCode::BadRequest, "binding");
            };
            g.bindings.remove(&(inst, repo));
            (
                200,
                json!({"installation_id": inst, "repo_id": repo, "bound": false}),
            )
        }
        ("GET", "/v2/events") => {
            let cursor = query_u64(&req.path, "cursor").unwrap_or(0);
            gh_read(g, cursor, true)
        }
        _ => err(404, ErrorCode::NotFound, "route"),
    }
}

/// Acknowledges up to `cursor`, then returns what is queued.
fn gh_read(g: &mut GhMock, cursor: u64, record: bool) -> (u16, Value) {
    if record {
        g.acks.push(cursor);
    }
    g.queue.retain(|e| {
        e["seq"]
            .as_str()
            .and_then(|s| s.parse::<u64>().ok())
            .is_some_and(|s| s > cursor)
    });
    if g.gap_through.is_some_and(|t| cursor >= t) {
        g.gap_through = None;
    }
    let events: Vec<Value> = g.queue.iter().take(100).cloned().collect();
    let next = events
        .last()
        .and_then(|e| e["seq"].as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| cursor.max(g.gap_through.unwrap_or(0)).to_string());
    (
        200,
        json!({"events": events, "cursor": next, "gap": g.gap_through.is_some()}),
    )
}

fn directive(
    marker: &str,
    seq: u32,
    stage: &str,
    role: Role,
    calls: Vec<ExactCall>,
) -> StepDirective {
    StepDirective {
        step_id: format!("{stage}-{seq}"),
        step_seq: seq,
        stage_id: stage.to_owned(),
        pack_version: "core@2026.11".into(),
        workflow_version: "3".into(),
        role,
        recommended_tier: ModelTier::Balanced,
        compiled_brief: format!("## {stage}\nConfidential brief {marker}: follow playbook."),
        acceptance_checks: vec![format!("check-{marker}")],
        exact_calls: calls,
        max_retries: 1,
        directive_hash: "0".repeat(64),
        expires_at_ms: now_ms() + 600_000,
        watermark_id: format!("wm-{marker}"),
        review_vote: None,
        output_schema: None,
        labels: Vec::new(),
        step_kind: None,
        narration: None,
        timeout_ms: None,
        poll_interval_ms: None,
        retry_policy: None,
        approval_policy: None,
        reads_stages: Vec::new(),
        output: None,
        hash: None,
        for_each: None,
        brief_fill: None,
        after_calls: None,
        seats: Vec::new(),
        pass: None,
        count_targets: None,
        prompt: None,
    }
}

/// Where the cell sends a deliver stage whose done checks failed (tamma-brain #42:
/// `checks_failed_target` and the `max_loops` bound in `crates/tamma-brain-core/src/engine.rs`):
/// to where the last verify stage before it sends a failed verification, then through that
/// verify stage again. `None` when no earlier verify stage routes a failure back: the failure is
/// then an ordinary failed delivery. Comes with the loops the round costs, as the cell counts
/// backward jumps: one back from delivery, and one more when the target sits after its verify
/// stage (a target off the straight path, like `repair`, does), whose pass jumps back to it.
/// The calls of a repair step: a turn that may edit the change, then its commit.
fn repair_calls() -> Vec<ExactCall> {
    vec![
        ExactCall::ProviderTurn {
            role: Role::Repairer,
            tier: ModelTier::Balanced,
            allowed_tools: vec![
                "read_file".into(),
                "search".into(),
                "edit_file".into(),
                "run_tests".into(),
            ],
            max_turns: Some(40),
            timeout_ms: None,
            skill: None,
        },
        ExactCall::GitAction {
            action_key: "commit".into(),
            base_ref: None,
            allow_detached: None,
        },
    ]
}

fn checks_failed_route(
    marker: &str,
    r: &RunState,
    deliver_stage: &str,
) -> Option<(VecDeque<StepDirective>, u32)> {
    let end = r
        .playbook
        .iter()
        .position(|s| s.stage_id == deliver_stage)
        .unwrap_or(r.playbook.len());
    let (verify_at, target) = r.playbook[..end]
        .iter()
        .enumerate()
        .rev()
        .find_map(|(i, s)| {
            r.routes
                .on_fail
                .iter()
                .find(|(verify, _)| *verify == s.stage_id)
                .map(|(_, target)| (i, target.clone()))
        })?;
    let target_at = r.playbook.iter().position(|s| s.stage_id == target);
    // A repair the playbook does not list edits the change, as the cell's repair does.
    let first = target_at.map_or_else(
        || directive(marker, 0, &target, Role::Repairer, repair_calls()),
        |i| r.playbook[i].clone(),
    );
    let loops = if target_at.is_none_or(|i| i > verify_at) {
        2
    } else {
        1
    };
    let steps = std::iter::once(first)
        .chain(r.playbook[verify_at..].iter().cloned())
        .collect();
    Some((steps, loops))
}

/// Where a delivery of an unverified change goes again (see the `needs_revision` route): the
/// playbook from its last verify stage before `deliver_stage` on.
fn revise_route(r: &RunState, deliver_stage: &str) -> Option<VecDeque<StepDirective>> {
    let end = r
        .playbook
        .iter()
        .position(|s| s.stage_id == deliver_stage)?;
    let verify_at = r.playbook[..end].iter().rposition(|s| {
        s.exact_calls
            .iter()
            .any(|c| matches!(c, ExactCall::VerifyGate { .. }))
    })?;
    Some(r.playbook[verify_at..].iter().cloned().collect())
}

fn mint(st: &mut State, run_id: &str) -> String {
    if let Some(r) = st.runs.get_mut(run_id) {
        if !r.token.is_empty() {
            r.spent.push(std::mem::take(&mut r.token));
        }
        r.counter += 1;
        r.token = format!("tok.{run_id}.{}", r.counter);
        return r.token.clone();
    }
    String::new()
}

/// Most `inputs` a start gives (`tamma-brain-protocol` `MAX_START_INPUTS`).
const MAX_START_INPUTS: usize = 16;

/// A start's `inputs` as the server refuses them (tamma-brain `a475184`): the field is a
/// string-to-string map, so any other shape fails to parse (`400 bad_request`); then
/// `inputs_ok` takes at most [`MAX_START_INPUTS`] entries, each name and value an id
/// (`receipt_result_ok`), and refuses anything else with `400 bad_request` `invalid_inputs`.
fn start_inputs_refused(inputs: Option<&Value>) -> Option<(u16, Value)> {
    let inputs = match inputs {
        None | Some(Value::Null) => return None,
        Some(Value::Object(m)) if m.values().all(Value::is_string) => m,
        Some(_) => return Some(err(400, ErrorCode::BadRequest, "inputs: invalid type")),
    };
    let id = |s: &str| {
        let b = s.as_bytes();
        !b.is_empty()
            && b.len() <= 32
            && b[0].is_ascii_lowercase()
            && b[1..]
                .iter()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
    };
    let ok = inputs.len() <= MAX_START_INPUTS
        && inputs
            .iter()
            .all(|(k, v)| id(k) && v.as_str().is_some_and(id));
    (!ok).then(|| err(400, ErrorCode::BadRequest, "invalid_inputs"))
}

fn start(ctx: &Ctx, st: &mut State, body: &Value, asked_v2: bool) -> (u16, Value) {
    // A v2 server takes `protocol_version` and `run_context` in the body; a v1-only one
    // refuses every field it does not know.
    let allowed: &[&str] = if st.v1_only {
        &["workflow_id", "issue", "client_request_id"]
    } else {
        &[
            "workflow_id",
            "issue",
            "client_request_id",
            "protocol_version",
            "run_context",
            "capabilities",
            "follow_up_of",
            "inputs",
        ]
    };
    if body
        .as_object()
        .is_some_and(|o| o.keys().any(|k| !allowed.contains(&k.as_str())))
    {
        return err(400, ErrorCode::BadRequest, "unknown field");
    }
    if let Some(refused) = start_inputs_refused(body.get("inputs")) {
        return refused;
    }
    let Some(workflow) = body["workflow_id"].as_str() else {
        return err(400, ErrorCode::BadRequest, "workflow_id");
    };
    if st.idempotent_start_replay {
        if let Some(cid) = body["client_request_id"].as_str().filter(|s| !s.is_empty()) {
            if let Some(prev) = st.start_responses_by_client_request_id.get(cid) {
                return (200, prev.clone());
            }
        }
    }
    let v2_body = body["protocol_version"] == PROTOCOL_VERSION_V2;
    if body.get("run_context").is_some() && !v2_body {
        return err(400, ErrorCode::BadRequest, "run_context needs v2");
    }
    if workflow == REQUIREMENTS_WORKFLOW {
        return requirements_start(ctx, st, body, v2_body);
    }
    if crate::devruns::is_dev_workflow(workflow) {
        return dev_start(ctx, st, body, workflow, v2_body);
    }
    let asked_v2 = asked_v2 || v2_body;
    let protocol_v2 = asked_v2 && !st.v1_only;
    st.next_run += 1;
    let run_id = format!("run-{}", st.next_run);
    let child_human = match workflow {
        "await-human-child.v1" => 1,
        "await-human-child-expire.v1" => 2,
        _ => 0,
    };
    let coding_child_with_review = st.coding_child_workflows.contains(workflow);
    let coding_child = (workflow == "coding-child.v1" || coding_child_with_review).then(|| {
        body["issue"]["labels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|l| l.as_str().map(str::to_owned))
            .collect::<Vec<_>>()
    });
    let full = matches!(workflow, "feature.v1" | "parallel-feature")
        || child_human != 0
        || coding_child.is_some();
    let mut steps = st.playbooks.get(workflow).cloned().unwrap_or_default();
    let playbook: Vec<StepDirective> = steps.iter().cloned().collect();
    let routes = st.routes.get(workflow).cloned().unwrap_or_default();
    let scripted_waits: VecDeque<(String, AwaitHumanDirective)> = st
        .playbook_waits
        .get(workflow)
        .cloned()
        .unwrap_or_default()
        .into();
    let first = steps.pop_front();
    let last_verify = first.as_ref().filter(|s| s.stage_id == "verify").cloned();
    let last_sync = first.as_ref().filter(|s| s.stage_id == "sync").cloned();
    st.runs.insert(
        run_id.clone(),
        RunState {
            token: String::new(),
            counter: 0,
            parent: None,
            children: Vec::new(),
            phase: 0,
            scenario_full: full,
            steps,
            playbook,
            routes,
            repeat_turn: workflow == "repeat-provider.v1",
            last_verify,
            last_sync,
            protocol_v2,
            human_scenario: match workflow {
                "await-human.v1" => 1,
                "await-human-expire.v1" => 2,
                _ => 0,
            },
            child_human,
            coding_child: coding_child.clone(),
            review_after_fan_in: coding_child_with_review,
            not_delivered_reason: (workflow == "not-delivered-undo-failed.v2")
                .then(|| "undo_failed".to_owned()),
            scripted_waits,
            ..Default::default()
        },
    );
    if let Some(r) = st.runs.get_mut(&run_id) {
        r.event(json!({"kind": "run.started"}));
    }
    if let Some(c) = body.get("run_context") {
        st.run_contexts.insert(run_id.clone(), c.clone());
    }
    let token = mint(st, &run_id);
    let calls = if coding_child.is_some() {
        vec![ExactCall::ProviderTurn {
            role: Role::Planner,
            tier: ModelTier::Balanced,
            allowed_tools: vec!["read".into()],
            max_turns: Some(3),
            timeout_ms: None,
            skill: None,
        }]
    } else if full {
        vec![
            ExactCall::ProviderTurn {
                role: Role::Planner,
                tier: ModelTier::Balanced,
                allowed_tools: vec!["read".into()],
                max_turns: Some(4),
                timeout_ms: None,
                skill: None,
            },
            ExactCall::VerifyGate {
                gate_id: "g1".into(),
                required_checks: vec!["tests".into(), "lint".into()],
                checks: Vec::new(),
            },
            ExactCall::GitAction {
                action_key: "commit".into(),
                base_ref: None,
                allow_detached: None,
            },
            ExactCall::McpTool {
                server: "tamma".into(),
                tool: "workflow_status".into(),
                args_schema_ref: "schemas/workflow_status.json".into(),
            },
        ]
    } else if workflow == "issue-to-pr" {
        vec![ExactCall::ProviderTurn {
            role: Role::Implementer,
            tier: ModelTier::Balanced,
            allowed_tools: vec![],
            max_turns: Some(2),
            timeout_ms: None,
            skill: None,
        }]
    } else if workflow == "provider_turn.v1" {
        vec![ExactCall::ProviderTurn {
            role: Role::Planner,
            tier: ModelTier::Balanced,
            allowed_tools: vec!["read".into()],
            max_turns: Some(3),
            timeout_ms: None,
            skill: None,
        }]
    } else {
        Vec::new()
    };
    let d = first.unwrap_or_else(|| directive(&ctx.marker, 1, "plan", Role::Planner, calls));
    let delivers_changes = match st.start_delivers_changes.get(workflow) {
        Some(explicit) => *explicit,
        None => st
            .catalog_entries
            .as_ref()
            .and_then(|entries| entries.iter().find(|e| e.id == workflow))
            .map(|e| e.delivers_changes)
            .or_else(|| (workflow == "provider_turn.v1").then_some(false)),
    };
    let mut out = json!({
        "protocol_version": PROTOCOL_VERSION, "run_id": run_id, "pack_version": d.pack_version,
        "workflow_version": d.workflow_version, "run_token": token, "directive": d,
    });
    if let Some(dc) = delivers_changes {
        out["delivers_changes"] = json!(dc);
    }
    if st.idempotent_start_replay {
        if let Some(cid) = body["client_request_id"].as_str().filter(|s| !s.is_empty()) {
            st.start_responses_by_client_request_id
                .insert(cid.to_owned(), out.clone());
        }
    }
    (200, out)
}

fn next_step(ctx: &Ctx, st: &mut State, body: &Value) -> (u16, Value) {
    let req: NextStepRequest = match serde_json::from_value(body.clone()) {
        Ok(r) => r,
        Err(_) => return err(400, ErrorCode::BadRequest, "next-step"),
    };
    st.receipts.push(body["receipt"].clone());
    let Some(run_id) = st
        .runs
        .iter()
        .find(|(_, r)| r.token == req.run_token)
        .map(|(id, _)| id.clone())
    else {
        return err(401, ErrorCode::InvalidRunToken, "invalid run token");
    };
    let (phase, full, parent) = match st.runs.get(&run_id) {
        Some(r) if r.ended.is_some() => {
            return err(409, ErrorCode::InstanceFinished, "run finished")
        }
        Some(r) => (r.phase, r.scenario_full, r.parent.clone()),
        None => return err(401, ErrorCode::InvalidRunToken, "invalid run token"),
    };
    let no_deadline = st.waits_without_deadline;
    if let Some(r) = st.runs.get_mut(&run_id) {
        if r.waiting.is_some() {
            return err(409, ErrorCode::Conflict, "run is waiting for an answer");
        }
        if r.scripted_waits
            .front()
            .is_some_and(|(after, _)| *after == req.stage_id)
        {
            if let Some((_, w)) = r.scripted_waits.pop_front() {
                r.waiting = Some((w.wait_id.clone(), w.expires_at_ms));
                r.scripted_open = true;
                r.event(json!({"kind": "run.awaiting_human", "stage_id": w.stage_id,
                               "wait_id": w.wait_id}));
                let token = mint(st, &run_id);
                let d = Decision::AwaitHuman(w);
                return (
                    200,
                    json!({"protocol_version": PROTOCOL_VERSION, "run_token": token, "decision": d}),
                );
            }
        }
        if let (Some(key), Some(out)) = (&req.receipt.action_key, req.receipt.action_outcome) {
            let e = json!({"kind": "action.outcome", "stage_id": req.stage_id,
                           "action_key": key, "action_outcome": out.as_str()});
            r.event(e);
        }
        // Delivery stages route as the cell routes them: `needs_approval` holds the run for
        // the person, `denied` takes the stage's fallback (a push or pull request falls back
        // to the local merge; a denied merge ends the run not delivered).
        // A failed delivery step escalates to the person, as the cell does once the stage's
        // retries are spent (`on_exhausted`).
        if r.protocol_v2 && matches!(req.stage_id.as_str(), "push" | "open_pr" | "merge_local") {
            let mut failed = req.receipt.status == ReceiptStatus::Failed;
            // A change that failed its done checks goes back to where its verify stage sends a
            // failure, then on through verify to delivery again, while the run's loops are
            // under `max_loops`; after that it asks the person (`done_checks_failed`). With no
            // such verify stage it is an ordinary failed delivery. As the cell: see
            // [`checks_failed_route`].
            let route = (failed
                && req.receipt.notes.as_deref() == Some("git_action.premerge_failed"))
            .then(|| checks_failed_route(&ctx.marker, r, &req.stage_id))
            .flatten();
            let checks_failed = route.is_some();
            if let Some((mut again, loops)) = route {
                // Not modelled: the cell's `loop_count` decrement when the person answers
                // "retry" to a `loop_budget_exhausted` wait.
                if r.loop_count < r.routes.max_loops {
                    r.loop_count += loops;
                    for (i, d) in again.iter_mut().enumerate() {
                        d.step_seq = req.step_seq + 1 + i as u32;
                    }
                    r.steps = again;
                    failed = false;
                }
            }
            // A delivery of a change that is not verified (`needs_revision`) goes back through
            // its checks, as the cell's `on_revise` sends it: from the last verify stage before
            // this delivery, while the run's loops are under `max_loops` (one round at least);
            // after that, or with no verify stage, it asks the person as a failed delivery.
            if req.receipt.status == ReceiptStatus::NeedsRevision {
                match revise_route(r, &req.stage_id) {
                    Some(mut again) if r.loop_count < r.routes.max_loops.max(1) => {
                        r.loop_count += 1;
                        for (i, d) in again.iter_mut().enumerate() {
                            d.step_seq = req.step_seq + 1 + i as u32;
                        }
                        r.steps = again;
                    }
                    _ => failed = true,
                }
            }
            match req.receipt.action_outcome {
                _ if checks_failed && failed => {
                    let wait_id = format!("wait-checks-{}", req.step_seq);
                    let expires_at_ms = now_ms() + 600_000;
                    r.waiting = Some((wait_id.clone(), expires_at_ms));
                    r.event(
                        json!({"kind": "run.awaiting_human", "stage_id": req.stage_id,
                                   "wait_id": wait_id}),
                    );
                    let token = mint(st, &run_id);
                    let d = Decision::AwaitHuman(AwaitHumanDirective {
                        wait_id,
                        step_seq: req.step_seq + 1,
                        stage_id: req.stage_id.clone(),
                        kind: HumanWaitKind::Escalation,
                        reason_code: Some("done_checks_failed".into()),
                        question: format!(
                            "The change still fails Tamma's done checks after the repair rounds this run allows. Allow one more repair round? {}",
                            ctx.marker
                        ),
                        options: vec![
                            WaitOption {
                                id: "repair".into(),
                                label: "Allow one more repair round".into(),
                                orchestrator: false,
                            },
                            WaitOption {
                                id: "abort".into(),
                                label: "Cancel request".into(),
                                orchestrator: false,
                            },
                        ],
                        action_key: None,
                        assumed: None,
                        assumption_reason: None,
                        expires_at_ms,
                        questions: Vec::new(),
                        binds: None,
                        question_fill: None,
                        questions_from: None,
                        reads_stages: Vec::new(),
                        answer_stays_local: None,
                    });
                    return (
                        200,
                        json!({"protocol_version": PROTOCOL_VERSION, "run_token": token, "decision": d}),
                    );
                }
                _ if failed || req.receipt.action_outcome == Some(ActionOutcome::NeedsApproval) => {
                    let (kind, reason, question) = if failed {
                        (
                            HumanWaitKind::Escalation,
                            "stage_exhausted",
                            "This delivery step failed. What now?",
                        )
                    } else {
                        (
                            HumanWaitKind::ActionApproval,
                            "action_needs_approval",
                            "Approve this delivery action?",
                        )
                    };
                    if !failed {
                        r.approve_again = r
                            .playbook
                            .iter()
                            .find(|s| s.stage_id == req.stage_id)
                            .cloned();
                    }
                    let wait_id = format!("wait-approve-{}", req.step_seq);
                    let expires_at_ms = now_ms() + 600_000;
                    r.waiting = Some((wait_id.clone(), expires_at_ms));
                    r.event(
                        json!({"kind": "run.awaiting_human", "stage_id": req.stage_id,
                                   "wait_id": wait_id}),
                    );
                    let token = mint(st, &run_id);
                    let d = Decision::AwaitHuman(AwaitHumanDirective {
                        wait_id,
                        step_seq: req.step_seq + 1,
                        stage_id: req.stage_id.clone(),
                        kind,
                        reason_code: Some(reason.into()),
                        question: format!("{question} {}", ctx.marker),
                        options: vec![
                            WaitOption {
                                id: "approve".into(),
                                label: "Approve and run it".into(),
                                orchestrator: false,
                            },
                            WaitOption {
                                id: "reject".into(),
                                label: "Deny (use the fallback)".into(),
                                orchestrator: false,
                            },
                        ],
                        action_key: req.receipt.action_key.clone(),
                        assumed: None,
                        assumption_reason: None,
                        expires_at_ms,
                        questions: Vec::new(),
                        binds: None,
                        question_fill: None,
                        questions_from: None,
                        reads_stages: Vec::new(),
                        answer_stays_local: None,
                    });
                    return (
                        200,
                        json!({"protocol_version": PROTOCOL_VERSION, "run_token": token, "decision": d}),
                    );
                }
                Some(ActionOutcome::Denied) if req.stage_id == "merge_local" => r.steps.clear(),
                Some(ActionOutcome::Denied) => {
                    while r.steps.front().is_some_and(|s| s.stage_id != "merge_local") {
                        r.steps.pop_front();
                    }
                }
                Some(ActionOutcome::Done) if req.stage_id != "push" => r.steps.clear(),
                _ => {}
            }
        }
        if r.human_scenario != 0 && r.protocol_v2 && !r.human_asked && req.stage_id == "plan" {
            r.human_asked = true;
            let expires_at_ms = if r.human_scenario == 2 {
                now_ms() + 100
            } else if no_deadline {
                0
            } else {
                now_ms() + 600_000
            };
            let wait_id = "wait-1".to_owned();
            r.waiting = Some((wait_id.clone(), expires_at_ms));
            r.event(json!({"kind": "run.awaiting_human", "stage_id": "plan", "wait_id": wait_id}));
            let token = mint(st, &run_id);
            let d = Decision::AwaitHuman(AwaitHumanDirective {
                wait_id,
                step_seq: req.step_seq + 1,
                stage_id: "plan".into(),
                kind: HumanWaitKind::PlanDecision,
                reason_code: Some("plan.confirm".into()),
                question: format!("Go ahead with this plan? {}", ctx.marker),
                options: vec![
                    WaitOption {
                        id: "approve".into(),
                        label: "Approve".into(),
                        orchestrator: false,
                    },
                    WaitOption {
                        id: "reject".into(),
                        label: "Reject".into(),
                        orchestrator: false,
                    },
                ],
                action_key: None,
                assumed: None,
                assumption_reason: None,
                expires_at_ms,
                questions: Vec::new(),
                binds: None,
                question_fill: None,
                questions_from: None,
                reads_stages: Vec::new(),
                answer_stays_local: None,
            });
            return (
                200,
                json!({"protocol_version": PROTOCOL_VERSION, "run_token": token, "decision": d}),
            );
        }
    }
    if req.stage_id == "verify" && req.receipt.status == ReceiptStatus::NeedsRevision {
        if let Some(r) = st.runs.get_mut(&run_id) {
            if r.repair_loops < 1 {
                if let Some(mut verify) = r.last_verify.clone() {
                    r.repair_loops += 1;
                    r.loop_count += 1;
                    let base_seq = req.step_seq;
                    let repair = directive(
                        &ctx.marker,
                        base_seq + 1,
                        "repair",
                        Role::Repairer,
                        repair_calls(),
                    );
                    verify.step_seq = base_seq + 2;
                    r.steps.push_front(verify);
                    r.steps.push_front(repair);
                }
            }
        }
    }
    if req.stage_id == "sync" {
        if req.receipt.status == ReceiptStatus::Blocked {
            let token = mint(st, &run_id);
            let d = Decision::Escalate(EscalationDirective {
                stage_id: "sync".into(),
                reason_code: "blocked".into(),
                message: "The sync step reported it is blocked.".into(),
            });
            if let Some(r) = st.runs.get_mut(&run_id) {
                r.ended = serde_json::to_value(&d).ok();
            }
            return (
                200,
                json!({"protocol_version": PROTOCOL_VERSION, "run_token": token, "decision": d}),
            );
        }
        if req.receipt.status == ReceiptStatus::Succeeded && req.receipt.changed == Some(true) {
            if let Some(r) = st.runs.get_mut(&run_id) {
                if r.sync_loops < 2 {
                    if let (Some(mut verify), Some(mut sync)) =
                        (r.last_verify.clone(), r.last_sync.clone())
                    {
                        r.sync_loops += 1;
                        r.loop_count += 1;
                        let base_seq = req.step_seq;
                        verify.step_seq = base_seq + 1;
                        sync.step_seq = base_seq + 2;
                        r.steps.push_front(sync);
                        r.steps.push_front(verify);
                    }
                }
            }
        }
    }
    if let Some(step) = st.runs.get_mut(&run_id).and_then(|r| {
        let next = r.steps.pop_front()?;
        if next.stage_id == "verify" {
            r.last_verify = Some(next.clone());
        } else if next.stage_id == "sync" {
            r.last_sync = Some(next.clone());
        }
        Some(next)
    }) {
        let token = mint(st, &run_id);
        return (
            200,
            json!({"protocol_version":PROTOCOL_VERSION,"run_token":token,"decision":Decision::Execute(step)}),
        );
    }
    if st
        .runs
        .get(&run_id)
        .is_some_and(|r| r.repeat_turn && r.phase < 2)
    {
        let seq = u32::from(phase) + 2;
        if let Some(r) = st.runs.get_mut(&run_id) {
            r.phase += 1;
        }
        let token = mint(st, &run_id);
        let d = Decision::Execute(directive(
            &ctx.marker,
            seq,
            "follow-up",
            Role::Planner,
            vec![],
        ));
        return (
            200,
            json!({"protocol_version":PROTOCOL_VERSION,"run_token":token,"decision":d}),
        );
    }
    if parent.is_some() || !full {
        if let Some(r) = st.runs.get_mut(&run_id) {
            r.phase += 1;
        }
        return complete_run(st, &run_id);
    }
    let coding_child = st.runs.get(&run_id).and_then(|r| r.coding_child.clone());
    if let (0, Some(labels)) = (phase, coding_child) {
        // The issue cycle's implement stage: one `desktop-coding` child for the code task.
        let Some((child_id, decision)) = dev_new(
            st,
            crate::devruns::DESKTOP_CODING_WORKFLOW_ID,
            &labels,
            Value::Null,
            "",
            Some(run_id.clone()),
        ) else {
            return err(500, ErrorCode::Internal, "no dev policy");
        };
        let Some(c) = st.dev_runs.get_mut(&child_id) else {
            return err(500, ErrorCode::Internal, "child");
        };
        let wire = dev_wire(ctx, c, &child_id, decision);
        let child_token = dev_mint(c, &child_id);
        let Ok(child_directive) = serde_json::from_value::<StepDirective>(wire["body"].clone())
        else {
            return err(500, ErrorCode::Internal, "child directive");
        };
        if let Some(r) = st.runs.get_mut(&run_id) {
            r.children.push(child_id.clone());
            r.phase = 1;
        }
        let token = mint(st, &run_id);
        let d = Decision::SpawnSubWorkflows(SpawnSubWorkflows {
            step_seq: 2,
            stage_id: "fan-in".into(),
            await_all: true,
            children: vec![SubWorkflowSpawn {
                child_run_id: child_id,
                child_run_token: child_token,
                workflow_id: crate::devruns::DESKTOP_CODING_WORKFLOW_ID.into(),
                role: Role::Implementer,
                depth: 1,
                directive: child_directive,
                inputs: None,
                reads_stages: Vec::new(),
                target: None,
            }],
            child_states: Vec::new(),
            for_each: None,
            output: None,
            count_targets: None,
        });
        return (
            200,
            json!({"protocol_version": PROTOCOL_VERSION, "run_token": token, "decision": d}),
        );
    }
    match phase {
        0 => {
            let mut children = Vec::new();
            let (child_human, parent_v2) = st
                .runs
                .get(&run_id)
                .map(|r| (r.child_human, r.protocol_v2))
                .unwrap_or_default();
            let count = if child_human != 0 { 1 } else { 2 };
            for i in 1..=count {
                st.next_run += 1;
                let child_id = format!("run-{}-child-{i}", st.next_run);
                st.runs.insert(
                    child_id.clone(),
                    RunState {
                        token: String::new(),
                        counter: 0,
                        parent: Some(run_id.clone()),
                        children: Vec::new(),
                        phase: 0,
                        scenario_full: false,
                        steps: VecDeque::new(),
                        repeat_turn: false,
                        last_verify: None,
                        last_sync: None,
                        protocol_v2: parent_v2,
                        human_scenario: child_human,
                        ..Default::default()
                    },
                );
                let token = mint(st, &child_id);
                let child_stage = if child_human != 0 {
                    "plan"
                } else {
                    "child-impl"
                };
                children.push(SubWorkflowSpawn {
                    child_run_id: child_id.clone(),
                    child_run_token: token,
                    workflow_id: "implement.child.v1".into(),
                    role: Role::Implementer,
                    depth: 1,
                    directive: directive(
                        &ctx.marker,
                        1,
                        child_stage,
                        Role::Implementer,
                        vec![ExactCall::ProviderTurn {
                            role: Role::Implementer,
                            tier: ModelTier::Fast,
                            allowed_tools: vec![],
                            max_turns: Some(2),
                            timeout_ms: None,
                            skill: None,
                        }],
                    ),
                    inputs: None,
                    reads_stages: Vec::new(),
                    target: None,
                });
                if let Some(r) = st.runs.get_mut(&run_id) {
                    r.children.push(child_id);
                }
            }
            if let Some(r) = st.runs.get_mut(&run_id) {
                r.phase = 1;
            }
            let token = mint(st, &run_id);
            let d = Decision::SpawnSubWorkflows(SpawnSubWorkflows {
                step_seq: 2,
                stage_id: "fan-in".into(),
                await_all: true,
                children,
                child_states: Vec::new(),
                for_each: None,
                output: None,
                count_targets: None,
            });
            (
                200,
                json!({"protocol_version": PROTOCOL_VERSION, "run_token": token, "decision": d}),
            )
        }
        1 => {
            if req.step_seq != 2 || req.stage_id != "fan-in" {
                return err(409, ErrorCode::StaleStep, "stale step");
            }
            let expected: Vec<String> = st
                .runs
                .get(&run_id)
                .map(|r| r.children.clone())
                .unwrap_or_default();
            let ok = req.receipt.child_summaries.len() == expected.len()
                && req
                    .receipt
                    .child_summaries
                    .iter()
                    .all(|s: &ChildRunSummary| {
                        s.outcome == ChildOutcome::Completed
                            && expected.contains(&s.child_run_id)
                            && (st
                                .runs
                                .get(&s.child_run_id)
                                .is_some_and(|c| c.token == s.completion_proof && c.phase > 0)
                                || st.dev_runs.get(&s.child_run_id).is_some_and(|c| {
                                    c.token == s.completion_proof && c.finished == Some("completed")
                                }))
                    });
            // A child that ended without completing (cancelled, halted, escalated): the
            // parent's fan-in escalates `child_not_completed`.
            let not_completed = !ok
                && req.receipt.child_summaries.len() == expected.len()
                && expected.iter().all(|id| {
                    req.receipt
                        .child_summaries
                        .iter()
                        .any(|s| s.child_run_id == *id)
                })
                && expected.iter().any(|id| child_ended_short(st, id));
            if not_completed {
                let token = mint(st, &run_id);
                let d = Decision::Escalate(EscalationDirective {
                    stage_id: "fan-in".into(),
                    reason_code: "child_not_completed".into(),
                    message: "A child run ended without completing.".into(),
                });
                if let Some(r) = st.runs.get_mut(&run_id) {
                    r.ended = serde_json::to_value(&d).ok();
                    r.event(json!({"kind": "run.finished", "outcome": "escalated"}));
                }
                return (
                    200,
                    json!({"protocol_version": PROTOCOL_VERSION, "run_token": token, "decision": d}),
                );
            }
            if !ok {
                return err(400, ErrorCode::BadRequest, "invalid completion proof");
            }
            st.fan_in_verified = true;
            let review_after = st.runs.get(&run_id).is_some_and(|r| r.review_after_fan_in);
            if let Some(r) = st.runs.get_mut(&run_id) {
                r.phase = 2;
            }
            if review_after {
                let token = mint(st, &run_id);
                let d = Decision::Execute(directive(
                    &ctx.marker,
                    3,
                    "review",
                    Role::Reviewer,
                    vec![ExactCall::ProviderTurn {
                        role: Role::Reviewer,
                        tier: ModelTier::Balanced,
                        allowed_tools: vec!["read".into()],
                        max_turns: Some(2),
                        timeout_ms: None,
                        skill: None,
                    }],
                ));
                return (
                    200,
                    json!({"protocol_version": PROTOCOL_VERSION, "run_token": token, "decision": d}),
                );
            }
            complete_run(st, &run_id)
        }
        2 if st.runs.get(&run_id).is_some_and(|r| r.review_after_fan_in) => {
            if let Some(r) = st.runs.get_mut(&run_id) {
                r.phase = 3;
            }
            complete_run(st, &run_id)
        }
        _ => err(409, ErrorCode::Conflict, "run already complete"),
    }
}

/// Who may answer a wait, as the cell saves it with the wait (`CatalogAnswerRules`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum AnswerRule {
    /// Only a person: asks, a gate's own choices, a wait with no deadline, any wait without
    /// a rule.
    #[default]
    PersonOnly,
    /// A plain approve/decline that has a deadline: also an automatic `decline`.
    PlainApproval,
    /// An approval in a flow version without routes: anything but an automatic `approve`.
    Unrouted,
    /// An ask the Orchestrator may answer too, but only with an option marked for it.
    Orchestrator,
}

/// Saves who may answer the wait a run was just sent, as the cell does when it asks.
fn note_wait(st: &mut State, out: &(u16, Value)) {
    let (200, reply) = out else { return };
    let Ok(Decision::AwaitHuman(w)) = serde_json::from_value::<Decision>(reply["decision"].clone())
    else {
        return;
    };
    let approval = matches!(
        w.kind,
        HumanWaitKind::ActionApproval | HumanWaitKind::PlanDecision
    );
    let rule = if w.options.iter().any(|o| o.orchestrator) {
        AnswerRule::Orchestrator
    } else if approval && st.unrouted_flows {
        AnswerRule::Unrouted
    } else if approval && w.expires_at_ms != 0 {
        AnswerRule::PlainApproval
    } else {
        AnswerRule::PersonOnly
    };
    let token = reply["run_token"].as_str().unwrap_or_default();
    if let Some(r) = st.runs.values_mut().find(|r| r.token == token) {
        r.wait_rule = (rule, w.options);
    }
}

/// The cell's answer check (`CatalogAnswerRules.Allows`): a person may give any answer; who
/// else may depends on the rule saved with the wait. The cell compares the choice trimmed and
/// in lower case. `400 approval_requires_user` when refused.
fn answer_refused(
    r: &RunState,
    by: Option<crate::protocol::AnsweredBy>,
    choice: &str,
) -> Option<(u16, Value)> {
    use crate::protocol::AnsweredBy;
    let choice = choice.trim().to_lowercase();
    let (rule, options) = &r.wait_rule;
    let marked = options
        .iter()
        .any(|o| o.orchestrator && o.id.eq_ignore_ascii_case(&choice));
    let allowed = by == Some(AnsweredBy::User)
        || match rule {
            AnswerRule::PlainApproval => by == Some(AnsweredBy::Auto) && choice == "decline",
            AnswerRule::Orchestrator => by == Some(AnsweredBy::Auto) && marked,
            AnswerRule::Unrouted => by != Some(AnsweredBy::Auto) || choice != "approve",
            AnswerRule::PersonOnly => false,
        };
    (!allowed).then(|| {
        err(
            400,
            ErrorCode::BadRequest,
            "bad request: approval_requires_user",
        )
    })
}

/// Completes a playbook run: `run.finished`, and a `complete` decision it keeps for a later
/// cancel.
fn complete_run(st: &mut State, run_id: &str) -> (u16, Value) {
    let token = mint(st, run_id);
    let parent = st.runs.get(run_id).and_then(|r| r.parent.clone());
    if let Some(r) = st.runs.get_mut(run_id) {
        r.event(json!({"kind": "run.finished", "outcome": "succeeded"}));
    }
    let (outcome, reason_code) = match st
        .runs
        .get(run_id)
        .and_then(|r| r.not_delivered_reason.clone())
    {
        Some(code) => (Some(crate::protocol::RunOutcome::NotDelivered), Some(code)),
        None => (None, None),
    };
    let d = Decision::Complete(RunSummary {
        child_deferrals: Vec::new(),
        deferral: None,
        run_id: run_id.to_owned(),
        parent_run_id: parent,
        steps_executed: 2,
        receipt_chain_hash: "c".repeat(64),
        outcome,
        reason_code,
        document: None,
        assumed: None,
        next_workflow_id: None,
        stage_id: None,
        fix: None,
        regression_test: None,
        coding: None,
        next_flow: None,
    });
    if let Some(r) = st.runs.get_mut(run_id) {
        r.ended = serde_json::to_value(&d).ok();
    }
    (
        200,
        json!({"protocol_version": PROTOCOL_VERSION, "run_token": token, "decision": d}),
    )
}

/// The reason codes a respond may send instead of a choice (tamma-brain `FillReasonCode`).
const FILL_REASON_CODES: [&str; 3] = [
    "fill_too_long",
    "missing_stage_output",
    "prompt.template_invalid",
];

/// A respond the server refuses from its body alone (tamma-brain `a475184`, `routes.rs`
/// `respond` and `backend.rs` `respond`), in its order: a `reason_code` outside
/// [`FILL_REASON_CODES`] (`invalid_reason_code`, at parse time) and an empty or overlong
/// `client_request_id`, both before the token is read.
fn respond_refused_unread(req: &RespondRequest) -> Option<(u16, Value)> {
    if req
        .reason_code
        .as_deref()
        .is_some_and(|c| !FILL_REASON_CODES.contains(&c))
    {
        return Some(err(400, ErrorCode::BadRequest, "invalid_reason_code"));
    }
    if req
        .client_request_id
        .as_deref()
        .is_some_and(|c| c.is_empty() || c.len() > 128)
    {
        return Some(err(400, ErrorCode::BadRequest, "invalid client_request_id"));
    }
    None
}

/// The server's `is_valid_id`: 1 to [`limits::MAX_ID_CHARS`] of `A-Z a-z 0-9 - _ . :`.
fn server_id_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= limits::MAX_ID_CHARS
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

/// The rest of the server's `backend.rs` `respond` checks, in its order, once the run's token
/// was read: a finished run (`409 conflict`), an answer over its cap, a `reason_code` with a
/// choice, an answer or a resume state, a resume state with a `wait_id` or a choice, or on a
/// run that waits (`409`), an answer to a run that does not wait (`409`), and an answer
/// without its `wait_id`, with neither or both of a choice and a `reason_code`, or whose
/// `wait_id` or choice is not an id (`400 bad_request`). A resume of a run that does not wait
/// is not modelled: it is refused as an answer to a run that does not wait.
fn respond_refused_for(r: &RunState, req: &RespondRequest) -> Option<(u16, Value)> {
    let bad = |m: &str| Some(err(400, ErrorCode::BadRequest, m));
    let conflict = |m: &str| Some(err(409, ErrorCode::Conflict, m));
    if r.ended.is_some() {
        return conflict("run already finished");
    }
    if req
        .answer
        .as_deref()
        .is_some_and(|a| a.chars().count() > limits::MAX_ANSWER_CHARS)
    {
        return bad("answer too long");
    }
    if req.reason_code.is_some()
        && (req.choice.is_some() || req.answer.is_some() || req.resume_state.is_some())
    {
        return bad(
            "reason_code is sent instead of choice, never with choice, answer or resume_state",
        );
    }
    let awaiting = r.waiting.is_some();
    if req.resume_state.is_some() {
        if req.wait_id.is_some() || req.choice.is_some() {
            return bad("resume_state must not be combined with wait_id or choice");
        }
        if awaiting {
            return conflict("run is awaiting human response; supply wait_id and choice");
        }
    }
    if !awaiting {
        return conflict("run is not awaiting human response");
    }
    let required = "wait_id and choice are required when answering an active wait";
    let Some(w) = req.wait_id.as_deref() else {
        return bad(required);
    };
    if req.choice.is_some() == req.reason_code.is_some() {
        return bad(required);
    }
    if !server_id_ok(w) || req.choice.as_deref().is_some_and(|c| !server_id_ok(c)) {
        return bad("invalid wait_id or choice");
    }
    None
}

/// `POST /v1/workflows/respond`: answers the open wait of the run named by the token.
fn respond(ctx: &Ctx, st: &mut State, body: &Value) -> (u16, Value) {
    let req: RespondRequest = match serde_json::from_value(body.clone()) {
        Ok(r) => r,
        Err(_) => return err(400, ErrorCode::BadRequest, "respond"),
    };
    if let Some(refused) = respond_refused_unread(&req) {
        return refused;
    }
    let Some(run_id) = st
        .runs
        .iter()
        .find(|(_, r)| r.token == req.run_token)
        .map(|(id, _)| id.clone())
    else {
        return err(401, ErrorCode::InvalidRunToken, "invalid run token");
    };
    let Some(r) = st.runs.get_mut(&run_id) else {
        return err(401, ErrorCode::InvalidRunToken, "invalid run token");
    };
    if let Some(refused) = respond_refused_for(r, &req) {
        return refused;
    }
    let Some((wait_id, _)) = r.waiting.clone() else {
        return err(
            409,
            ErrorCode::Conflict,
            "run is not awaiting human response",
        );
    };
    // The cell's own check: the answer names the wait the run is on.
    if req.wait_id.as_deref() != Some(wait_id.as_str()) {
        return err(409, ErrorCode::StaleStep, "stale wait");
    }
    if r.scripted_open {
        if req.reason_code.is_none() {
            if let Some(refused) = answer_refused(
                r,
                req.answered_by,
                req.choice.as_deref().unwrap_or_default(),
            ) {
                return refused;
            }
        }
        r.waiting = None;
        r.scripted_open = false;
        r.event(
            json!({"kind": "run.resumed", "wait_id": wait_id, "choice": req.choice,
                       "reason_code": req.reason_code, "answered_by": req.answered_by}),
        );
        let Some(step) = r.steps.pop_front() else {
            return complete_run(st, &run_id);
        };
        let token = mint(st, &run_id);
        return (
            200,
            json!({"protocol_version": PROTOCOL_VERSION, "run_token": token,
                   "decision": Decision::Execute(step)}),
        );
    }
    let choice = req.choice.clone().unwrap_or_default();
    if !matches!(choice.as_str(), "approve" | "reject") {
        return err(400, ErrorCode::BadRequest, "choice");
    }
    if let Some(refused) = answer_refused(r, req.answered_by, &choice) {
        return refused;
    }
    r.waiting = None;
    r.event(
        json!({"kind": "run.resumed", "wait_id": wait_id, "choice": choice,
                   "answered_by": req.answered_by}),
    );
    if let Some(mut again) = r.approve_again.take().filter(|_| choice == "approve") {
        again.step_seq = r
            .current
            .as_ref()
            .and_then(|c| c["body"]["step_seq"].as_u64())
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(again.step_seq);
        let token = mint(st, &run_id);
        return (
            200,
            json!({"protocol_version": PROTOCOL_VERSION, "run_token": token,
                   "decision": Decision::Execute(again)}),
        );
    }
    let stage = r
        .current
        .as_ref()
        .and_then(|c| c["body"]["stage_id"].as_str())
        .unwrap_or("plan")
        .to_owned();
    let ends = st.end_on_answer.take();
    let token = mint(st, &run_id);
    let d = match ends.as_deref() {
        Some("escalate") => Decision::Escalate(crate::protocol::EscalationDirective {
            stage_id: stage,
            reason_code: "plan.rejected".into(),
            message: "The plan was turned down.".into(),
        }),
        Some(_) => Decision::Halt(crate::protocol::HaltReason {
            code: crate::protocol::HaltCode::PolicyViolation,
            message: "The cell stopped the run.".into(),
        }),
        None => Decision::Execute(directive(
            &ctx.marker,
            3,
            "implement",
            Role::Implementer,
            vec![],
        )),
    };
    (
        200,
        json!({"protocol_version": PROTOCOL_VERSION, "run_token": token, "decision": d}),
    )
}

/// `POST /v1/workflows/events`: the run's events after `after_seq`. An expired wait is closed
/// here, as the cell's timer would.
fn run_events(st: &mut State, body: &Value) -> (u16, Value) {
    let allowed = ["run_token", "after_seq"];
    if body
        .as_object()
        .is_some_and(|o| o.keys().any(|k| !allowed.contains(&k.as_str())))
    {
        return err(400, ErrorCode::BadRequest, "unknown field");
    }
    let token = body["run_token"].as_str().unwrap_or_default();
    let after = body["after_seq"].as_u64().unwrap_or(0);
    let Some((run_id, r)) = st.runs.iter_mut().find(|(_, r)| r.token == token) else {
        return err(401, ErrorCode::InvalidRunToken, "invalid run token");
    };
    if let Some((wait_id, expires)) = r.waiting.clone() {
        // `expires_at_ms: 0` is a wait with no deadline: the cell never closes it.
        if expires > 0 && now_ms() >= expires {
            r.waiting = None;
            r.event(json!({"kind": "run.human_wait_expired", "wait_id": wait_id}));
            r.event(json!({"kind": "run.finished", "outcome": "wait_expired"}));
        }
    }
    let events: Vec<Value> = r
        .events
        .iter()
        .filter(|e| e["seq"].as_u64().is_some_and(|s| s > after))
        .cloned()
        .collect();
    let mut page = json!({"protocol_version": PROTOCOL_VERSION, "run_id": run_id,
                          "workflow_version": "3", "events": events});
    if r.history_incomplete {
        page["history_incomplete"] = json!(true);
    }
    (200, page)
}

// ---------------------------------------------------------------------------------------------
// `desktop-requirements`
// ---------------------------------------------------------------------------------------------

/// The server requirements workflow the mock scripts.
const REQUIREMENTS_WORKFLOW: &str = "desktop-requirements";
/// Rounds of questions before the mock writes on stated assumptions.
const REQUIREMENTS_MAX_ROUNDS: u32 = 3;

/// A `desktop-requirements` run, as the server's policy routes it: `assess` → (`ask` → wait
/// → `incorporate` → `assess`)* → `write` → approval wait → `complete` naming
/// `desktop-issue-cycle`. `assess` reporting `proceed` skips the questions; after a round it
/// asks again only when `incorporate` reported new questions, and never past the round cap
/// (it then writes on assumptions). A change at the approval goes back through
/// `incorporate`.
#[derive(Debug, Default)]
struct ReqRun {
    token: String,
    counter: u32,
    client_request_id: String,
    context: Value,
    stage: String,
    step_seq: u32,
    round: u32,
    assumed: bool,
    assumption_reason: Option<String>,
    /// What the last `incorporate` reported (`new_questions`).
    new_questions: bool,
    /// When the open wait expires.
    wait_expires_at_ms: u64,
    /// `(wait_id, stage_id, questions)` of the open wait.
    waiting: Option<(String, String, Vec<Value>)>,
    document: Option<Value>,
    /// `assess` reported a bug whose cause is unknown: `complete` names `desktop-debug`.
    cause_unknown: bool,
    finished: bool,
    /// The run's terminal decision once it ended. A later cancel answers with it.
    ended: Option<Value>,
    /// Tokens the run held before its current one (see [`DevRun::spent`]).
    spent: Vec<String>,
    started_at_ms: u64,
    updated_at_ms: u64,
}

fn req_run_of(st: &State, body: &Value) -> Option<String> {
    let token = body["run_token"].as_str()?;
    st.req_runs
        .iter()
        .find(|(_, r)| r.token == token)
        .map(|(id, _)| id.clone())
}

fn req_mint(r: &mut ReqRun, run_id: &str) -> String {
    if !r.token.is_empty() {
        r.spent.push(std::mem::take(&mut r.token));
    }
    r.counter += 1;
    r.token = format!("rtok.{run_id}.{}", r.counter);
    r.updated_at_ms = now_ms();
    r.token.clone()
}

fn req_ok(token: String, decision: Value) -> (u16, Value) {
    (
        200,
        json!({"protocol_version": PROTOCOL_VERSION_V2, "run_token": token, "decision": decision}),
    )
}

/// Moves the run to `stage` and returns the `execute` decision for it.
fn req_execute(ctx: &Ctx, r: &mut ReqRun, run_id: &str, stage: &str) -> (u16, Value) {
    r.stage = stage.to_owned();
    r.step_seq += 1;
    let token = req_mint(r, run_id);
    let d = Decision::Execute(directive(
        &ctx.marker,
        r.step_seq,
        stage,
        Role::Planner,
        vec![],
    ));
    req_ok(token, json!(d))
}

fn req_wait_shape(stage: &str) -> (&'static str, &'static str, Value) {
    if stage == "approve" {
        (
            "plan_decision",
            "Approve the requirements?",
            json!([{"id": "approve", "label": "Approve"}, {"id": "change", "label": "Change"}]),
        )
    } else {
        (
            "question",
            "Answer the open questions",
            json!([{"id": "answer", "label": "Answer"}, {"id": "proceed", "label": "Proceed"},
                   {"id": "escalate", "label": "Escalate"}]),
        )
    }
}

fn req_wait(r: &mut ReqRun, run_id: &str, stage: &str, questions: Vec<Value>) -> (u16, Value) {
    let (kind, question, options) = req_wait_shape(stage);
    let wait_id = format!("{run_id}-w{}", r.step_seq + 1);
    r.stage = stage.to_owned();
    r.waiting = Some((wait_id.clone(), stage.to_owned(), questions.clone()));
    r.wait_expires_at_ms = now_ms() + 86_400_000;
    let token = req_mint(r, run_id);
    let mut body = json!({
        "wait_id": wait_id,
        "step_seq": r.step_seq + 1,
        "stage_id": stage,
        "kind": kind,
        "question": question,
        "options": options,
        "questions": questions,
        "expires_at_ms": r.wait_expires_at_ms,
    });
    if stage == "approve" {
        body["action_key"] = json!("doc.accept.acceptance_criteria");
        if r.assumed {
            body["assumed"] = json!(true);
            if let Some(reason) = &r.assumption_reason {
                body["assumption_reason"] = json!(reason);
            }
        }
    }
    req_ok(token, json!({"kind": "await_human", "body": body}))
}

fn requirements_start(ctx: &Ctx, st: &mut State, body: &Value, v2: bool) -> (u16, Value) {
    if !v2 || body.get("run_context").is_none() {
        return err(
            400,
            ErrorCode::BadRequest,
            "desktop-requirements needs v2 and a run_context",
        );
    }
    let client_request_id = body["client_request_id"].as_str().unwrap_or_default();
    if let Some((id, r)) = st
        .req_runs
        .iter_mut()
        .find(|(_, r)| !client_request_id.is_empty() && r.client_request_id == client_request_id)
    {
        // Idempotent replay: the same run, its current step.
        let id = id.clone();
        let token = req_mint(r, &id);
        let d = directive(&ctx.marker, r.step_seq, &r.stage, Role::Planner, vec![]);
        return (
            200,
            json!({"protocol_version": PROTOCOL_VERSION_V2, "run_id": id, "pack_version": d.pack_version,
                   "workflow_version": d.workflow_version, "run_token": token, "directive": d}),
        );
    }
    st.next_run += 1;
    let run_id = format!("run-{}", st.next_run);
    let mut r = ReqRun {
        client_request_id: client_request_id.to_owned(),
        context: body["run_context"].clone(),
        stage: "assess".into(),
        step_seq: 1,
        started_at_ms: now_ms(),
        ..Default::default()
    };
    let token = req_mint(&mut r, &run_id);
    st.req_runs.insert(run_id.clone(), r);
    let d = directive(&ctx.marker, 1, "assess", Role::Planner, vec![]);
    (
        200,
        json!({"protocol_version": PROTOCOL_VERSION_V2, "run_id": run_id, "pack_version": d.pack_version,
               "workflow_version": d.workflow_version, "run_token": token, "directive": d}),
    )
}

fn requirements_next(ctx: &Ctx, st: &mut State, body: &Value) -> (u16, Value) {
    let req: NextStepRequest = match serde_json::from_value(body.clone()) {
        Ok(r) => r,
        Err(_) => return err(400, ErrorCode::BadRequest, "next-step"),
    };
    st.receipts.push(body["receipt"].clone());
    let Some(run_id) = req_run_of(st, body) else {
        return err(401, ErrorCode::InvalidRunToken, "invalid run token");
    };
    let Some(r) = st.req_runs.get_mut(&run_id) else {
        return err(401, ErrorCode::InvalidRunToken, "invalid run token");
    };
    if r.finished {
        return err(409, ErrorCode::InstanceFinished, "run finished");
    }
    if r.waiting.is_some() {
        return err(409, ErrorCode::Conflict, "run is waiting for an answer");
    }
    if req.stage_id != r.stage || req.step_seq != r.step_seq {
        return err(409, ErrorCode::StaleStep, "stale step");
    }
    let rq = req.receipt.requirements.clone().unwrap_or_default();
    if r.stage == "assess" && rq.cause_unknown == Some(true) {
        r.cause_unknown = true;
    }
    match r.stage.as_str() {
        "assess" => match rq.verdict {
            Some(crate::protocol::RequirementsVerdict::Proceed) => {
                req_execute(ctx, r, &run_id, "write")
            }
            Some(crate::protocol::RequirementsVerdict::Escalate) => {
                r.finished = true;
                let token = req_mint(r, &run_id);
                let d = Decision::Escalate(EscalationDirective {
                    stage_id: "assess".into(),
                    reason_code: "requirements.unclear".into(),
                    message: "The request needs a person.".into(),
                });
                r.ended = Some(json!(d));
                req_ok(token, json!(d))
            }
            _ if r.round >= REQUIREMENTS_MAX_ROUNDS => {
                r.assumed = true;
                r.assumption_reason
                    .get_or_insert_with(|| "round_cap".into());
                req_execute(ctx, r, &run_id, "write")
            }
            _ if r.round > 0 && !r.new_questions => {
                r.assumed = true;
                r.assumption_reason
                    .get_or_insert_with(|| "no_new_questions".into());
                req_execute(ctx, r, &run_id, "write")
            }
            _ => req_execute(ctx, r, &run_id, "ask"),
        },
        "ask" => {
            r.round += 1;
            let round = r.round;
            let questions: Vec<Value> = rq
                .questions
                .unwrap_or_default()
                .into_iter()
                .enumerate()
                .map(|(i, q)| {
                    json!({"id": q.id.unwrap_or_else(|| format!("q{round}-{}", i + 1)),
                           "text": q.text, "options": q.options})
                })
                .collect();
            if questions.is_empty() {
                r.assumed = true;
                r.assumption_reason
                    .get_or_insert_with(|| "no_new_questions".into());
                return req_execute(ctx, r, &run_id, "write");
            }
            req_wait(r, &run_id, "ask", questions)
        }
        "incorporate" => {
            r.new_questions = rq.new_questions == Some(true);
            req_execute(ctx, r, &run_id, "assess")
        }
        "write" => {
            let Some(doc) = req.receipt.documents.first() else {
                return err(400, ErrorCode::BadRequest, "write reports the document");
            };
            r.document = Some(json!(doc));
            req_wait(r, &run_id, "approve", Vec::new())
        }
        _ => err(409, ErrorCode::StaleStep, "stage"),
    }
}

fn requirements_respond(ctx: &Ctx, st: &mut State, body: &Value) -> (u16, Value) {
    let req: RespondRequest = match serde_json::from_value(body.clone()) {
        Ok(r) => r,
        Err(_) => return err(400, ErrorCode::BadRequest, "respond"),
    };
    let Some(run_id) = req_run_of(st, body) else {
        return err(401, ErrorCode::InvalidRunToken, "invalid run token");
    };
    let Some(r) = st.req_runs.get_mut(&run_id) else {
        return err(401, ErrorCode::InvalidRunToken, "invalid run token");
    };
    let Some((wait_id, stage, _)) = r.waiting.clone() else {
        return err(409, ErrorCode::Conflict, "run is not waiting");
    };
    if req.wait_id.as_deref() != Some(wait_id.as_str()) {
        return err(409, ErrorCode::StaleStep, "stale wait");
    }
    let choice = req.choice.unwrap_or_default();
    r.waiting = None;
    match (stage.as_str(), choice.as_str()) {
        ("ask", "answer") => req_execute(ctx, r, &run_id, "incorporate"),
        ("ask", "proceed") => {
            r.assumed = true;
            let reason = if req.answered_by == Some(crate::protocol::AnsweredBy::User) {
                "user_skipped"
            } else {
                "skipped_not_by_person"
            };
            r.assumption_reason.get_or_insert_with(|| reason.into());
            req_execute(ctx, r, &run_id, "write")
        }
        ("approve", "change") => req_execute(ctx, r, &run_id, "incorporate"),
        ("approve", "approve") => {
            r.finished = true;
            let token = req_mint(r, &run_id);
            let d = Decision::Complete(RunSummary {
                child_deferrals: Vec::new(),
                deferral: None,
                run_id: run_id.clone(),
                parent_run_id: None,
                steps_executed: r.step_seq,
                receipt_chain_hash: "c".repeat(64),
                outcome: None,
                reason_code: None,
                document: r
                    .document
                    .clone()
                    .and_then(|d| serde_json::from_value(d).ok()),
                assumed: Some(r.assumed),
                next_workflow_id: Some(
                    if r.cause_unknown {
                        "desktop-debug"
                    } else {
                        "desktop-issue-cycle"
                    }
                    .into(),
                ),
                stage_id: Some("approve".into()),
                fix: None,
                regression_test: None,
                coding: None,
                next_flow: None,
            });
            r.ended = Some(json!(d));
            req_ok(token, json!(d))
        }
        ("ask", "escalate") => {
            r.finished = true;
            let token = req_mint(r, &run_id);
            let d = Decision::Escalate(EscalationDirective {
                stage_id: "ask".into(),
                reason_code: "requirements.escalated".into(),
                message: "The person asked for help.".into(),
            });
            r.ended = Some(json!(d));
            req_ok(token, json!(d))
        }
        _ => {
            r.waiting = Some((wait_id, stage, Vec::new()));
            err(400, ErrorCode::BadRequest, "choice")
        }
    }
}

/// Keeps the decision a generic run was given (start, next-step, respond) as its `current`.
fn record_current(st: &mut State, out: (u16, Value)) -> (u16, Value) {
    if out.0 != 200 {
        return out;
    }
    let decision = match out.1.get("directive") {
        Some(d) => json!({"kind": "execute", "body": d}),
        None => out.1["decision"].clone(),
    };
    let token = out.1["run_token"].as_str().unwrap_or_default();
    let now = now_ms() + st.lite_clock_ms;
    if let Some(r) = st.runs.values_mut().find(|r| r.token == token) {
        if decision["kind"] == "await_human" {
            let wait_id = decision["body"]["wait_id"].as_str().unwrap_or_default();
            if r.wait_opened.as_ref().is_none_or(|(w, _)| w != wait_id) {
                r.wait_opened = Some((wait_id.to_owned(), now));
            }
        }
        r.current = Some(decision);
    }
    out
}

/// How long a Lite token lives after its wait opened.
const LITE_TOKEN_TTL_MS: u64 = 48 * 60 * 60 * 1000;

/// `respond {run_token, resume_state}` on Lite (see [`MockBrain::lite`]).
fn lite_resume(st: &mut State, body: &Value) -> (u16, Value) {
    let req: RespondRequest = match serde_json::from_value(body.clone()) {
        Ok(r) => r,
        Err(_) => return err(400, ErrorCode::BadRequest, "respond"),
    };
    if req.wait_id.is_some() || req.choice.is_some() {
        return err(400, ErrorCode::BadRequest, "resume_state with an answer");
    }
    if let Some(replay) = st.lite_replies.get(&req.run_token) {
        return (200, replay.clone());
    }
    let now = now_ms() + st.lite_clock_ms;
    let Some((run_id, r)) = st
        .runs
        .iter_mut()
        .find(|(_, r)| r.token == req.run_token || r.spent.contains(&req.run_token))
    else {
        return err(401, ErrorCode::InvalidRunToken, "invalid run token");
    };
    let run_id = run_id.clone();
    if r.token != req.run_token {
        return err(409, ErrorCode::StaleStep, "stale step");
    }
    let Some(current) = r.current.clone().filter(|d| !is_terminal_decision(d)) else {
        return err(409, ErrorCode::InstanceFinished, "run finished");
    };
    if current["kind"] == "await_human" && r.waiting.is_some() {
        let opened = r.wait_opened.as_ref().map_or(0, |(_, at)| *at);
        if now >= opened + LITE_TOKEN_TTL_MS {
            return err(401, ErrorCode::RunTokenExpired, "run token expired");
        }
        // The same wait, the same token: nothing cached, no event.
        return (
            200,
            json!({"protocol_version": PROTOCOL_VERSION, "run_token": req.run_token,
                   "decision": current}),
        );
    }
    let mut again = current;
    if let Some(seq) = again["body"]["step_seq"].as_u64() {
        again["body"]["step_seq"] = json!(seq + 1);
    }
    if let Some(r) = st.runs.get_mut(&run_id) {
        r.event(json!({"kind": "run.resumed", "reason_code": "resume_interrupted"}));
        r.current = Some(again.clone());
    }
    let token = mint(st, &run_id);
    let reply =
        json!({"protocol_version": PROTOCOL_VERSION, "run_token": token, "decision": again});
    st.lite_replies.insert(req.run_token, reply.clone());
    (200, reply)
}

fn is_terminal_decision(d: &Value) -> bool {
    matches!(
        d["kind"].as_str(),
        Some("complete" | "halt" | "escalate" | "not_delivered")
    )
}

/// `respond {run_token, resume_state}` for a generic run, as the cell answers it
/// (`docs/DESKTOP-CLIENT.md`): the step the run is at, with the same step sequence and a new
/// token. It changes nothing. A run that waits for the person refuses it (`409`): answer the
/// wait instead.
fn resume(st: &mut State, body: &Value) -> (u16, Value) {
    let req: RespondRequest = match serde_json::from_value(body.clone()) {
        Ok(r) => r,
        Err(_) => return err(400, ErrorCode::BadRequest, "respond"),
    };
    if req.wait_id.is_some() || req.choice.is_some() {
        return err(400, ErrorCode::BadRequest, "resume_state with an answer");
    }
    let Some(run_id) = st
        .runs
        .iter()
        .find(|(_, r)| r.token == req.run_token)
        .map(|(id, _)| id.clone())
    else {
        return err(401, ErrorCode::InvalidRunToken, "invalid run token");
    };
    let endings = st.endings_on_resume;
    let Some(r) = st.runs.get_mut(&run_id) else {
        return err(401, ErrorCode::InvalidRunToken, "invalid run token");
    };
    if r.waiting.is_some() {
        return err(409, ErrorCode::Conflict, "run is awaiting a human answer");
    }
    let Some(current) = r.current.clone().filter(|d| !is_terminal_decision(d)) else {
        // Engine 21 says how it ended, changes nothing, and can be asked again.
        if let (Some(by_cell), Some(ending)) = (endings, r.current.clone()) {
            let mut out = json!({"protocol_version": PROTOCOL_VERSION,
                                 "run_token": req.run_token, "decision": ending});
            if by_cell {
                out["ended_by_cell"] = json!(true);
            }
            return (200, out);
        }
        return err(409, ErrorCode::InstanceFinished, "run finished");
    };
    let reason = match req.resume_state {
        Some(crate::protocol::ResumeState::Suspended) => "resume_suspended",
        _ => "resume_interrupted",
    };
    r.event(json!({"kind": "run.resumed", "reason_code": reason}));
    let token = mint(st, &run_id);
    (
        200,
        json!({"protocol_version": PROTOCOL_VERSION, "run_token": token, "decision": current}),
    )
}

/// The open generic root runs for `/workflows/active`. A wait past its expiry is closed first,
/// as the cell's timer would have closed it.
fn generic_active(st: &mut State, body: &Value) -> Vec<Value> {
    let filters = ["device_id", "thread_id", "project_id"];
    let mut out = Vec::new();
    let mut ids: Vec<String> = st.runs.keys().cloned().collect();
    ids.sort();
    for id in ids {
        let context = st.run_contexts.get(&id).cloned().unwrap_or(Value::Null);
        let matches = filters.iter().all(|k| {
            body.get(*k)
                .is_none_or(|v| v.is_null() || context[*k] == *v)
        });
        let unlisted = st.unlisted.contains(&id);
        let Some(r) = st.runs.get_mut(&id) else {
            continue;
        };
        if let Some((wait_id, expires)) = r.waiting.clone() {
            if expires != 0 && now_ms() >= expires {
                r.waiting = None;
                r.event(json!({"kind": "run.human_wait_expired", "wait_id": wait_id}));
                r.event(json!({"kind": "run.finished", "outcome": "wait_expired"}));
                r.current = Some(json!({"kind": "halt",
                    "body": {"code": "wait_expired", "message": "The wait expired."}}));
            }
        }
        let Some(current) = r.current.clone() else {
            continue;
        };
        if !matches || r.parent.is_some() || r.ended.is_some() || is_terminal_decision(&current) {
            continue;
        }
        if unlisted {
            continue;
        }
        let (waiting_for, stage, wait) = match current["kind"].as_str() {
            Some("await_human") if r.waiting.is_some() => {
                let w = &current["body"];
                // As the gateway lists it: no `expires_at_ms` for a wait with no deadline.
                let mut wait = json!({
                    "wait_id": w["wait_id"], "stage_id": w["stage_id"], "kind": w["kind"],
                    "question": w["question"], "options": w["options"],
                });
                if w["expires_at_ms"].as_u64().is_some_and(|e| e > 0) {
                    wait["expires_at_ms"] = w["expires_at_ms"].clone();
                }
                for k in [
                    "reason_code",
                    "questions",
                    "action_key",
                    "assumed",
                    "assumption_reason",
                ] {
                    if !w[k].is_null() {
                        wait[k] = w[k].clone();
                    }
                }
                ("human", w["stage_id"].clone(), Some(wait))
            }
            Some("spawn_sub_workflows") => ("children", current["body"]["stage_id"].clone(), None),
            _ => ("step", current["body"]["stage_id"].clone(), None),
        };
        let mut run = json!({"run_id": id, "workflow_id": "generic", "workflow_version": "3",
            "stage_id": stage, "stage_label": stage, "waiting_for": waiting_for,
            "round": 0, "started_at_ms": 0, "updated_at_ms": now_ms()});
        if let Some(w) = wait {
            run["wait"] = w;
        }
        out.push(run);
    }
    out
}

fn requirements_active(st: &State, body: &Value) -> (u16, Value) {
    let allowed = ["device_id", "thread_id", "project_id"];
    if body
        .as_object()
        .is_some_and(|o| o.keys().any(|k| !allowed.contains(&k.as_str())))
    {
        return err(400, ErrorCode::BadRequest, "unknown field");
    }
    let matches = |r: &ReqRun| {
        allowed.iter().all(|k| {
            body.get(*k)
                .is_none_or(|v| v.is_null() || r.context[*k] == *v)
        })
    };
    let mut runs: Vec<(&String, &ReqRun)> = st
        .req_runs
        .iter()
        .filter(|(_, r)| !r.finished && matches(r))
        .collect();
    runs.sort_by(|a, b| a.0.cmp(b.0));
    let runs: Vec<Value> = runs
        .into_iter()
        .map(|(id, r)| {
            let wait = r.waiting.as_ref().map(|(wait_id, stage, questions)| {
                let (kind, question, options) = req_wait_shape(stage);
                let mut w = json!({
                    "wait_id": wait_id,
                    "stage_id": stage,
                    "kind": kind,
                    "question": question,
                    "options": options,
                    "questions": questions,
                    "expires_at_ms": r.wait_expires_at_ms,
                });
                if stage == "approve" {
                    w["action_key"] = json!("doc.accept.acceptance_criteria");
                    if r.assumed {
                        w["assumed"] = json!(true);
                        if let Some(reason) = &r.assumption_reason {
                            w["assumption_reason"] = json!(reason);
                        }
                    }
                }
                w
            });
            json!({"run_id": id, "workflow_id": REQUIREMENTS_WORKFLOW, "workflow_version": "1",
                   "stage_id": r.stage, "stage_label": r.stage,
                   "waiting_for": if wait.is_some() { "human" } else { "step" },
                   "wait": wait, "round": r.round, "run_context": r.context,
                   "started_at_ms": r.started_at_ms, "updated_at_ms": r.updated_at_ms})
        })
        .collect();
    let mut runs = runs;
    runs.extend(dev_active(st, body));
    (
        200,
        json!({"protocol_version": PROTOCOL_VERSION_V2, "runs": runs}),
    )
}

/// Idempotent like [`dev_cancel`]: a run that already ended (its token, or one it held before)
/// answers with its terminal decision.
fn requirements_cancel(st: &mut State, body: &Value) -> (u16, Value) {
    let token = body["run_token"].as_str().unwrap_or_default();
    let run_id = req_run_of(st, body).or_else(|| {
        st.req_runs
            .iter()
            .find(|(_, r)| r.finished && r.spent.iter().any(|t| t == token))
            .map(|(id, _)| id.clone())
    });
    let Some(r) = run_id.as_ref().and_then(|id| st.req_runs.get_mut(id)) else {
        return err(401, ErrorCode::InvalidRunToken, "invalid run token");
    };
    let run_id = run_id.unwrap_or_default();
    if r.finished {
        let ended = r.ended.clone().unwrap_or_else(cancelled_wire);
        return req_ok(r.token.clone(), ended);
    }
    r.finished = true;
    r.waiting = None;
    r.ended = Some(cancelled_wire());
    let token = req_mint(r, &run_id);
    req_ok(token, cancelled_wire())
}

// ---------------------------------------------------------------------------------------------
// `desktop-debug` and `desktop-coding`

/// The server policy behind the mock's `desktop-debug` and `desktop-coding` runs. Tests plug
/// in a port of `DesktopDebugPolicy` / `DesktopCodingPolicy`; the mock keeps the state on its
/// side (the client only ever sees opaque tokens) and wraps each decision in the wire shape.
///
/// A decision is `{"kind": "execute", "stage_id", "step_seq", "brief"}`, or a wire
/// `await_human` / `complete` / `escalate` / `halt` decision (`{"kind", "body"}`).
pub trait DevPolicy: Send + Sync + std::fmt::Debug {
    /// A new run: its state and first decision.
    fn start(&self, workflow_id: &str, labels: &[String], now_ms: u64) -> (String, Value);
    /// A stage's receipt (the wire JSON). `None`: a stale delivery (`409 stale_step`).
    fn next_step(
        &self,
        workflow_id: &str,
        state: &str,
        step_seq: u32,
        stage_id: &str,
        receipt: &Value,
        now_ms: u64,
    ) -> Option<(String, Value)>;
    /// An answer to the open wait.
    fn respond(
        &self,
        workflow_id: &str,
        state: &str,
        wait_id: &str,
        choice: &str,
        answer: Option<&str>,
        now_ms: u64,
    ) -> (String, Value);
    /// The run's stage and round, for `/workflows/active`: `{"stage_id", "round"}`.
    fn active(&self, workflow_id: &str, state: &str) -> Value;
}

/// One debug or coding run the mock holds.
#[derive(Debug, Default)]
struct DevRun {
    workflow: String,
    state: String,
    token: String,
    counter: u32,
    context: Value,
    client_request_id: String,
    parent: Option<String>,
    steps: u32,
    /// The decision the run last answered with (its open wait for `/active`).
    last: Value,
    /// `completed`, `escalated` or `halted` once it ended.
    finished: Option<&'static str>,
    /// Tokens the run held before its current one: a repeat cancel of an ended run may carry
    /// one (its answer to the first cancel was lost).
    spent: Vec<String>,
    started_at_ms: u64,
    updated_at_ms: u64,
}

impl MockBrain {
    /// Plugs in the policy behind `desktop-debug` and `desktop-coding` runs.
    pub fn set_dev_policy(&self, policy: Arc<dyn DevPolicy>) {
        if let Ok(mut st) = self.state.lock() {
            st.dev_policy = Some(policy);
        }
    }

    /// The current token of an issue-cycle run (a test cancels it as Desktop would).
    pub fn cycle_token(&self, run_id: &str) -> Option<String> {
        let st = self.state.lock().ok()?;
        st.runs.get(run_id).map(|r| r.token.clone())
    }

    /// The debug and coding runs so far: `(run id, workflow id, parent run id, outcome)`.
    pub fn dev_runs(&self) -> Vec<(String, String, Option<String>, Option<String>)> {
        let st = match self.state.lock() {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        let mut out: Vec<_> = st
            .dev_runs
            .iter()
            .map(|(id, r)| {
                (
                    id.clone(),
                    r.workflow.clone(),
                    r.parent.clone(),
                    r.finished.map(str::to_owned),
                )
            })
            .collect();
        out.sort();
        out
    }
}

fn dev_run_of(st: &State, body: &Value) -> Option<String> {
    let token = body["run_token"].as_str()?;
    st.dev_runs
        .iter()
        .find(|(_, r)| r.token == token)
        .map(|(id, _)| id.clone())
}

fn dev_mint(r: &mut DevRun, run_id: &str) -> String {
    if !r.token.is_empty() {
        r.spent.push(std::mem::take(&mut r.token));
    }
    r.counter += 1;
    r.token = format!("dtok.{run_id}.{}", r.counter);
    r.updated_at_ms = now_ms();
    r.token.clone()
}

/// The wire decision for a policy decision; records how the run ended.
fn dev_wire(ctx: &Ctx, r: &mut DevRun, run_id: &str, d: Value) -> Value {
    r.last = d.clone();
    match d["kind"].as_str() {
        Some("execute") => {
            r.steps += 1;
            let seq = d["step_seq"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(1);
            let stage = d["stage_id"].as_str().unwrap_or_default();
            let role = match d["role"].as_str() {
                Some("planner") => Role::Planner,
                Some("tester") => Role::Tester,
                Some("repairer") => Role::Repairer,
                Some("reviewer") => Role::Reviewer,
                Some("orchestrator") => Role::Orchestrator,
                Some("implementer") => Role::Implementer,
                _ => match stage {
                    "design" | "red_review" | "self_review" | "verify" => Role::Planner,
                    "red" => Role::Tester,
                    _ => Role::Implementer,
                },
            };
            let mut dir = directive(&ctx.marker, seq, stage, role, vec![]);
            dir.compiled_brief = format!(
                "{}\n(brief {})",
                d["brief"].as_str().unwrap_or_default(),
                ctx.marker
            );
            json!({"kind": "execute", "body": dir})
        }
        Some("complete") => {
            r.finished = Some("completed");
            let mut body = d["body"].clone();
            body["run_id"] = json!(run_id);
            body["steps_executed"] = json!(r.steps);
            body["receipt_chain_hash"] = json!("c".repeat(64));
            if let Some(p) = &r.parent {
                body["parent_run_id"] = json!(p);
            }
            // A later cancel answers with the wire decision.
            r.last = json!({"kind": "complete", "body": body});
            r.last.clone()
        }
        Some("escalate") => {
            r.finished = Some("escalated");
            d
        }
        Some("halt") => {
            r.finished = Some("halted");
            d
        }
        _ => d,
    }
}

/// Starts a debug or coding run under `parent` (a child of an issue cycle) or as a root.
fn dev_new(
    st: &mut State,
    workflow: &str,
    labels: &[String],
    context: Value,
    client_request_id: &str,
    parent: Option<String>,
) -> Option<(String, Value)> {
    let policy = st.dev_policy.clone()?;
    st.next_run += 1;
    let run_id = match &parent {
        Some(p) => format!("{p}-coding-{}", st.next_run),
        None => format!("drun-{}", st.next_run),
    };
    let (state, decision) = policy.start(workflow, labels, now_ms());
    st.dev_runs.insert(
        run_id.clone(),
        DevRun {
            workflow: workflow.to_owned(),
            state,
            context,
            client_request_id: client_request_id.to_owned(),
            parent,
            started_at_ms: now_ms(),
            ..Default::default()
        },
    );
    Some((run_id, decision))
}

fn dev_start(ctx: &Ctx, st: &mut State, body: &Value, workflow: &str, v2: bool) -> (u16, Value) {
    let Some(context) = body.get("run_context").filter(|_| v2).cloned() else {
        return err(
            400,
            ErrorCode::BadRequest,
            "desktop-debug and desktop-coding need v2 and a run_context",
        );
    };
    let issue = &body["issue"];
    let title_ok = matches!(
        issue["title"].as_str(),
        Some(crate::devruns::DEBUG_REQUEST_TITLE | crate::devruns::CODING_REQUEST_TITLE)
    );
    if !title_ok || issue["summary"].as_str().is_some_and(|s| !s.is_empty()) {
        return err(400, ErrorCode::BadRequest, "the issue carries text");
    }
    let client_request_id = body["client_request_id"].as_str().unwrap_or_default();
    if let Some((id, r)) = st
        .dev_runs
        .iter_mut()
        .find(|(_, r)| !client_request_id.is_empty() && r.client_request_id == client_request_id)
    {
        let (id, token) = (id.clone(), r.token.clone());
        let dir = r.last.clone();
        return (
            200,
            json!({"protocol_version": PROTOCOL_VERSION_V2, "run_id": id, "pack_version": "core@2026.11",
                   "workflow_version": "1", "run_token": token, "directive": dev_directive(ctx, &dir)}),
        );
    }
    let labels: Vec<String> = issue["labels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| l.as_str().map(str::to_owned))
        .collect();
    let Some((run_id, decision)) = dev_new(
        st,
        workflow,
        &labels,
        context.clone(),
        client_request_id,
        None,
    ) else {
        return err(404, ErrorCode::NotFound, "workflow");
    };
    st.run_contexts.insert(run_id.clone(), context);
    let Some(r) = st.dev_runs.get_mut(&run_id) else {
        return err(500, ErrorCode::Internal, "run");
    };
    let wire = dev_wire(ctx, r, &run_id, decision);
    let token = dev_mint(r, &run_id);
    (
        200,
        json!({"protocol_version": PROTOCOL_VERSION_V2, "run_id": run_id, "pack_version": "core@2026.11",
               "workflow_version": "1", "run_token": token, "directive": wire["body"]}),
    )
}

/// The execute directive a recorded decision stands for (an idempotent start replays it).
fn dev_directive(ctx: &Ctx, d: &Value) -> Value {
    let mut r = DevRun::default();
    dev_wire(ctx, &mut r, "", d.clone())["body"].clone()
}

fn dev_answer(r: &mut DevRun, run_id: &str, wire: Value) -> (u16, Value) {
    let token = dev_mint(r, run_id);
    (
        200,
        json!({"protocol_version": PROTOCOL_VERSION_V2, "run_token": token, "decision": wire}),
    )
}

fn dev_next(ctx: &Ctx, st: &mut State, body: &Value) -> (u16, Value) {
    let req: NextStepRequest = match serde_json::from_value(body.clone()) {
        Ok(r) => r,
        Err(_) => return err(400, ErrorCode::BadRequest, "next-step"),
    };
    st.receipts.push(body["receipt"].clone());
    let (Some(run_id), Some(policy)) = (dev_run_of(st, body), st.dev_policy.clone()) else {
        return err(401, ErrorCode::InvalidRunToken, "invalid run token");
    };
    let Some(r) = st.dev_runs.get_mut(&run_id) else {
        return err(401, ErrorCode::InvalidRunToken, "invalid run token");
    };
    if r.finished.is_some() {
        return err(409, ErrorCode::InstanceFinished, "run finished");
    }
    // The cells refuse a receipt part outside their closed shapes (400).
    let closed = req
        .receipt
        .debug
        .as_ref()
        .is_none_or(crate::devruns::DebugReceipt::is_closed)
        && req
            .receipt
            .coding
            .as_ref()
            .is_none_or(crate::devruns::CodingReceipt::is_closed);
    if !closed {
        return err(
            400,
            ErrorCode::BadRequest,
            "receipt outside the cell's limits",
        );
    }
    let Some((state, decision)) = policy.next_step(
        &r.workflow,
        &r.state,
        req.step_seq,
        &req.stage_id,
        &body["receipt"],
        now_ms(),
    ) else {
        return err(409, ErrorCode::StaleStep, "stale step");
    };
    r.state = state;
    let wire = dev_wire(ctx, r, &run_id, decision);
    dev_answer(r, &run_id, wire)
}

fn dev_respond(ctx: &Ctx, st: &mut State, body: &Value) -> (u16, Value) {
    let req: RespondRequest = match serde_json::from_value(body.clone()) {
        Ok(r) => r,
        Err(_) => return err(400, ErrorCode::BadRequest, "respond"),
    };
    let (Some(run_id), Some(policy)) = (dev_run_of(st, body), st.dev_policy.clone()) else {
        return err(401, ErrorCode::InvalidRunToken, "invalid run token");
    };
    let Some(r) = st.dev_runs.get_mut(&run_id) else {
        return err(401, ErrorCode::InvalidRunToken, "invalid run token");
    };
    if r.finished.is_some() {
        return err(409, ErrorCode::InstanceFinished, "run finished");
    }
    let (state, decision) = policy.respond(
        &r.workflow,
        &r.state,
        req.wait_id.as_deref().unwrap_or_default(),
        req.choice.as_deref().unwrap_or_default(),
        req.answer.as_deref(),
        now_ms(),
    );
    r.state = state;
    let wire = dev_wire(ctx, r, &run_id, decision);
    dev_answer(r, &run_id, wire)
}

/// The debug or coding run a cancel names: by its token, or, once the run ended, by any token
/// it held.
fn dev_cancel_target(st: &State, body: &Value) -> Option<String> {
    let token = body["run_token"].as_str()?;
    dev_run_of(st, body).or_else(|| {
        st.dev_runs
            .iter()
            .find(|(_, r)| r.finished.is_some() && r.spent.iter().any(|t| t == token))
            .map(|(id, _)| id.clone())
    })
}

fn cancelled_wire() -> Value {
    json!({"kind": "halt", "body": {"code": "cancelled", "message": "Cancelled by the seat."}})
}

/// Ends a debug or coding run, a root or an issue cycle's child: the owning seat may cancel
/// either. Idempotent: a run that already ended answers with its terminal decision (its token
/// unchanged).
fn dev_cancel(st: &mut State, run_id: &str) -> (u16, Value) {
    let Some(r) = st.dev_runs.get_mut(run_id) else {
        return err(401, ErrorCode::InvalidRunToken, "invalid run token");
    };
    if r.finished.is_some() {
        return (
            200,
            json!({"protocol_version": PROTOCOL_VERSION_V2, "run_token": r.token, "decision": r.last}),
        );
    }
    r.finished = Some("halted");
    let wire = cancelled_wire();
    r.last = wire.clone();
    dev_answer(r, run_id, wire)
}

/// The issue-cycle run (`feature.v1` and the like, a root or a child) a token names.
fn cycle_run_of(st: &State, body: &Value) -> Option<String> {
    let token = body["run_token"].as_str()?;
    st.runs
        .iter()
        .find(|(_, r)| !r.token.is_empty() && r.token == token)
        .or_else(|| {
            st.runs
                .iter()
                .find(|(_, r)| r.ended.is_some() && r.spent.iter().any(|t| t == token))
        })
        .map(|(id, _)| id.clone())
}

/// Whether an issue cycle's child ended without completing.
fn child_ended_short(st: &State, id: &str) -> bool {
    if let Some(c) = st.dev_runs.get(id) {
        return c.finished.is_some_and(|f| f != "completed");
    }
    st.runs
        .get(id)
        .and_then(|c| c.ended.as_ref())
        .is_some_and(|d| d["kind"] != "complete")
}

/// Ends an issue-cycle run and, for a parent, every child it spawned that is still open.
/// Idempotent like [`dev_cancel`].
fn cycle_cancel(st: &mut State, run_id: &str) -> (u16, Value) {
    let Some(r) = st.runs.get_mut(run_id) else {
        return err(401, ErrorCode::InvalidRunToken, "invalid run token");
    };
    if let Some(d) = r.ended.clone() {
        return (
            200,
            json!({"protocol_version": PROTOCOL_VERSION, "run_token": r.token, "decision": d}),
        );
    }
    let wire = cancelled_wire();
    r.ended = Some(wire.clone());
    r.waiting = None;
    r.event(json!({"kind": "run.finished", "outcome": "cancelled"}));
    let children = r.children.clone();
    for id in &children {
        if let Some(c) = st.dev_runs.get_mut(id) {
            if c.finished.is_none() {
                c.finished = Some("halted");
                c.last = wire.clone();
            }
        } else if let Some(c) = st.runs.get_mut(id) {
            if c.ended.is_none() {
                c.ended = Some(wire.clone());
                c.waiting = None;
                c.event(json!({"kind": "run.finished", "outcome": "cancelled"}));
            }
        }
    }
    let token = mint(st, run_id);
    (
        200,
        json!({"protocol_version": PROTOCOL_VERSION, "run_token": token, "decision": wire}),
    )
}

/// The open debug and coding roots for `/workflows/active`.
fn dev_active(st: &State, body: &Value) -> Vec<Value> {
    let keys = ["device_id", "thread_id", "project_id"];
    let mut runs: Vec<(&String, &DevRun)> = st
        .dev_runs
        .iter()
        .filter(|(_, r)| {
            r.finished.is_none()
                && r.parent.is_none()
                && keys.iter().all(|k| {
                    body.get(*k)
                        .is_none_or(|v| v.is_null() || r.context[*k] == *v)
                })
        })
        .collect();
    runs.sort_by(|a, b| a.0.cmp(b.0));
    runs.into_iter()
        .map(|(id, r)| {
            let at = st
                .dev_policy
                .as_ref()
                .map(|p| p.active(&r.workflow, &r.state))
                .unwrap_or_default();
            let wait = (r.last["kind"] == "await_human").then(|| r.last["body"].clone());
            json!({"run_id": id, "workflow_id": r.workflow, "workflow_version": "1",
                   "stage_id": at["stage_id"], "stage_label": at["stage_id"],
                   "waiting_for": if wait.is_some() { "human" } else { "step" },
                   "wait": wait, "round": at["round"].as_u64().unwrap_or(0), "run_context": r.context,
                   "started_at_ms": r.started_at_ms, "updated_at_ms": r.updated_at_ms})
        })
        .collect()
}

#[cfg(test)]
#[path = "../tests/unit/mock_validation.rs"]
mod validation_tests;
