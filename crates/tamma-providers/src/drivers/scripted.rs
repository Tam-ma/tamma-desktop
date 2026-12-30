//! Deterministic scripted shim driver (D3-2 conformance fixtures).
//!
//! Every failover, probe, handoff, budget and redemption scenario runs hermetically against
//! this shim: no binaries, accounts or network. A [`ScriptedFactory`] hands out one
//! [`ScriptedAccount`] per instance id; tests mutate the script while the daemon runs and read
//! the side-effect counters afterwards (e.g. "no session was started by a health probe",
//! "exactly one external redemption").

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::driver::{
    replay_outcome, ApprovalRequest, Capabilities, DriverContext, DriverFactory, ErrorKind,
    HealthReport, HealthStatus, Protocol, ProviderDriver, ProviderError, RedeemOutcome, TokenUsage,
    TurnControl, TurnEvent, TurnExecutionContext, TurnOutcome, TurnRequest,
};
use crate::registry::ProviderInstance;
use crate::setup::{AuthState, AuthStatus, LoginOutcome, LoginProgress};
use crate::usage::UsageSnapshot;

/// Longest a scripted interactive step waits for steering / a login gate.
const SCRIPT_WAIT: Duration = Duration::from_secs(20);

/// One scripted interactive streaming turn (Wave 13D conformance fixture).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InteractiveTurn {
    /// Streamed before anything else.
    pub text_before: String,
    /// Ask approval for this tool before continuing.
    pub approval_tool: Option<String>,
    /// Wait for one steering message (until cancelled) after the approval.
    pub wait_for_steer: bool,
    /// Streamed last.
    pub text_after: String,
    /// The approved tool's input (default: a fixed `echo` command).
    pub approval_input: Option<serde_json::Value>,
    /// Usage streamed right after the session starts, as running totals (each one the turn's
    /// tokens so far, as Codex's `thread/tokenUsage/updated` adds up to).
    pub usage_so_far: Vec<TokenUsage>,
    /// Fail with this error after the approval (and any steer) instead of finishing.
    pub fail: Option<ErrorKind>,
    /// Make `fail`'s error one whose outcome is unknown (the session ended without a result).
    pub fail_uncertain: bool,
    /// The harness whose tool the approval names (`None`: a tool of Tamma's own shapes).
    pub tool_set: Option<crate::tool_actions::ToolSet>,
}

#[derive(Debug, Clone)]
struct LoginScript {
    progress: LoginProgress,
    outcome: Result<LoginOutcome, ProviderError>,
    gate: Arc<AtomicBool>,
}

/// What a scripted redemption does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RedeemMode {
    #[default]
    Normal,
    /// Spend the credit upstream, then lose the reply (transport timeout after effect).
    TimeoutAfterSpend,
}

/// Observable side effects.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Counters {
    pub turns: u32,
    pub sessions_started: u32,
    pub probes: u32,
    /// Probes the person asked for (Try again), which skip any cached reading.
    pub fresh_probes: u32,
    pub health_checks: u32,
    pub redeem_dispatches: u32,
    pub credits_spent: u32,
    pub logins: u32,
    pub discoveries: u32,
}

/// A queued turn: a fixed outcome, or one built from the request it answers.
#[allow(clippy::large_enum_variant)]
enum Queued {
    Fixed(Result<TurnOutcome, ProviderError>),
    From(Box<dyn FnOnce(&TurnRequest) -> TurnOutcome + Send>),
}

impl std::fmt::Debug for Queued {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Queued")
    }
}

