//! Deterministic scripted shim driver (D3-2 conformance fixtures).
//!
//! Every failover, probe, handoff, budget and redemption scenario runs hermetically against
//! this shim: no binaries, accounts or network. A [`ScriptedFactory`] hands out one
//! [`ScriptedAccount`] per instance id; tests mutate the script while the daemon runs and read
//! the side-effect counters afterwards (e.g. "no session was started by a health probe",
//! "exactly one external redemption").

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::driver::{
    Capabilities, DriverContext, DriverFactory, ErrorKind, HealthReport, HealthStatus, Protocol,
    ProviderDriver, ProviderError, RedeemOutcome, TokenUsage, TurnOutcome, TurnRequest,
};
use crate::registry::ProviderInstance;
use crate::usage::UsageSnapshot;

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
    pub health_checks: u32,
    pub redeem_dispatches: u32,
    pub credits_spent: u32,
}

#[derive(Debug)]
struct Script {
    capabilities: Capabilities,
    turn_queue: VecDeque<Result<TurnOutcome, ProviderError>>,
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
}

/// One scripted account.
#[derive(Debug)]
pub struct ScriptedAccount {
    instance_id: String,
    script: Mutex<Script>,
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
        notes: vec!["deterministic scripted shim".into()],
    }
}

impl ScriptedAccount {
    fn new(instance_id: &str) -> Self {
        ScriptedAccount {
            instance_id: instance_id.to_owned(),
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
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Script> {
        self.script.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Queues an error for the next turn.
    pub fn fail_next_turn(&self, error: ProviderError) {
        self.lock().turn_queue.push_back(Err(error));
    }

    /// Queues an explicit outcome for the next turn.
    pub fn next_turn(&self, outcome: TurnOutcome) {
        self.lock().turn_queue.push_back(Ok(outcome));
    }

    /// Sets what quiet usage probes return.
    pub fn set_probe(&self, result: Result<UsageSnapshot, ProviderError>) {
        self.lock().probe = Some(result);
    }

    pub fn set_capabilities(&self, caps: Capabilities) {
        self.lock().capabilities = caps;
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
}

/// The scripted driver bound to one account.
#[derive(Debug)]
pub struct ScriptedDriver {
    account: Arc<ScriptedAccount>,
}

impl ProviderDriver for ScriptedDriver {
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

    fn probe_usage(&self, ctx: &DriverContext) -> Result<UsageSnapshot, ProviderError> {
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
        let mut s = self.account.lock();
        s.counters.turns += 1;
        s.requests.push(req.clone());
        s.env_seen.push(ctx.env.vars().clone());
        if req.handoff.is_some() && !s.capabilities.handoff_injection {
            return Err(ProviderError::unsupported(
                "scripted: handoff injection unsupported",
            ));
        }
        if let Some(next) = s.turn_queue.pop_front() {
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
            headers: s.headers.clone(),
            usage_id: Some(format!("usage-{}", req.attempt_id)),
        })
    }

    fn redeem_reset_credit(
        &self,
        _ctx: &DriverContext,
        credit_id: &str,
        _window_id: Option<&str>,
    ) -> Result<RedeemOutcome, ProviderError> {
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