#[derive(Debug)]
struct Script {
    capabilities: Capabilities,
    turn_queue: VecDeque<Queued>,
    probe: Option<Result<UsageSnapshot, ProviderError>>,
    credits: BTreeSet<String>,
    spent: BTreeSet<String>,
    redeem_mode: RedeemMode,
    headers: Vec<(String, String)>,
    reported_cost_micros: Option<i64>,
    counters: Counters,
    requests: Vec<TurnRequest>,
    env_seen: Vec<BTreeMap<String, String>>,
    next_thread: u32,
    interactive: VecDeque<InteractiveTurn>,
    decisions: Vec<crate::driver::ApprovalDecision>,
    steers: Vec<String>,
    login: Option<LoginScript>,
    models: Option<Result<Vec<String>, ProviderError>>,
    probe_runs_model: bool,
    installed_tool: Option<String>,
    auth: Option<AuthStatus>,
    mcp_seen: Vec<Vec<String>>,
    /// The working folder each turn ran in, in order.
    cwd_seen: Vec<Option<std::path::PathBuf>>,
    write_roots_seen: Vec<Vec<std::path::PathBuf>>,
    /// The confined policy each streaming turn was handed by the hub, in order (`None`: none).
    sandbox_seen: Vec<Option<SeenSandbox>>,
    /// Events the next streaming turns stream before they answer, one list per turn.
    streamed: VecDeque<Vec<TurnEvent>>,
}

/// Something to run in the middle of the next driver call of one kind (e.g. remove the account),
/// so tests can change the world while that call is out.
#[derive(Default)]
struct DuringCall(Mutex<Option<Box<dyn FnOnce() + Send>>>);

impl std::fmt::Debug for DuringCall {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DuringCall")
    }
}

impl DuringCall {
    fn set(&self, f: impl FnOnce() + Send + 'static) {
        *self.0.lock().unwrap_or_else(|p| p.into_inner()) = Some(Box::new(f));
    }

    fn run(&self) {
        let next = self.0.lock().unwrap_or_else(|p| p.into_inner()).take();
        if let Some(f) = next {
            f();
        }
    }
}

/// One scripted account.
#[derive(Debug)]
pub struct ScriptedAccount {
    instance_id: String,
    script: Mutex<Script>,
    // One hook per kind of call. Registering an account starts model discovery on its own
    // thread, so a hook shared across kinds could fire in that discovery instead of the call a
    // test meant.
    during_turn: DuringCall,
    during_probe: DuringCall,
    during_discovery: DuringCall,
    during_redeem: DuringCall,
    during_auth: DuringCall,
}

fn default_caps() -> Capabilities {
    Capabilities {
        protocol: Protocol::Scripted,
        structured_turns: true,
        model_discovery: false,
        streaming: false,
        usage_probe: true,
        handoff_injection: true,
        native_resume: true,
        native_fork: false,
        native_rollback: false,
        cancellation: true,
        reset_credits: true,
        quiet_health: true,
        enforces_tool_allowlist: true,
        tool_allowlist_empty_only: false,
        tool_allowlist_requires_read: false,
        enforces_max_turns: true,
        supports_command_sandbox: false,
        asks_before_actions: true,
        disables_builtin_web_tools: true,
        notes: vec!["deterministic scripted shim".into()],
    }
}

impl ScriptedAccount {
    fn new(instance_id: &str) -> Self {
        ScriptedAccount {
            instance_id: instance_id.to_owned(),
            during_turn: DuringCall::default(),
            during_probe: DuringCall::default(),
            during_discovery: DuringCall::default(),
            during_redeem: DuringCall::default(),
            during_auth: DuringCall::default(),
            script: Mutex::new(Script {
                capabilities: default_caps(),
                turn_queue: VecDeque::new(),
                probe: None,
                credits: BTreeSet::new(),
                spent: BTreeSet::new(),
                redeem_mode: RedeemMode::Normal,
                headers: Vec::new(),
                reported_cost_micros: None,
                counters: Counters::default(),
                requests: Vec::new(),
                env_seen: Vec::new(),
                next_thread: 0,
                interactive: VecDeque::new(),
                decisions: Vec::new(),
                steers: Vec::new(),
                login: None,
                models: None,
                probe_runs_model: false,
                installed_tool: None,
                auth: None,
                mcp_seen: Vec::new(),
                cwd_seen: Vec::new(),
                write_roots_seen: Vec::new(),
                sandbox_seen: Vec::new(),
                streamed: VecDeque::new(),
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Script> {
        self.script.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Runs `f` inside the next turn, before it answers. Never in a probe, discovery or
    /// redemption.
    pub fn during_next_turn(&self, f: impl FnOnce() + Send + 'static) {
        self.during_turn.set(f);
    }

    /// Runs `f` while the next usage probe is out (before it answers).
    pub fn during_next_probe(&self, f: impl FnOnce() + Send + 'static) {
        self.during_probe.set(f);
    }

    /// Runs `f` while the next model discovery is out (before it answers).
    pub fn during_next_discovery(&self, f: impl FnOnce() + Send + 'static) {
        self.during_discovery.set(f);
    }

    /// Runs `f` while the next credit redemption is out (before it answers).
    pub fn during_next_redeem(&self, f: impl FnOnce() + Send + 'static) {
        self.during_redeem.set(f);
    }

    /// Runs `f` while the next sign-in check is out (before it answers).
    pub fn during_next_auth_check(&self, f: impl FnOnce() + Send + 'static) {
        self.during_auth.set(f);
    }

    /// Streams `events` (tool calls, say) at the start of the next streaming turn, before it
    /// answers, as a harness streams what its agent does: a test driven through a port that
    /// owns the turn's execution context reaches its event stream this way.
    pub fn stream_next_turn(&self, events: Vec<TurnEvent>) {
        self.lock().streamed.push_back(events);
    }

    /// Queues an error for the next turn.
    pub fn fail_next_turn(&self, error: ProviderError) {
        self.lock().turn_queue.push_back(Queued::Fixed(Err(error)));
    }

    /// Queues an explicit outcome for the next turn.
    pub fn next_turn(&self, outcome: TurnOutcome) {
        self.lock().turn_queue.push_back(Queued::Fixed(Ok(outcome)));
    }

    /// Queues the next turn's outcome, built from that turn's request (an answer that names
    /// what the request names, such as a review's subject).
    pub fn next_turn_from(&self, f: impl FnOnce(&TurnRequest) -> TurnOutcome + Send + 'static) {
        self.lock().turn_queue.push_back(Queued::From(Box::new(f)));
    }

    /// Sets what quiet usage probes return.
    pub fn set_probe(&self, result: Result<UsageSnapshot, ProviderError>) {
        self.lock().probe = Some(result);
    }

    /// Makes the usage probe count as starting the model (as Claude Code's does).
    pub fn set_probe_runs_model(&self, runs_model: bool) {
        self.lock().probe_runs_model = runs_model;
    }

    /// Which program the account runs from now on.
    pub fn set_installed_tool(&self, tool: &str) {
        self.lock().installed_tool = Some(tool.to_owned());
    }

    pub fn set_capabilities(&self, caps: Capabilities) {
        self.lock().capabilities = caps;
    }

    /// Says the driver wraps its turns' shell commands in Tamma's command sandbox (as Claude
    /// Code's stream-json transport does), so the hub prepares a sandbox for its turns.
    pub fn set_command_sandbox(&self, wraps: bool) {
        self.lock().capabilities.supports_command_sandbox = wraps;
    }

    /// Simulates a driver that cannot enforce tool allowlists / turn budgets: capabilities
    /// report `false` and restricted turns fail closed (`enforcing = false`), or restores the
    /// enforcing default (`enforcing = true`).
    pub fn set_enforces_restrictions(&self, enforcing: bool) {
        let mut s = self.lock();
        s.capabilities.enforces_tool_allowlist = enforcing;
        s.capabilities.enforces_max_turns = enforcing;
        s.capabilities.disables_builtin_web_tools = enforcing;
    }

    /// Simulates a driver that does or does not ask Tamma before running commands/edits.
    pub fn set_asks_before_actions(&self, asks: bool) {
        self.lock().capabilities.asks_before_actions = asks;
    }

    pub fn set_credits(&self, ids: &[&str]) {
        self.lock().credits = ids.iter().map(|s| (*s).to_owned()).collect();
    }

    pub fn set_redeem_mode(&self, mode: RedeemMode) {
        self.lock().redeem_mode = mode;
    }

    /// Headers attached to successful turns (Tier-2 telemetry).
    pub fn set_headers(&self, headers: &[(&str, &str)]) {
        self.lock().headers = headers
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
    }

    pub fn set_reported_cost(&self, micros: Option<i64>) {
        self.lock().reported_cost_micros = micros;
    }

    pub fn counters(&self) -> Counters {
        self.lock().counters.clone()
    }

    /// Every turn request received, in order.
    pub fn requests(&self) -> Vec<TurnRequest> {
        self.lock().requests.clone()
    }

    /// The launch environment seen by each call.
    pub fn env_seen(&self) -> Vec<BTreeMap<String, String>> {
        self.lock().env_seen.clone()
    }

    pub fn credits_remaining(&self) -> Vec<String> {
        self.lock().credits.iter().cloned().collect()
    }

    /// Queues an interactive streaming turn (served by `run_turn_streaming`).
    pub fn next_interactive_turn(&self, turn: InteractiveTurn) {
        self.lock().interactive.push_back(turn);
    }

    /// Approval decisions received by interactive turns, in order.
    pub fn decisions(&self) -> Vec<crate::driver::ApprovalDecision> {
        self.lock().decisions.clone()
    }

    /// Steering messages received by interactive turns, in order.
    pub fn steers(&self) -> Vec<String> {
        self.lock().steers.clone()
    }

    /// Scripts the next sign-in: report `progress`, then wait for [`Self::release_login`] (or
    /// cancellation) and return `outcome`.
    pub fn script_login(
        &self,
        progress: LoginProgress,
        outcome: Result<LoginOutcome, ProviderError>,
    ) {
        self.lock().login = Some(LoginScript {
            progress,
            outcome,
            gate: Arc::new(AtomicBool::new(false)),
        });
    }

    /// Lets a scripted sign-in finish.
    pub fn release_login(&self) {
        if let Some(l) = &self.lock().login {
            l.gate.store(true, Ordering::SeqCst);
        }
    }

    /// What explicit model discovery returns.
    pub fn set_models(&self, result: Result<Vec<String>, ProviderError>) {
        self.lock().models = Some(result);
    }

    /// What the sign-in status check reports.
    pub fn set_auth(&self, status: AuthStatus) {
        self.lock().auth = Some(status);
    }

    /// MCP server names injected into each turn's context, in order.
    pub fn mcp_seen(&self) -> Vec<Vec<String>> {
        self.lock().mcp_seen.clone()
    }

    /// The working folder each turn ran in, in order.
    pub fn cwd_seen(&self) -> Vec<Option<std::path::PathBuf>> {
        self.lock().cwd_seen.clone()
    }

    /// The `TAMMA_SANDBOX_WRITE_ROOTS` folders each turn was handed, in order.
    pub fn write_roots_seen(&self) -> Vec<Vec<std::path::PathBuf>> {
        self.lock().write_roots_seen.clone()
    }

    /// The prepared sandbox each streaming turn was handed, in order (`None`: the hub prepared
    /// none, so the turn's commands would run unconfined).
    pub fn sandbox_seen(&self) -> Vec<Option<SeenSandbox>> {
        self.lock().sandbox_seen.clone()
    }
}

/// Each entry directly in `dir`, sorted by name, with whether it is an empty real folder.
fn folder_entries(dir: &std::path::Path) -> Option<Vec<(String, bool)>> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).ok()? {
        let entry = entry.ok()?;
        let empty_dir = entry.file_type().ok()?.is_dir()
            && std::fs::read_dir(entry.path()).ok()?.next().is_none();
        out.push((entry.file_name().to_string_lossy().into_owned(), empty_dir));
    }
    out.sort();
    Some(out)
}

/// What a streaming turn's prepared sandbox confined it to, as the hub handed it over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeenSandbox {
    /// The policy's run folder.
    pub run_root: std::path::PathBuf,
    /// The policy's scratch folder.
    pub scratch: std::path::PathBuf,
    /// The policy's write roots (`None`: unlimited within the run).
    pub write_roots: Option<Vec<std::path::PathBuf>>,
    /// The turn's commands may run local servers (the person's setting, unless the hub took it
    /// away for this turn).
    pub local_server: bool,
    /// What the turn's working folder held when the turn started: each entry's name and
    /// whether it is an empty folder (`None`: no folder, or it could not be read).
    pub cwd_entries: Option<Vec<(String, bool)>>,
}

fn wait_steer(exec: &TurnExecutionContext) -> Result<String, ProviderError> {
    let deadline = Instant::now() + SCRIPT_WAIT;
    loop {
        if exec.cancel.is_cancelled() {
            return Err(ProviderError::new(
                ErrorKind::Cancelled,
                "turn cancelled by the operator",
            ));
        }
        if let Some(s) = exec.try_steer() {
            return Ok(s);
        }
        if Instant::now() >= deadline {
            return Err(ProviderError::new(
                ErrorKind::Unavailable,
                "scripted: no steering arrived",
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Fails a restricted turn closed when the scripted capabilities say it cannot be enforced
/// (recorded, so tests can prove nothing ran).
fn check_restrictions(caps: &Capabilities, req: &TurnRequest) -> Result<(), ProviderError> {
    crate::driver::validate_restrictions(req.allowed_tools.as_deref(), req.max_turns)?;
    if caps.satisfies(req.allowed_tools.as_deref()) {
        Ok(())
    } else {
        req.reject_restricted("scripted (non-enforcing)")
    }
}

/// The scripted driver bound to one account.
#[derive(Debug)]
pub struct ScriptedDriver {
    account: Arc<ScriptedAccount>,
}

impl ProviderDriver for ScriptedDriver {
    fn mcp_access(&self) -> crate::driver::McpAccess {
        crate::driver::McpAccess::HarnessConfig
    }

    fn capabilities(&self, _ctx: &DriverContext) -> Capabilities {
        self.account.lock().capabilities.clone()
    }

    fn health(&self, ctx: &DriverContext) -> HealthReport {
        let mut s = self.account.lock();
        s.counters.health_checks += 1;
        s.env_seen.push(ctx.env.vars().clone());
        HealthReport {
            status: HealthStatus::Healthy,
            version: Some("scripted-1".into()),
            detail: "scripted shim".into(),
        }
    }

    fn discover_models(&self, ctx: &DriverContext) -> Result<Vec<String>, ProviderError> {
        self.account.during_discovery.run();
        let mut s = self.account.lock();
        s.counters.discoveries += 1;
        s.env_seen.push(ctx.env.vars().clone());
        s.models
            .clone()
            .unwrap_or_else(|| Err(ProviderError::unsupported("scripted: no model catalog")))
    }

    fn auth_status(&self, _ctx: &DriverContext) -> AuthStatus {
        self.account.during_auth.run();
        self.account
            .lock()
            .auth
            .clone()
            .unwrap_or_else(|| AuthStatus::new(AuthState::Authenticated, "scripted sign-in"))
    }

    fn login(
        &self,
        ctx: &DriverContext,
        cancel: &TurnControl,
        progress: &dyn Fn(LoginProgress),
    ) -> Result<LoginOutcome, ProviderError> {
        let script = {
            let mut s = self.account.lock();
            s.counters.logins += 1;
            s.env_seen.push(ctx.env.vars().clone());
            s.login.clone()
        };
        let Some(script) = script else {
            return Ok(LoginOutcome {
                verified: true,
                detail: "scripted sign-in".into(),
                models: Vec::new(),
            });
        };
        progress(script.progress.clone());
        let deadline = Instant::now() + SCRIPT_WAIT;
        while !script.gate.load(Ordering::SeqCst) {
            if cancel.is_cancelled() {
                return Err(ProviderError::new(
                    ErrorKind::Cancelled,
                    "sign-in cancelled",
                ));
            }
            if Instant::now() >= deadline {
                return Err(ProviderError::new(
                    ErrorKind::Unavailable,
                    "scripted: login gate timed out",
                ));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        script.outcome
    }

    fn run_turn_streaming(
        &self,
        ctx: &DriverContext,
        req: &TurnRequest,
        exec: &TurnExecutionContext,
    ) -> Result<TurnOutcome, ProviderError> {
        let seen = exec
            .sandbox_controller()
            .take_prepared()
            .map(|prepared| SeenSandbox {
                run_root: prepared.policy.run_root().to_path_buf(),
                scratch: prepared.policy.scratch().to_path_buf(),
                write_roots: prepared.policy.write_roots().map(<[_]>::to_vec),
                local_server: prepared.local_server,
                cwd_entries: ctx.cwd.as_deref().and_then(folder_entries),
            });
        let (script, streamed) = {
            let mut s = self.account.lock();
            s.sandbox_seen.push(seen);
            s.mcp_seen
                .push(ctx.mcp_servers.iter().map(|m| m.name.clone()).collect());
            (s.interactive.pop_front(), s.streamed.pop_front())
        };
        for event in streamed.into_iter().flatten() {
            exec.sink.on_event(event);
        }
        let Some(script) = script else {
            // The default legacy adapter.
            let result = if exec.cancel.is_cancelled() {
                Err(ProviderError::new(
                    ErrorKind::Cancelled,
                    "turn cancelled before dispatch",
                ))
            } else {
                self.run_turn(ctx, req)
            };
            match &result {
                Ok(o) => replay_outcome(exec.sink.as_ref(), o),
                Err(e) => exec.sink.on_event(TurnEvent::TurnFailed(e.clone())),
            }
            return result;
        };
        let result = self.interactive(ctx, req, exec, script);
        if let Err(e) = &result {
            exec.sink.on_event(TurnEvent::TurnFailed(e.clone()));
        }
        result
    }

    fn installed_tool(&self, _ctx: &DriverContext) -> Option<String> {
        self.account.lock().installed_tool.clone()
    }

    fn probe_runs_model(&self) -> bool {
        self.account.lock().probe_runs_model
    }

    fn probe_usage_fresh(&self, ctx: &DriverContext) -> Result<UsageSnapshot, ProviderError> {
        self.account.lock().counters.fresh_probes += 1;
        self.probe_usage(ctx)
    }

    fn probe_usage(&self, ctx: &DriverContext) -> Result<UsageSnapshot, ProviderError> {
        self.account.during_probe.run();
        let mut s = self.account.lock();
        s.counters.probes += 1;
        s.env_seen.push(ctx.env.vars().clone());
        if !s.capabilities.usage_probe {
            return Err(ProviderError::unsupported("scripted: no usage probe"));
        }
        let mut result = s
            .probe
            .clone()
            .unwrap_or_else(|| Err(ProviderError::unsupported("scripted: probe not configured")));
        if let Ok(snap) = &mut result {
            // Reset credits mirror the script's live credit set.
            snap.reset_credits.retain(|c| s.credits.contains(&c.id));
        }
        result
    }

    fn run_turn(
        &self,
        ctx: &DriverContext,
        req: &TurnRequest,
    ) -> Result<TurnOutcome, ProviderError> {
        self.account.during_turn.run();
        let mut s = self.account.lock();
        s.requests.push(req.clone());
        s.cwd_seen.push(ctx.cwd.clone());
        s.write_roots_seen.push(ctx.sandbox_write_roots.clone());
        check_restrictions(&s.capabilities, req)?;
        s.counters.turns += 1;
        s.env_seen.push(ctx.env.vars().clone());
        if req.handoff.is_some() && !s.capabilities.handoff_injection {
            return Err(ProviderError::unsupported(
                "scripted: handoff injection unsupported",
            ));
        }
        if let Some(next) = s.turn_queue.pop_front() {
            let next = match next {
                Queued::Fixed(outcome) => outcome,
                Queued::From(answer) => Ok(answer(req)),
            };
            if next.is_ok() {
                s.counters.sessions_started += 1;
            }
            return next;
        }
        s.counters.sessions_started += 1;
        let thread = match &req.native_thread_id {
            Some(t) => t.clone(),
            None => {
                s.next_thread += 1;
                format!("native-{}-{}", self.account.instance_id, s.next_thread)
            }
        };
        let input_tokens = (req.input.len() as u64 / 4).max(1)
            + req
                .handoff
                .as_ref()
                .map(|h| h.summary.len() as u64 / 4)
                .unwrap_or(0);
        Ok(TurnOutcome {
            output: format!(
                "[{}:{}] done: {}",
                self.account.instance_id, req.model, req.input
            ),
            native_thread_id: Some(thread),
            usage: TokenUsage {
                input_tokens,
                output_tokens: 16,
                cached_input_tokens: 0,
                reasoning_tokens: 0,
                cache_write_input_tokens: 0,
            },
            reported_cost_micros: s.reported_cost_micros,
            reported_cost_is_incremental: false,
            headers: s.headers.clone(),
            usage_id: Some(format!("usage-{}", req.attempt_id)),
            model: None,
            launched_model: (!req.model.is_empty()).then(|| req.model.clone()),
            aux_models: Vec::new(),
            model_usage: Vec::new(),
            usage_reported: None,
            usage_from_session_log: false,
            single_request: false,
            tool_activity: false,
        })
    }

    fn redeem_reset_credit(
        &self,
        _ctx: &DriverContext,
        credit_id: &str,
        _window_id: Option<&str>,
    ) -> Result<RedeemOutcome, ProviderError> {
        self.account.during_redeem.run();
        let mut s = self.account.lock();
        s.counters.redeem_dispatches += 1;
        if s.spent.contains(credit_id) {
            return Ok(RedeemOutcome::AlreadyRedeemed);
        }
        if !s.credits.remove(credit_id) {
            return Ok(RedeemOutcome::NoCredit);
        }
        s.spent.insert(credit_id.to_owned());
        s.counters.credits_spent += 1;
        match s.redeem_mode {
            RedeemMode::Normal => Ok(RedeemOutcome::Reset),
            RedeemMode::TimeoutAfterSpend => {
                s.redeem_mode = RedeemMode::Normal;
                Err(
                    ProviderError::new(ErrorKind::Unavailable, "scripted: reply lost after spend")
                        .uncertain(),
                )
            }
        }
    }
}

impl ScriptedDriver {
    fn interactive(
        &self,
        ctx: &DriverContext,
        req: &TurnRequest,
        exec: &TurnExecutionContext,
        script: InteractiveTurn,
    ) -> Result<TurnOutcome, ProviderError> {
        let thread = {
            let mut s = self.account.lock();
            s.requests.push(req.clone());
            s.cwd_seen.push(ctx.cwd.clone());
            check_restrictions(&s.capabilities, req)?;
            // A tool call costs one model turn and the final answer another (enforced only when
            // the scripted account declares native `enforces_max_turns`).
            let needed = if script.approval_tool.is_some() { 2 } else { 1 };
            if s.capabilities.enforces_max_turns && req.max_turns.is_some_and(|m| m < needed) {
                return Err(ProviderError::new(
                    ErrorKind::Unknown,
                    "scripted: the turn budget ran out (max turns reached)",
                ));
            }
            s.counters.turns += 1;
            s.counters.sessions_started += 1;
            s.env_seen.push(ctx.env.vars().clone());
            s.next_thread += 1;
            let owner = &self.account.instance_id;
            let n = s.next_thread;
            format!("native-{owner}-{n}")
        };
        let sink = exec.sink.as_ref();
        sink.on_event(TurnEvent::SessionStarted {
            native_thread_id: thread.clone(),
        });
        for usage in &script.usage_so_far {
            sink.on_event(TurnEvent::UsageUpdated(*usage));
        }
        let mut output = script.text_before.clone();
        if !script.text_before.is_empty() {
            sink.on_event(TurnEvent::TextDelta {
                text: script.text_before.clone(),
            });
        }
        if let Some(tool) = &script.approval_tool {
            let call_id = format!("call-{}", req.attempt_id);
            let input = script
                .approval_input
                .clone()
                .unwrap_or_else(|| serde_json::json!({"command": "echo scripted"}));
            sink.on_event(TurnEvent::ToolCallStarted {
                call_id: call_id.clone(),
                name: tool.clone(),
                input: input.clone(),
                tool_set: script.tool_set,
            });
            let approval = ApprovalRequest {
                request_id: format!("approval-{}", req.attempt_id),
                tool_name: tool.clone(),
                input,
                tool_use_id: Some(call_id.clone()),
                suggestions: None,
                tool_set: script.tool_set,
            };
            sink.on_event(TurnEvent::ApprovalRequested(approval.clone()));
            let decision = crate::tool_allowlist::decide(
                exec,
                req.allowed_tools.as_deref(),
                ctx.cwd.as_deref(),
                &approval,
            );
            self.account.lock().decisions.push(decision.clone());
            let (out, is_error) = match &decision {
                crate::driver::ApprovalDecision::Deny { reason } => {
                    (format!("denied: {reason}"), true)
                }
                _ => ("scripted tool ran".to_owned(), false),
            };
            sink.on_event(TurnEvent::ToolCallCompleted {
                call_id,
                output: out,
                is_error,
                exit_code: None,
            });
        }
        if exec.cancel.is_cancelled() {
            return Err(ProviderError::new(
                ErrorKind::Cancelled,
                "turn cancelled by the operator",
            ));
        }
        if script.wait_for_steer {
            let steer = wait_steer(exec)?;
            self.account.lock().steers.push(steer.clone());
            let text = format!(" [steered: {steer}]");
            output.push_str(&text);
            sink.on_event(TurnEvent::TextDelta { text });
        }
        if let Some(kind) = script.fail {
            let err = ProviderError::new(kind, "scripted: the turn failed");
            return Err(if script.fail_uncertain {
                err.uncertain()
            } else {
                err
            });
        }
        if !script.text_after.is_empty() {
            output.push_str(&script.text_after);
            sink.on_event(TurnEvent::TextDelta {
                text: script.text_after.clone(),
            });
        }
        let usage = TokenUsage {
            input_tokens: (req.input.len() as u64 / 4).max(1),
            output_tokens: (output.len() as u64 / 4).max(1),
            ..TokenUsage::default()
        };
        sink.on_event(TurnEvent::RateLimitObserved {
            status: "allowed".into(),
            window_id: Some("session".into()),
            resets_at_ms: None,
            utilization: Some(0.25),
        });
        sink.on_event(TurnEvent::UsageUpdated(usage));
        let outcome = TurnOutcome {
            output,
            native_thread_id: Some(thread),
            usage,
            reported_cost_micros: None,
            reported_cost_is_incremental: false,
            headers: Vec::new(),
            usage_id: Some(format!("usage-{}", req.attempt_id)),
            model: None,
            launched_model: (!req.model.is_empty()).then(|| req.model.clone()),
            aux_models: Vec::new(),
            model_usage: Vec::new(),
            usage_reported: None,
            usage_from_session_log: false,
            single_request: false,
            tool_activity: exec.saw_tool_activity(),
        };
        sink.on_event(TurnEvent::TurnCompleted(outcome.clone()));
        Ok(outcome)
    }
}

/// Hands out one scripted account per instance id.
#[derive(Debug, Default)]
pub struct ScriptedFactory {
    accounts: Mutex<HashMap<String, Arc<ScriptedAccount>>>,
}

impl ScriptedFactory {
    pub fn new() -> Arc<Self> {
        Arc::new(ScriptedFactory::default())
    }

    /// The account script for `instance_id` (created on first use; case-folded).
    pub fn account(&self, instance_id: &str) -> Arc<ScriptedAccount> {
        let key = instance_id.to_ascii_lowercase();
        let mut map = self.accounts.lock().unwrap_or_else(|p| p.into_inner());
        map.entry(key.clone())
            .or_insert_with(|| Arc::new(ScriptedAccount::new(&key)))
            .clone()
    }
}

impl DriverFactory for ScriptedFactory {
    fn driver(&self, instance: &ProviderInstance) -> Arc<dyn ProviderDriver> {
        Arc::new(ScriptedDriver {
            account: self.account(instance.instance_id.as_str()),
        })
    }
}
