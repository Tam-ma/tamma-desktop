//! Every completed turn appends one `COST.TURN.RECORDED` record: Tamma's own turns included,
//! priced by the reported model (else the resolved one, its source saying which), unknown
//! counts kept as "not reported", and the price-table version and unit prices stored with the
//! cost.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tamma_providers::cost::{format_usd, Micros};
use tamma_providers::driver::{
    ErrorKind, FnSink, ProviderError, TokenUsage, TurnControl, TurnEvent, TurnExecutionContext,
    TurnOutcome, UsageReported,
};
use tamma_providers::drivers::harness::claude_result_from_value;
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::env_secrets::MemoryEnvSecrets;
use tamma_providers::events::TURN_USAGE_RECORDED;
use tamma_providers::hub::{CredentialSpec, TurnSpec};
use tamma_providers::ids::Billing;
use tamma_providers::turn_usage::{
    cost_note, summarize, CostBasis, GroupBy, TotalsFilter, TurnUsageRecord,
};
use tamma_providers::{AmbientEnv, EventSink, HubConfig, ProviderEvent, ProviderHub};

fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

fn outcome(model: Option<&str>, usage: TokenUsage, reported: Option<UsageReported>) -> TurnOutcome {
    TurnOutcome {
        output: "done".into(),
        native_thread_id: None,
        usage,
        reported_cost_micros: None,
        reported_cost_is_incremental: false,
        headers: Vec::new(),
        usage_id: None,
        model: model.map(str::to_owned),
        launched_model: None,
        aux_models: Vec::new(),
        model_usage: Vec::new(),
        usage_reported: reported,
        usage_from_session_log: false,
        session_report: None,
        single_request: false,
        tool_activity: false,
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    hub: Arc<ProviderHub>,
    factory: Arc<ScriptedFactory>,
    events: Arc<Mutex<Vec<ProviderEvent>>>,
    /// The last [`Fixture::finish`] turn's result.
    last_result: Mutex<Option<Value>>,
}

impl Fixture {
    fn new() -> Self {
        Self::with_billing(Billing::Subscription)
    }

    fn with_billing(billing: Billing) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let factory = ScriptedFactory::new();
        let hub = Self::open(dir.path(), &factory, &events);
        hub.register(spec(json!({
            "instance_id": "claude-work", "driver": "claude", "account": "work",
            "models": ["claude-haiku-4-5", "claude-sonnet-4-5"], "billing": billing
        })))
        .unwrap();
        // API accounts require an explicit model in their ranking.
        let model = if billing == Billing::Api {
            "claude-haiku-4-5"
        } else {
            ""
        };
        let roles: Vec<Value> = tamma_providers::roles::CanonicalRole::ALL
            .iter()
            .map(
                |r| json!({"role": r.as_str(), "entries": [{"instance_id": "claude-work", "model": model}]}),
            )
            .collect();
        hub.set_roles(spec(json!({"roles": roles}))).unwrap();
        Fixture {
            dir,
            hub,
            factory,
            events,
            last_result: Mutex::default(),
        }
    }

    fn open(
        dir: &std::path::Path,
        factory: &Arc<ScriptedFactory>,
        events: &Arc<Mutex<Vec<ProviderEvent>>>,
    ) -> Arc<ProviderHub> {
        let events = events.clone();
        let sink: EventSink = Arc::new(move |e| events.lock().unwrap().push(e));
        let mut config = HubConfig::new(dir.join("providers"));
        config.factory = factory.clone();
        config.ambient = AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]);
        config.env_secrets = Arc::new(MemoryEnvSecrets::default());
        Arc::new(
            ProviderHub::open(
                config,
                sink,
                tamma_core::agent_pids::AgentPidRegistry::new(),
            )
            .unwrap(),
        )
    }

    fn records(&self) -> Vec<TurnUsageRecord> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.event_type == TURN_USAGE_RECORDED)
            .map(|e| serde_json::from_value(e.payload.clone()).unwrap())
            .collect()
    }

    fn run(&self, role: &str, run: Option<&str>) -> Value {
        self.run_in(&format!("thread-{role}"), role, run)
    }

    /// [`Fixture::run`] on its own workflow: a new session, never a resume of another turn's.
    fn run_in(&self, workflow: &str, role: &str, run: Option<&str>) -> Value {
        self.hub
            .run_turn(spec(json!({
                "workflow_id": workflow, "role": role, "task": "t", "input": "go",
                "project_id": "p1", "run_id": run, "agent_id": format!("agent-{role}")
            })))
            .unwrap()
    }

    fn claude_cost_turn(
        &self,
        workflow: &str,
        session: &str,
        resumed: Option<&str>,
        total: Option<Micros>,
    ) -> Option<String> {
        let mut result = outcome(
            Some("claude-haiku-4-5"),
            TokenUsage {
                input_tokens: 10_000,
                ..TokenUsage::default()
            },
            Some(UsageReported::all()),
        );
        result.native_thread_id = Some(session.into());
        result.reported_cost_micros = total;
        let account = self.factory.account("claude-work");
        account.next_turn(result);
        let turn = self.hub.run_turn(Self::claude_turn_spec(workflow)).unwrap();
        assert_eq!(turn["status"], "completed");
        assert_eq!(
            account
                .requests()
                .last()
                .unwrap()
                .native_thread_id
                .as_deref(),
            resumed
        );
        self.records().pop().unwrap().provider_reported_cost_usd
    }

    fn claude_turn_spec(workflow: &str) -> TurnSpec {
        spec(json!({
            "workflow_id": workflow, "role": "orc", "input": "go",
            "model": {"instance_id": "claude-work", "model": "claude-haiku-4-5"},
            "estimated_input_tokens": 10_000, "max_output_tokens": 100
        }))
    }

    /// Each kept session's previous cost total, by session.
    fn watermark_costs(&self) -> Value {
        let account = &self.watermarks()["claude-work"];
        let costs: serde_json::Map<String, Value> = account
            .as_object()
            .into_iter()
            .flatten()
            .map(|(session, kept)| (session.clone(), kept["cost_micros"].clone()))
            .collect();
        Value::Object(costs)
    }

    fn watermarks(&self) -> Value {
        let saved: Value = serde_json::from_slice(
            &std::fs::read(self.dir.path().join("providers/state.json")).unwrap(),
        )
        .unwrap();
        saved["claude_session_totals"].clone()
    }

    fn set_claude_price(&self) {
        self.hub
            .budget_set(spec(json!({"prices": {"version": "test", "models": {
                "claude-haiku-4-5": {"input_per_mtok": 1_000_000, "output_per_mtok": 0}
            }}})))
            .unwrap();
    }
}

#[test]
fn claude_resumes_record_deltas_and_preserve_the_watermark_across_restart() {
    let mut fx = Fixture::with_billing(Billing::Api);
    let first = fx.claude_cost_turn("wf", "s1", None, Some(500_000));
    // Reopen the saved state in isolation from the original hub's catalog refresh.
    let restored = tempfile::tempdir().unwrap();
    std::fs::create_dir(restored.path().join("providers")).unwrap();
    std::fs::copy(
        fx.dir.path().join("providers/state.json"),
        restored.path().join("providers/state.json"),
    )
    .unwrap();
    fx.hub = Fixture::open(restored.path(), &fx.factory, &fx.events);
    let second = fx.claude_cost_turn("wf", "s1", Some("s1"), Some(800_000));
    let third = fx.claude_cost_turn("wf", "s1", Some("s1"), Some(1_250_000));
    assert_eq!(
        [first, second, third],
        [500_000, 300_000, 450_000].map(|v| Some(format_usd(v)))
    );
    let budget = fx.hub.budget_status(None).unwrap();
    assert_eq!(budget["totals"]["actual_usd"]["micros"], 1_250_000);
    // A turn that continued its session says so; the first one, a new session, does not.
    let resumed: Vec<bool> = fx.records().iter().map(|r| r.trace.resumed).collect();
    assert_eq!(resumed, [false, true, true]);
}

#[test]
fn claude_resumes_record_no_cost_when_a_delta_is_unavailable() {
    let fx = Fixture::with_billing(Billing::Api);
    // An older session can be resumed even when it has no cost watermark.
    assert_eq!(fx.claude_cost_turn("wf", "s1", None, None), None);
    fx.set_claude_price();
    for total in [800_000, 200_000] {
        assert_eq!(
            fx.claude_cost_turn("wf", "s1", Some("s1"), Some(total)),
            None
        );
        assert_eq!(
            fx.claude_cost_turn("wf", "s1", Some("s1"), Some(total + 50_000)),
            Some(format_usd(50_000))
        );
    }
    // A turn that reported no total keeps the baseline: the next total holds both turns' spend.
    assert_eq!(fx.claude_cost_turn("wf", "s1", Some("s1"), None), None);
    assert!(has_note(
        &fx.records().pop().unwrap(),
        cost_note::SESSION_TOTAL_NOT_REPORTED
    ));
    assert_eq!(
        fx.claude_cost_turn("wf", "s1", Some("s1"), Some(400_000)),
        Some(format_usd(150_000))
    );
    assert!(has_note(
        &fx.records().pop().unwrap(),
        cost_note::INCLUDES_INTERRUPTED_TURN
    ));
    let budget = fx.hub.budget_status(None).unwrap();
    // Only the first turn, a new session without a reported total, is priced from its tokens
    // ($1/MTok × 10k input). A resumed turn without a usable delta reported session-wide
    // numbers only: nothing of it is priced as the turn's.
    assert_eq!(budget["totals"]["estimated_usd"]["micros"], 10_000);
    assert_eq!(budget["totals"]["actual_usd"]["micros"], 250_000);
    let unknown = fx
        .records()
        .iter()
        .filter(|r| {
            r.cost_notes
                .iter()
                .any(|n| n == cost_note::SESSION_BASELINE_UNKNOWN)
        })
        .count();
    // The first resume (no baseline yet) and the lower total; not the turn with no total.
    assert_eq!(unknown, 2);
}

#[test]
fn a_new_claude_session_on_the_same_account_records_its_full_cost() {
    let fx = Fixture::with_billing(Billing::Api);
    assert_eq!(
        fx.claude_cost_turn("first", "s1", None, Some(500_000)),
        Some(format_usd(500_000))
    );
    assert_eq!(
        fx.claude_cost_turn("second", "s2", None, Some(200_000)),
        Some(format_usd(200_000))
    );
    assert_eq!(
        fx.claude_cost_turn("first", "s1", Some("s1"), Some(700_000)),
        Some(format_usd(200_000))
    );
    let budget = fx.hub.budget_status(None).unwrap();
    assert_eq!(budget["totals"]["actual_usd"]["micros"], 900_000);
}

#[test]
fn interrupted_claude_resumes_charge_their_spend_to_the_next_turn_and_keep_only_the_uncertain_hold()
{
    for (kind, message, uncertain) in [
        (ErrorKind::Unknown, "Claude reported an error", false),
        (ErrorKind::Cancelled, "turn cancelled by the operator", true),
        (ErrorKind::Unavailable, "turn timed out", true),
    ] {
        let fx = Fixture::with_billing(Billing::Api);
        fx.set_claude_price();
        fx.claude_cost_turn("wf", "s1", None, Some(500_000));

        let mut error = ProviderError::new(kind, message);
        error.outcome_uncertain = uncertain;
        let account = fx.factory.account("claude-work");
        account.fail_next_turn(error);
        let control = TurnControl::new();
        let cancel = control.clone();
        let state_path = fx.dir.path().join("providers/state.json");
        let exec = TurnExecutionContext::new(Arc::new(FnSink(move |event| {
            if matches!(event, TurnEvent::TurnFailed(_)) {
                // On disk the baseline already says a turn is in flight while the hold is live.
                let saved: Value =
                    serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
                let kept = &saved["claude_session_totals"]["claude-work"]["s1"];
                assert_eq!(kept["cost_micros"], 500_000);
                assert_eq!(kept["unsettled"], true);
                assert_eq!(saved["cost"]["reservations"].as_object().unwrap().len(), 1);
                if kind == ErrorKind::Cancelled {
                    cancel.cancel();
                }
            }
        })))
        .with_control(control);
        let mut turn = Fixture::claude_turn_spec("wf");
        turn.strict_pin = true;
        let result = fx.hub.run_turn_streaming(turn, &exec).unwrap();
        assert_eq!(result["status"], "failed", "{}", result["error"]["kind"]);
        assert_eq!(result["error"]["kind"], json!(kind));
        assert_eq!(
            account
                .requests()
                .last()
                .unwrap()
                .native_thread_id
                .as_deref(),
            Some("s1")
        );
        assert_eq!(fx.watermarks()["claude-work"]["s1"]["unsettled"], true);

        let failed = fx.hub.budget_status(None).unwrap();
        let holds = failed["reservations"].as_array().unwrap();
        assert_eq!(holds.len(), usize::from(uncertain));
        if uncertain {
            assert_eq!(holds[0]["state"], "uncertain");
            assert_eq!(holds[0]["amount_micros"], 10_000);
        }
        // The interrupted turn's spend is in the next total, charged to the turn that settles.
        assert_eq!(
            fx.claude_cost_turn("wf", "s1", Some("s1"), Some(900_000)),
            Some(format_usd(400_000))
        );
        assert!(has_note(
            &fx.records().pop().unwrap(),
            cost_note::INCLUDES_INTERRUPTED_TURN
        ));
        assert!(fx.watermarks()["claude-work"]["s1"]["unsettled"].is_null());
        assert_eq!(
            fx.claude_cost_turn("wf", "s1", Some("s1"), Some(950_000)),
            Some(format_usd(50_000))
        );
        assert!(!has_note(
            &fx.records().pop().unwrap(),
            cost_note::INCLUDES_INTERRUPTED_TURN
        ));
        let summary = summarize(&fx.records(), &TotalsFilter::default(), &[]);
        assert_eq!(summary.total.includes_interrupted_turns, 1);
        let settled = fx.hub.budget_status(None).unwrap();
        assert_eq!(settled["reservations"], failed["reservations"]);
        // The ledger holds all of the session's spend.
        assert_eq!(settled["totals"]["estimated_usd"]["micros"], 0);
        assert_eq!(settled["totals"]["actual_usd"]["micros"], 950_000);
    }
}

#[test]
fn claude_resume_with_empty_result_session_keeps_the_requested_watermark() {
    let fx = Fixture::with_billing(Billing::Api);
    fx.claude_cost_turn("wf", "s1", None, Some(500_000));
    let mut result = claude_result_from_value(
        &json!({"session_id": "", "result": "done", "total_cost_usd": 0.8}),
    )
    .unwrap();
    assert_eq!(result.native_thread_id, None);
    // A driver that bypasses the JSON parser still cannot record an empty thread ID.
    result.native_thread_id = Some(String::new());
    fx.factory.account("claude-work").next_turn(result);
    let turn = fx.hub.run_turn(Fixture::claude_turn_spec("wf")).unwrap();
    assert_eq!(turn["status"], "completed", "{}", turn["error"]);
    assert_eq!(
        fx.records().pop().unwrap().provider_reported_cost_usd,
        Some(format_usd(300_000))
    );
    assert_eq!(fx.watermark_costs(), json!({"s1": 800_000}));
    assert_eq!(
        fx.claude_cost_turn("wf", "s1", Some("s1"), Some(900_000)),
        Some(format_usd(100_000))
    );
}

#[test]
fn claude_watermarks_skip_review_and_ephemeral_turns_and_clear_on_auth_changes() {
    let fx = Fixture::with_billing(Billing::Api);
    fx.claude_cost_turn("wf", "s1", None, Some(500_000));
    for (workflow, role, ephemeral) in [("review", "reviewer", false), ("check", "orc", true)] {
        let result = claude_result_from_value(&json!({
            "session_id": workflow, "result": "done", "total_cost_usd": 0.1
        }))
        .unwrap();
        fx.factory.account("claude-work").next_turn(result);
        let mut turn = Fixture::claude_turn_spec(workflow);
        turn.role = Some(role.into());
        turn.ephemeral = ephemeral;
        assert_eq!(fx.hub.run_turn(turn).unwrap()["status"], "completed");
        assert_eq!(fx.watermark_costs(), json!({"s1": 500_000}));
    }
    fx.hub
        .set_credential(
            "claude-work",
            None,
            CredentialSpec::Inline {
                value: "test-credential".into(),
            },
        )
        .unwrap();
    assert!(fx.watermarks().is_null());
    fx.claude_cost_turn("wf", "s2", None, Some(300_000));
    fx.hub
        .set_env(spec(json!({
            "instance_id": "claude-work", "name": "ANTHROPIC_API_KEY",
            "value": "test-environment-key", "secret": true
        })))
        .unwrap();
    assert!(fx.watermarks().is_null());
    fx.claude_cost_turn("wf", "s3", None, Some(300_000));
    fx.hub
        .remove_env(spec(
            json!({"instance_id": "claude-work", "name": "ANTHROPIC_API_KEY"}),
        ))
        .unwrap();
    assert!(fx.watermarks().is_null());
    fx.claude_cost_turn("wf", "s4", None, Some(300_000));
    let home = tempfile::tempdir().unwrap();
    let home_path = tamma_core::paths::canonicalize(home.path()).unwrap();
    fx.hub
        .update(spec(
            json!({"instance_id": "claude-work", "account_home": {"custom": home_path}}),
        ))
        .unwrap();
    assert!(fx.watermarks().is_null());
    fx.claude_cost_turn("wf", "s5", None, Some(300_000));
    fx.hub.sign_out("claude-work").unwrap();
    assert!(fx.watermarks().is_null());
}

#[test]
fn a_claude_resume_answered_by_another_session_is_estimated_from_its_tokens() {
    let fx = Fixture::with_billing(Billing::Api);
    fx.set_claude_price();
    fx.claude_cost_turn("wf", "s1", None, Some(500_000));
    // Resumed s1, the result says s2: a fork may carry history, so its $0.10 total is never
    // charged as exact. Its 10k input tokens at $1/MTok are the estimate.
    assert_eq!(
        fx.claude_cost_turn("wf", "s2", Some("s1"), Some(100_000)),
        None
    );
    let changed = fx.records().pop().unwrap();
    assert!(has_note(&changed, cost_note::SESSION_CHANGED));
    assert_eq!(changed.cost_basis, CostBasis::Estimated);
    assert_eq!(changed.tokens.input.0, Some(10_000));
    assert_eq!(changed.equivalent_cost_micros, Some(10_000));
    let summary = summarize(&[changed], &TotalsFilter::default(), &[]);
    assert_eq!(summary.total.estimated_turns, 1);
    assert_eq!(summary.total.session_changed_turns, 1);
    // The resumed session's baseline is dropped; the new one is seeded with what it reported.
    assert_eq!(fx.watermark_costs(), json!({"s2": 100_000}));
    assert_eq!(
        fx.claude_cost_turn("wf", "s2", Some("s2"), Some(250_000)),
        Some(format_usd(150_000))
    );
    let budget = fx.hub.budget_status(None).unwrap();
    assert_eq!(budget["totals"]["estimated_usd"]["micros"], 10_000);
    assert_eq!(budget["totals"]["actual_usd"]["micros"], 650_000);
}

/// One model's line in a Claude `result`'s `modelUsage`: on a resumed session its tokens and
/// `costUSD` are the session's totals so far.
struct ModelLine {
    model: &'static str,
    input: u64,
    cached: u64,
    cache_write: u64,
    output: u64,
    cost_usd: f64,
}

/// A one-model line whose cost is the session's total, with no tokens.
fn line(cost_usd: f64) -> ModelLine {
    ModelLine {
        model: "claude-haiku-4-5",
        input: 0,
        cached: 0,
        cache_write: 0,
        output: 0,
        cost_usd,
    }
}

/// A Claude `result` frame as the CLI sends it. `total_usd` is its `total_cost_usd`, left out
/// when `None`.
fn claude_result(session: &str, total_usd: Option<f64>, models: &[ModelLine]) -> TurnOutcome {
    let model_usage: serde_json::Map<String, Value> = models
        .iter()
        .map(|m| {
            (
                m.model.to_owned(),
                json!({
                    "inputTokens": m.input, "outputTokens": m.output,
                    "cacheReadInputTokens": m.cached, "cacheCreationInputTokens": m.cache_write,
                    "costUSD": m.cost_usd
                }),
            )
        })
        .collect();
    let mut frame = json!({
        "type": "result", "subtype": "success", "is_error": false, "result": "done",
        "session_id": session, "usage": {"input_tokens": 0, "output_tokens": 0},
        "modelUsage": model_usage
    });
    if let Some(total) = total_usd {
        frame["total_cost_usd"] = json!(total);
    }
    claude_result_from_value(&frame).unwrap()
}

/// What the Claude driver reports for a `result` with no `total_cost_usd`: the summed
/// per-model `costUSD`, as an incremental cost.
fn summed_model_costs(mut outcome: TurnOutcome) -> TurnOutcome {
    let sum = outcome
        .model_usage
        .iter()
        .filter_map(|e| e.reported_cost_micros)
        .sum::<Micros>();
    outcome.reported_cost_micros = Some(sum);
    outcome.reported_cost_is_incremental = true;
    outcome
}

fn has_note(record: &TurnUsageRecord, note: &str) -> bool {
    record.cost_notes.iter().any(|n| n == note)
}

impl Fixture {
    /// One step of the run `wf-run` in a session of its own, the way a run's roles take their
    /// turns: a fresh session, or (`resume`) the step's own earlier session.
    fn claude_step(&self, outcome: TurnOutcome, resume: Option<&str>) -> TurnUsageRecord {
        self.claude_step_in("wf-run", outcome, resume)
    }

    fn claude_step_in(
        &self,
        workflow: &str,
        outcome: TurnOutcome,
        resume: Option<&str>,
    ) -> TurnUsageRecord {
        let account = self.factory.account("claude-work");
        account.next_turn(outcome);
        let mut turn = Self::claude_turn_spec(workflow);
        turn.fresh_session = true;
        turn.resume_session_if_same = resume.map(|thread| {
            (
                "claude-work".to_owned(),
                "claude-haiku-4-5".to_owned(),
                thread.to_owned(),
            )
        });
        let result = self.hub.run_turn(turn).unwrap();
        assert_eq!(result["status"], "completed");
        assert_eq!(
            account
                .requests()
                .last()
                .unwrap()
                .native_thread_id
                .as_deref(),
            resume
        );
        self.records().pop().unwrap()
    }

    /// Reopens the saved state in a new hub, as a daemon restart does. Returns the old home,
    /// to be kept until the test ends.
    fn reopen(&mut self) -> tempfile::TempDir {
        let restored = tempfile::tempdir().unwrap();
        std::fs::create_dir(restored.path().join("providers")).unwrap();
        std::fs::copy(
            self.dir.path().join("providers/state.json"),
            restored.path().join("providers/state.json"),
        )
        .unwrap();
        self.hub = Fixture::open(restored.path(), &self.factory, &self.events);
        std::mem::replace(&mut self.dir, restored)
    }
}

fn cost(r: &TurnUsageRecord) -> (Option<Micros>, Option<String>) {
    (
        r.equivalent_cost_micros,
        r.provider_reported_cost_usd.clone(),
    )
}

fn reported(v: Micros) -> (Option<Micros>, Option<String>) {
    (Some(v), Some(format_usd(v)))
}

/// Benchmark finding 6: a developer turn that resumed its session after architect turns in
/// other sessions of the same run recorded the session's running total ($4.045698) as its
/// cost. Its cost is the rise over the session's previous total ($3.399103), also after a
/// daemon restart.
#[test]
fn a_resumed_claude_session_keeps_its_previous_total_across_other_sessions_of_the_run() {
    let mut fx = Fixture::with_billing(Billing::Api);
    let step = |fx: &Fixture, session: &str, resume, total: f64| {
        // The session's output grows with its cost, so a turn that spent has a token share.
        let session_line = ModelLine {
            output: (total * 1_000.0) as u64,
            ..line(total)
        };
        fx.claude_step(claude_result(session, Some(total), &[session_line]), resume)
    };
    assert_eq!(cost(&step(&fx, "dev", None, 3.399103)), reported(3_399_103));
    assert_eq!(
        cost(&step(&fx, "arch-1", None, 0.510213)),
        reported(510_213)
    );
    assert_eq!(
        cost(&step(&fx, "dev", Some("dev"), 4.045698)),
        reported(646_595)
    );
    let _before_restart = fx.reopen();
    assert_eq!(
        cost(&step(&fx, "arch-2", None, 0.410244)),
        reported(410_244)
    );
    let last = step(&fx, "dev", Some("dev"), 4.299162);
    assert_eq!(cost(&last), reported(253_464));
    // The model's share is the turn's cost too, not the session's total.
    assert_eq!(last.trace.model_usage[0].cost_micros, Some(253_464));
    // A total that did not move is a turn that cost nothing.
    assert_eq!(cost(&step(&fx, "dev", Some("dev"), 4.299162)), reported(0));
    let budget = fx.hub.budget_status(None).unwrap();
    assert_eq!(
        budget["totals"]["actual_usd"]["micros"],
        3_399_103 + 510_213 + 646_595 + 410_244 + 253_464
    );
}

/// The tokens of a resumed turn are its share of the session's: the run's developer session
/// had read 6,032,577 cached tokens before the turn and 7,786,812 after it.
#[test]
fn a_resumed_claude_turn_records_its_share_of_the_session_tokens() {
    let fx = Fixture::with_billing(Billing::Api);
    let session = |cost_usd, input, cached, cache_write, output| ModelLine {
        model: "claude-haiku-4-5",
        input,
        cached,
        cache_write,
        output,
        cost_usd,
    };
    let before = session(3.399103, 131, 6_032_577, 180_210, 36_325);
    fx.claude_step(claude_result("dev", Some(3.399103), &[before]), None);
    let after = session(4.045698, 146, 7_786_812, 209_944, 40_410);
    let record = fx.claude_step(claude_result("dev", Some(4.045698), &[after]), Some("dev"));
    let share = TokenUsage {
        input_tokens: 15,
        output_tokens: 4_085,
        cached_input_tokens: 1_754_235,
        reasoning_tokens: 0,
        cache_write_input_tokens: 29_734,
    };
    assert_eq!(record.trace.model_usage[0].usage, share);
    assert_eq!(record.tokens.input.0, Some(15));
    assert_eq!(record.tokens.output.0, Some(4_085));
    assert_eq!(record.tokens.cache_read.0, Some(1_754_235));
    assert_eq!(record.tokens.cache_write.0, Some(29_734));
    assert_eq!(cost(&record), reported(646_595));
}

/// When a resumed session's previous totals are unknown (evicted, or its last turn failed or
/// reported no total), its numbers span earlier turns: none is recorded or priced as the turn's.
#[test]
fn a_resumed_claude_session_without_a_previous_total_has_no_cost_or_tokens() {
    let fx = Fixture::with_billing(Billing::Api);
    fx.set_claude_price();
    let session = ModelLine {
        input: 7_786_958,
        output: 40_410,
        ..line(4.045698)
    };
    let record = fx.claude_step(
        claude_result("dev", Some(4.045698), &[session]),
        Some("dev"),
    );
    assert_eq!(cost(&record), (None, None));
    assert!(
        has_note(&record, cost_note::SESSION_BASELINE_UNKNOWN),
        "{:?}",
        record.cost_notes
    );
    assert_eq!(record.cost_basis, CostBasis::Estimated);
    assert!(!record.tokens.any_reported());
    assert!(record.trace.model_usage.is_empty());
    let budget = fx.hub.budget_status(None).unwrap();
    assert_eq!(budget["totals"]["actual_usd"]["micros"], 0);
    assert_eq!(budget["totals"]["estimated_usd"]["micros"], 0);
    let summary = summarize(&fx.records(), &TotalsFilter::default(), &[]);
    assert_eq!(summary.total.estimated_turns, 1);
    // The totals it reported are the baseline for the session's next turn.
    let next = ModelLine {
        input: 7_787_000,
        output: 41_000,
        ..line(4.1)
    };
    let record = fx.claude_step(claude_result("dev", Some(4.1), &[next]), Some("dev"));
    assert_eq!(cost(&record), reported(54_302));
    assert_eq!(record.tokens.input.0, Some(42));
    assert_eq!(record.tokens.output.0, Some(590));
}

/// A failed resumed turn whose session numbers could not be split is still recorded: no cost,
/// no tokens, the note, and how it ended. Its totals seed the session's next turn.
#[test]
fn a_failed_resumed_claude_turn_without_a_baseline_is_still_recorded() {
    for (kind, status) in [
        (ErrorKind::Unknown, "failed"),
        (ErrorKind::Cancelled, "cancelled"),
    ] {
        failed_resumed_turn_is_recorded(kind, status);
    }
}

fn failed_resumed_turn_is_recorded(kind: ErrorKind, status: &str) {
    let fx = Fixture::with_billing(Billing::Api);
    let partial = claude_result("dev", Some(4.045698), &[line(4.045698)]);
    fx.factory.account("claude-work").fail_next_turn(
        ProviderError::new(kind, "the turn ended early").with_partial_outcome(partial),
    );
    let mut turn = Fixture::claude_turn_spec("wf-run");
    turn.fresh_session = true;
    turn.resume_session_if_same = Some((
        "claude-work".to_owned(),
        "claude-haiku-4-5".to_owned(),
        "dev".to_owned(),
    ));
    // A cancel is Tamma's only when its control was cancelled; otherwise the tool stopped.
    let control = TurnControl::new();
    let cancel = control.clone();
    let exec = TurnExecutionContext::new(Arc::new(FnSink(move |event| {
        if kind == ErrorKind::Cancelled && matches!(event, TurnEvent::TurnFailed(_)) {
            cancel.cancel();
        }
    })))
    .with_control(control);
    let result = fx.hub.run_turn_streaming(turn, &exec).unwrap();
    assert_eq!(result["status"], "failed");
    assert_eq!(result["error"]["kind"], json!(kind));
    let records = fx.records();
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(cost(record), (None, None));
    assert!(!record.tokens.any_reported());
    assert!(has_note(record, cost_note::SESSION_BASELINE_UNKNOWN));
    assert_eq!(record.cost_basis, CostBasis::Estimated);
    assert_eq!(record.trace.status.as_deref(), Some(status));
    assert_eq!(record.trace.error_code, Some(kind));
    let summary = summarize(&records, &TotalsFilter::default(), &[]);
    assert_eq!(summary.total.turns, 1);
    assert_eq!(summary.total.estimated_turns, 1);
    let next = fx.claude_step(claude_result("dev", Some(4.1), &[line(4.1)]), Some("dev"));
    assert_eq!(cost(&next), reported(54_302));
    assert_eq!(next.trace.status, None);
}

/// A resumed `result` with no `total_cost_usd` gives no share: the driver's sum of the
/// per-model `costUSD` is the session's total, never the turn's.
#[test]
fn a_resumed_claude_turn_without_a_session_total_is_unknown_not_its_model_costs() {
    let fx = Fixture::with_billing(Billing::Api);
    let first = fx.claude_step(
        summed_model_costs(claude_result("dev", None, &[line(0.1)])),
        None,
    );
    assert_eq!(cost(&first), reported(100_000));
    let second = fx.claude_step(
        summed_model_costs(claude_result("dev", None, &[line(0.25)])),
        Some("dev"),
    );
    assert_eq!(cost(&second), (None, None));
    // Its baseline is intact: the cost is not lost, only reported with the next total.
    assert!(has_note(&second, cost_note::SESSION_TOTAL_NOT_REPORTED));
    assert!(!has_note(&second, cost_note::SESSION_BASELINE_UNKNOWN));
    // The session's baseline stays: the next total holds that turn's spend too, and says so.
    for (total, expected, includes) in [(0.4, 300_000, true), (0.45, 50_000, false)] {
        let record = fx.claude_step(
            claude_result("dev", Some(total), &[line(total)]),
            Some("dev"),
        );
        assert_eq!(cost(&record), reported(expected));
        assert_eq!(
            has_note(&record, cost_note::INCLUDES_INTERRUPTED_TURN),
            includes
        );
    }
    let budget = fx.hub.budget_status(None).unwrap();
    assert_eq!(budget["totals"]["actual_usd"]["micros"], 450_000);
}

/// A resumed turn that ran two models (the main model and a helper) has its cost on the turn:
/// each model gets its share of the tokens, unpriced, so no split can disagree with the cost.
#[test]
fn a_resumed_two_model_claude_turn_puts_its_cost_on_the_turn() {
    let fx = Fixture::with_billing(Billing::Api);
    let models = |sonnet: (u64, f64), haiku: (u64, f64)| {
        [
            ModelLine {
                model: "claude-sonnet-4-5",
                output: sonnet.0,
                ..line(sonnet.1)
            },
            ModelLine {
                model: "claude-haiku-4-5",
                output: haiku.0,
                ..line(haiku.1)
            },
            // A model the session used before but not in this turn.
            ModelLine {
                model: "claude-opus-4-5",
                output: 70,
                ..line(0.0)
            },
        ]
    };
    let first = fx.claude_step(
        claude_result("dev", Some(0.32), &models((1_000, 0.30), (200, 0.02))),
        None,
    );
    assert_eq!(cost(&first), reported(320_000));
    let record = fx.claude_step(
        claude_result("dev", Some(0.55), &models((2_500, 0.50), (500, 0.05))),
        Some("dev"),
    );
    assert_eq!(cost(&record), reported(230_000));
    assert!(
        !has_note(&record, cost_note::SPLIT_MISMATCH),
        "{:?}",
        record.cost_notes
    );
    let entry = |model: &str| {
        record
            .trace
            .model_usage
            .iter()
            .find(|e| e.model == model)
            .unwrap()
            .clone()
    };
    assert_eq!(entry("claude-sonnet-4-5").usage.output_tokens, 1_500);
    assert_eq!(entry("claude-haiku-4-5").usage.output_tokens, 300);
    assert_eq!(entry("claude-sonnet-4-5").cost_micros, None);
    assert_eq!(entry("claude-haiku-4-5").cost_micros, None);
    assert_eq!(entry("unknown").cost_micros, Some(230_000));
    // A model with no share this turn is not one of its models.
    assert!(!record
        .trace
        .model_usage
        .iter()
        .any(|e| e.model == "claude-opus-4-5"));
    let by_model = summarize([&record], &TotalsFilter::default(), &[GroupBy::Model]);
    let groups = &by_model.groups[&GroupBy::Model];
    assert_eq!(
        groups.iter().map(|g| g.equivalent_cost_micros).sum::<i64>(),
        230_000
    );
    // The token shares are not unpriced models: the turn's cost is the provider's.
    for group in groups {
        assert_eq!(group.price_unknown_turns, 0, "{}", group.key);
        assert_eq!(group.incomplete_pricing_turns, 0, "{}", group.key);
        assert!(group.unpriced_models.is_empty(), "{}", group.key);
        assert_eq!(group.turns, 1, "{}", group.key);
        assert_eq!(
            group.list_price_turns, 1,
            "{} {:?}",
            group.key, record.cost_basis
        );
    }
}

impl Fixture {
    fn edit_state(&self, edit: impl FnOnce(&mut Value)) {
        let path = self.dir.path().join("providers/state.json");
        let mut saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        edit(&mut saved);
        std::fs::write(&path, serde_json::to_vec(&saved).unwrap()).unwrap();
    }
}

/// The cap on kept sessions (4096 per account) evicts the one touched longest ago. Here the
/// live session sorts first by id but is not the oldest: it keeps its baseline.
#[test]
fn the_claude_session_cap_evicts_the_oldest_session_not_the_first_by_id() {
    let mut fx = Fixture::with_billing(Billing::Api);
    let new_session = |fx: &Fixture, workflow: &str, session: &str| {
        fx.claude_step_in(
            workflow,
            claude_result(session, Some(0.1), &[line(0.1)]),
            None,
        );
    };
    new_session(&fx, "wf-run", "00-live");
    fx.edit_state(|saved| {
        let account = saved["claude_session_totals"]["claude-work"]
            .as_object_mut()
            .unwrap();
        account["00-live"]["seq"] = json!(10_000);
        account.insert("zz-old".into(), json!({"cost_micros": 1, "seq": 0}));
        for n in 0..4095 {
            account.insert(format!("s-{n:04}"), json!({"cost_micros": 1, "seq": n + 2}));
        }
    });
    let _before = fx.reopen();
    new_session(&fx, "wf-new", "fresh");
    let kept = fx.watermark_costs();
    let kept = kept.as_object().unwrap();
    assert_eq!(kept.len(), 4096);
    assert!(kept.contains_key("00-live"));
    assert!(kept.contains_key("fresh"));
    assert!(!kept.contains_key("zz-old"));
    assert!(!kept.contains_key("s-0000"));
    let resumed = fx.claude_step(
        claude_result("00-live", Some(0.35), &[line(0.35)]),
        Some("00-live"),
    );
    assert_eq!(cost(&resumed), reported(250_000));
}

/// A turn whose Claude process gave two results (a queued steer ran as a follow-up), recorded
/// from a real process: both report the session's running totals. The turn's own tokens are
/// the last result's, and the session's next resume is charged the exact difference.
#[test]
fn a_turn_with_two_claude_results_keeps_the_last_as_the_session_totals() {
    let fx = Fixture::with_billing(Billing::Api);
    let frames: Vec<Value> = include_str!("fixtures/claude-two-results.jsonl")
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let first = claude_result_from_value(&frames[0]).unwrap();
    let second = claude_result_from_value(&frames[1]).unwrap();
    let turn = tamma_providers::drivers::claude::merge_outcome(first, second);
    let record = fx.claude_step(turn, None);
    let haiku = |r: &TurnUsageRecord| {
        r.trace
            .model_usage
            .iter()
            .find(|e| e.model == "claude-haiku-4-5")
            .map(|e| e.usage)
    };
    // 153 + 40 output tokens across the two results, not 153 + 193.
    assert_eq!(haiku(&record).unwrap().output_tokens, 193);
    assert_eq!(haiku(&record).unwrap().cache_write_input_tokens, 7_502);
    let total = |frame: &Value| (frame["total_cost_usd"].as_f64().unwrap() * 1e6).round() as i64;
    assert_eq!(cost(&record), reported(total(&frames[1])));

    // The next turn resumes the session: its result's totals hold this turn's on top.
    let mut next = frames[1].clone();
    next["total_cost_usd"] = json!(frames[1]["total_cost_usd"].as_f64().unwrap() + 0.002);
    let line = &mut next["modelUsage"]["claude-haiku-4-5"];
    for (key, more) in [
        ("inputTokens", 10),
        ("outputTokens", 60),
        ("cacheReadInputTokens", 7_502),
    ] {
        line[key] = json!(line[key].as_u64().unwrap() + more);
    }
    let resumed = fx.claude_step(
        claude_result_from_value(&next).unwrap(),
        Some("session-placeholder"),
    );
    assert!(
        !has_note(&resumed, cost_note::SESSION_BASELINE_UNKNOWN),
        "{:?}",
        resumed.cost_notes
    );
    assert_eq!(cost(&resumed), reported(total(&next) - total(&frames[1])));
    let share = haiku(&resumed).unwrap();
    assert_eq!(
        (
            share.input_tokens,
            share.output_tokens,
            share.cached_input_tokens
        ),
        (10, 60, 7_502)
    );
    // The helper model that did nothing this turn has no share.
    assert_eq!(resumed.trace.model_usage.len(), 1);
}

/// `claude_cost_totals` as builds up to 0.1.70 read it: plain costs, and any other shape fails
/// the whole state.
#[derive(serde::Deserialize)]
struct OlderState {
    #[serde(default)]
    claude_cost_totals:
        std::collections::BTreeMap<String, std::collections::BTreeMap<String, Micros>>,
}

impl Fixture {
    fn saved_state(&self) -> Value {
        serde_json::from_slice(
            &std::fs::read(self.dir.path().join("providers/state.json")).unwrap(),
        )
        .unwrap()
    }
}

/// This build writes each session's cost total under `claude_cost_totals` in the plain shape
/// too, so a downgraded build loads the state and charges a resume the difference.
#[test]
fn a_downgraded_build_reads_exact_claude_session_costs() {
    let mut fx = Fixture::with_billing(Billing::Api);
    let dev = |total: f64| claude_result("dev", Some(total), &[line(total)]);
    fx.claude_step(dev(3.399103), None);
    let saved = fx.saved_state();
    let older: OlderState = serde_json::from_value(saved).unwrap();
    assert_eq!(older.claude_cost_totals["claude-work"]["dev"], 3_399_103);
    // An older build saves only that key: from it, the next resume is charged the difference.
    fx.edit_state(|saved| {
        saved
            .as_object_mut()
            .unwrap()
            .remove("claude_session_totals");
    });
    let _before = fx.reopen();
    let resumed = fx.claude_step(dev(4.045698), Some("dev"));
    assert_eq!(cost(&resumed), reported(646_595));
    let older: OlderState = serde_json::from_value(fx.saved_state()).unwrap();
    assert_eq!(older.claude_cost_totals["claude-work"]["dev"], 4_045_698);
    assert_eq!(fx.watermark_costs(), json!({"dev": 4_045_698}));
}

/// Both keys: a session in `claude_session_totals` keeps that baseline; one only under the old
/// key gets its cost. An old-key value that is not a plain cost is skipped, not a failed load.
#[test]
fn claude_session_totals_merge_both_keys_and_skip_values_of_another_shape() {
    let mut fx = Fixture::with_billing(Billing::Api);
    let step = |fx: &Fixture, session: &str, resume, total: f64| {
        fx.claude_step_in(
            &format!("wf-{session}"),
            claude_result(session, Some(total), &[line(total)]),
            resume,
        )
    };
    step(&fx, "s1", None, 0.5);
    fx.edit_state(|saved| {
        saved["claude_cost_totals"] = json!({"claude-work": {
            "s1": 999_999, "s2": 300_000, "s3": {"cost_micros": 100_000, "seq": 7}
        }});
    });
    let _before = fx.reopen();
    assert_eq!(cost(&step(&fx, "s1", Some("s1"), 0.8)), reported(300_000));
    assert_eq!(cost(&step(&fx, "s2", Some("s2"), 0.45)), reported(150_000));
    let s3 = step(&fx, "s3", Some("s3"), 0.4);
    assert_eq!(cost(&s3), (None, None));
    assert!(has_note(&s3, cost_note::SESSION_BASELINE_UNKNOWN));
}

/// When the save that marks a dispatched resume fails, the turn does not run and the baseline
/// is as it was: the next resume's share does not claim an interrupted turn.
#[cfg(unix)]
#[test]
fn a_failed_dispatch_save_restores_the_claude_baseline() {
    use std::os::unix::fs::PermissionsExt;
    let fx = Fixture::with_billing(Billing::Api);
    let dev = |total: f64| claude_result("dev", Some(total), &[line(total)]);
    fx.claude_step(dev(0.5), None);
    let providers = fx.dir.path().join("providers");
    let writable = std::fs::metadata(&providers).unwrap().permissions();
    std::fs::set_permissions(&providers, std::fs::Permissions::from_mode(0o555)).unwrap();
    let mut turn = Fixture::claude_turn_spec("wf-run");
    turn.fresh_session = true;
    turn.resume_session_if_same = Some((
        "claude-work".to_owned(),
        "claude-haiku-4-5".to_owned(),
        "dev".to_owned(),
    ));
    let failed = fx.hub.run_turn(turn);
    std::fs::set_permissions(&providers, writable).unwrap();
    assert!(!failed.is_ok_and(|result| result["status"] == "completed"));
    let resumed = fx.claude_step(dev(0.8), Some("dev"));
    assert_eq!(cost(&resumed), reported(300_000));
    assert!(!has_note(&resumed, cost_note::INCLUDES_INTERRUPTED_TURN));
}

#[test]
fn tamma_turns_are_recorded_with_the_model_that_actually_ran() {
    let fx = Fixture::new();
    // The account default is used (nothing asked for a model); the tool reports what it ran.
    fx.factory.account("claude-work").next_turn(outcome(
        Some("claude-sonnet-4-5-20250929"),
        TokenUsage {
            input_tokens: 1_000_000,
            output_tokens: 100_000,
            cached_input_tokens: 0,
            reasoning_tokens: 0,
            cache_write_input_tokens: 0,
        },
        Some(UsageReported::all()),
    ));
    let r = fx.run("orc", Some("run-1"));
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["model_reported"], "claude-sonnet-4-5-20250929", "{r}");
    let recs = fx.records();
    assert_eq!(recs.len(), 1, "one record per completed turn");
    let rec = &recs[0];
    assert_eq!(rec.role, "orchestrator", "Tamma's own turns are recorded");
    assert_eq!(rec.run_id.as_deref(), Some("run-1"));
    assert_eq!(rec.project_id.as_deref(), Some("p1"));
    assert_eq!(rec.agent_id, "agent-orc");
    assert_eq!(rec.account_id, "claude-work");
    assert_eq!(rec.model, "claude-sonnet-4-5-20250929");
    assert_eq!(serde_json::to_value(rec.model_source).unwrap(), "reported");
    assert_eq!(rec.price_model.as_deref(), Some("claude-sonnet-4-5"));
    assert_eq!(serde_json::to_value(rec.cost_basis).unwrap(), "list_price");
    // 1M × $3 + 0.1M × $15.
    assert_eq!(rec.equivalent_cost_micros, Some(4_500_000));
    assert_eq!(rec.unit_prices_per_mtok.input, Some(3.0));
    assert_eq!(rec.price_table_version, fx.hub.pricing().version());
    assert!(rec.duration_ms.is_some());
    let completed = fx
        .events
        .lock()
        .unwrap()
        .iter()
        .find(|e| e.event_type == tamma_providers::events::TURN_COMPLETED)
        .map(|e| e.payload.clone())
        .unwrap();
    assert_eq!(completed["actualModel"], "claude-sonnet-4-5-20250929");
    // Nothing asked for a model, so none is named as requested.
    assert!(rec.trace.requested_model.is_none(), "{rec:?}");

    // A turn that asked for one model and ran another records both.
    fx.factory.account("claude-work").next_turn(outcome(
        Some("claude-sonnet-4-5-20250929"),
        TokenUsage {
            input_tokens: 10,
            ..TokenUsage::default()
        },
        Some(UsageReported::all()),
    ));
    let pinned = fx
        .hub
        .run_turn(spec(json!({
            "workflow_id": "wf-pinned", "role": "orc", "input": "go",
            "model": {"instance_id": "claude-work", "model": "claude-haiku-4-5"}
        })))
        .unwrap();
    assert_eq!(pinned["status"], "completed", "{pinned}");
    let rec = fx.records().pop().unwrap();
    assert_eq!(rec.model, "claude-sonnet-4-5-20250929");
    assert_eq!(
        rec.trace.requested_model.as_deref(),
        Some("claude-haiku-4-5")
    );
}

#[test]
fn a_turn_that_waited_for_the_person_records_how_long() {
    use tamma_providers::driver::{CollectingSink, PersonWaitClock, TurnExecutionContext};
    let fx = Fixture::new();
    let clock = Arc::new(PersonWaitClock::default());
    let during = clock.clone();
    fx.factory.account("claude-work").next_turn_from(move |_| {
        let wait = during.begin();
        std::thread::sleep(std::time::Duration::from_millis(30));
        wait.answered();
        outcome(
            Some("claude-haiku-4-5"),
            TokenUsage {
                input_tokens: 10,
                ..TokenUsage::default()
            },
            Some(UsageReported::all()),
        )
    });
    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new())).with_person_wait(clock);
    let r = fx
        .hub
        .run_turn_streaming(
            spec(json!({"workflow_id": "wf-wait", "role": "orc", "input": "go"})),
            &exec,
        )
        .unwrap();
    assert_eq!(r["status"], "completed", "{r}");
    let rec = fx.records().pop().unwrap();
    let waited = rec.trace.person_wait_ms.expect("the wait is recorded");
    assert!(waited >= 30, "{waited}");
    assert!(rec.duration_ms.unwrap_or_default() >= waited, "{rec:?}");
}

/// A failed attempt that spent tokens records them, and the time it waited on a person, like
/// a finished one: its duration includes the wait.
#[test]
fn a_failed_attempt_that_waited_for_the_person_records_how_long() {
    use tamma_providers::driver::{
        ApprovalDecision, ApprovalHandler, ApprovalRequest, CollectingSink, PersonWaitClock,
    };
    use tamma_providers::drivers::InteractiveTurn;

    /// Answers each tool call after a person took 30 ms.
    struct SlowPerson(Arc<PersonWaitClock>);
    impl ApprovalHandler for SlowPerson {
        fn decide(&self, _req: &ApprovalRequest) -> ApprovalDecision {
            let wait = self.0.begin();
            std::thread::sleep(std::time::Duration::from_millis(30));
            wait.answered();
            ApprovalDecision::AllowOnce
        }
    }

    let fx = Fixture::new();
    fx.factory
        .account("claude-work")
        .next_interactive_turn(InteractiveTurn {
            approval_tool: Some("Bash".into()),
            usage_so_far: vec![TokenUsage {
                input_tokens: 12,
                output_tokens: 2,
                ..TokenUsage::default()
            }],
            fail: Some(ErrorKind::Unknown),
            ..Default::default()
        });
    let clock = Arc::new(PersonWaitClock::default());
    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()))
        .with_approvals(Arc::new(SlowPerson(clock.clone())))
        .with_person_wait(clock);
    let r = fx
        .hub
        .run_turn_streaming(
            spec(json!({"workflow_id": "wf-wait-failed", "role": "orc", "input": "go"})),
            &exec,
        )
        .unwrap();
    assert_eq!(r["status"], "failed", "{r}");
    let rec = fx.records().pop().expect("the spent tokens are recorded");
    assert_eq!(json!(rec.tokens)["input"], 12, "{rec:?}");
    let waited = rec.trace.person_wait_ms.expect("the wait is recorded");
    assert!(waited >= 30, "{waited}");
    assert!(rec.duration_ms.unwrap_or_default() >= waited, "{rec:?}");
}

impl Fixture {
    /// Runs one implementer turn whose tool reports `reported` (or nothing), asking for
    /// `requested` (or nothing), and returns its record and its `FINISH` payload.
    fn finish(&self, requested: Option<&str>, reported: Option<&str>) -> (TurnUsageRecord, Value) {
        self.finish_on("claude-work", requested, reported)
    }

    fn finish_on(
        &self,
        instance: &str,
        requested: Option<&str>,
        reported: Option<&str>,
    ) -> (TurnUsageRecord, Value) {
        self.factory
            .account(instance)
            .next_turn(outcome(reported, TokenUsage::default(), None));
        let mut turn = json!({"workflow_id": "wf-model", "role": "implementer", "input": "go"});
        if instance != "claude-work" || requested.is_some() {
            turn["model"] = json!({"instance_id": instance, "model": requested.unwrap_or("")});
        }
        let r = self.hub.run_turn(spec(turn)).unwrap();
        assert_eq!(r["status"], "completed", "{r}");
        *self.last_result.lock().unwrap() = Some(r);
        let finish = self
            .events
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|e| e.event_type == tamma_providers::events::TURN_COMPLETED)
            .map(|e| e.payload.clone())
            .unwrap();
        (self.records().pop().unwrap(), finish)
    }
}

/// `actualModel` is present only when the tool reported the model, and is then exactly that.
/// Otherwise the usage record's `model` stays `"unknown"` (`model_source = "unresolved"`) while
/// `resolvedModel` / `resolvedModelSource` keep the separate routing/catalog hint.
fn assert_actual_only_when_reported(rec: &TurnUsageRecord, finish: &Value, source: &str) {
    match source {
        "reported" => {
            assert_eq!(json_source(rec), "reported");
            assert_eq!(finish["modelSource"], "reported");
            assert_eq!(finish["actualModel"], rec.model.as_str());
        }
        "unresolved" => {
            assert_eq!(json_source(rec), "unresolved");
            assert_eq!(finish["modelSource"], "unresolved");
            assert_eq!(rec.model, "unknown");
            assert!(
                finish.get("actualModel").is_none(),
                "{:?}",
                finish.get("actualModel")
            );
            assert!(
                finish.get("resolvedModel").is_none(),
                "{:?}",
                finish.get("resolvedModel")
            );
            assert_eq!(finish["resolvedModelSource"], "unresolved");
        }
        _ => {
            assert_eq!(json_source(rec), "unresolved");
            assert_eq!(finish["modelSource"], "unresolved");
            assert_eq!(rec.model, "unknown");
            assert!(
                finish.get("actualModel").is_none(),
                "{:?}",
                finish.get("actualModel")
            );
            assert!(
                finish.get("resolvedModel").is_some(),
                "{:?}",
                finish.get("resolvedModel")
            );
            assert_eq!(finish["resolvedModelSource"], source);
        }
    }
}

#[test]
fn finish_actual_model_is_the_reported_model() {
    let fx = Fixture::new();
    let (rec, finish) = fx.finish(Some("claude-haiku-4-5"), Some("claude-opus-4-1"));
    assert_actual_only_when_reported(&rec, &finish, "reported");
    assert_eq!(finish["actualModel"], "claude-opus-4-1");
    assert_eq!(finish["model"], "claude-haiku-4-5");
}

/// The tool reports a different model than Tamma asked it for: each stored field holds its
/// own kind, and the result the workflows read does too.
#[test]
fn a_reported_model_other_than_the_resolved_one_keeps_each_kind_apart() {
    let fx = Fixture::new();
    let (rec, finish) = fx.finish(Some("claude-haiku-4-5"), Some("claude-opus-4-1"));
    assert_eq!(finish["model"], "claude-haiku-4-5");
    assert_eq!(finish["requestedModel"], "claude-haiku-4-5");
    assert_eq!(finish["resolvedModel"], "claude-haiku-4-5");
    assert_eq!(finish["resolvedModelSource"], "selected");
    assert_eq!(finish["actualModel"], "claude-opus-4-1");
    assert_eq!(finish["modelSource"], "reported");
    // The usage record is priced on the model that ran.
    assert_eq!(rec.model, "claude-opus-4-1");
    let result = fx.last_result.lock().unwrap().clone().unwrap();
    assert_eq!(result["model_requested"], "claude-haiku-4-5");
    assert_eq!(result["model_resolved"], "claude-haiku-4-5");
    assert_eq!(result["model_reported"], "claude-opus-4-1");
    assert!(
        result.get("model_used").is_none(),
        "{:?}",
        result.get("model_used")
    );
}

/// Nothing reported: the result the workflows read has no reported model, never the resolved
/// one in its place.
#[test]
fn an_unreported_turn_result_has_no_reported_model() {
    let fx = Fixture::new();
    let _ = fx.finish(Some("claude-haiku-4-5"), None);
    let result = fx.last_result.lock().unwrap().clone().unwrap();
    assert_eq!(result["model_resolved"], "claude-haiku-4-5");
    assert!(
        result["model_reported"].is_null(),
        "{}",
        result["model_reported"]
    );
}

#[test]
fn finish_has_no_actual_model_when_only_the_selection_is_known() {
    let fx = Fixture::new();
    let (rec, finish) = fx.finish(Some("claude-haiku-4-5"), None);
    assert_actual_only_when_reported(&rec, &finish, "selected");
    assert_eq!(finish["resolvedModel"], "claude-haiku-4-5");
}

#[test]
fn finish_has_no_actual_model_when_only_the_account_default_is_known() {
    let fx = Fixture::new();
    fx.hub
        .update(spec(
            json!({"instance_id": "claude-work", "default_model": "claude-sonnet-4-5"}),
        ))
        .unwrap();
    let (rec, finish) = fx.finish(None, None);
    assert_actual_only_when_reported(&rec, &finish, "account_default");
    assert_eq!(finish["resolvedModel"], "claude-sonnet-4-5");
}

#[test]
fn finish_has_no_actual_model_when_only_the_catalog_is_known() {
    let fx = Fixture::new();
    let (rec, finish) = fx.finish(None, None);
    assert_actual_only_when_reported(&rec, &finish, "catalog");
}

#[test]
fn finish_has_no_actual_model_when_the_model_is_a_placeholder() {
    let fx = Fixture::new();
    // Cursor has no built-in model list, so with nothing discovered the record names a
    // placeholder.
    fx.hub
        .register(spec(json!({
            "instance_id": "cursor-work", "driver": "cursor", "account": "work",
            "billing": Billing::Subscription
        })))
        .unwrap();
    let (rec, finish) = fx.finish_on("cursor-work", None, None);
    assert_actual_only_when_reported(&rec, &finish, "unresolved");
    assert_eq!(rec.model, "unknown");
}

#[test]
fn finish_never_copies_the_requested_model_into_the_actual_model() {
    let fx = Fixture::new();
    for reported in [None, Some(""), Some("   ")] {
        let (_, finish) = fx.finish(Some("claude-sonnet-4-5"), reported);
        assert_eq!(finish["model"], "claude-sonnet-4-5");
        assert!(
            finish.get("actualModel").is_none(),
            "{:?}",
            finish.get("actualModel")
        );
    }
}

fn json_source(rec: &TurnUsageRecord) -> Value {
    serde_json::to_value(rec.model_source).unwrap()
}

#[test]
fn unreported_usage_is_not_zero_and_the_account_default_is_resolved() {
    let fx = Fixture::new();
    fx.hub
        .update(spec(
            json!({"instance_id": "claude-work", "default_model": "sonnet"}),
        ))
        .unwrap();
    fx.factory
        .account("claude-work")
        .next_turn(outcome(None, TokenUsage::default(), None));
    let result = fx.run("implementer", None);
    // The tool reported no model: the result and the role event name the resolved model and
    // no reported one.
    assert_eq!(result["model_resolved"], "sonnet");
    assert!(
        result["model_reported"].is_null(),
        "{}",
        result["model_reported"]
    );
    let resolved = fx
        .events
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find(|e| e.event_type == tamma_providers::events::ROLE_RESOLVED)
        .map(|e| e.payload.clone())
        .unwrap();
    assert_eq!(resolved["resolvedModel"], "sonnet", "{resolved}");
    assert!(
        resolved["actualModel"].is_null(),
        "{}",
        resolved["actualModel"]
    );
    let rec = fx.records().pop().unwrap();
    assert!(!rec.model.is_empty(), "the model is never empty");
    // Unreported model stays "unknown" as the actual model identity; the separate pricing hint
    // resolves Claude Code's `sonnet` alias to the current generation in the price table.
    assert_eq!(rec.model, "unknown");
    assert_eq!(rec.price_model.as_deref(), Some("claude-sonnet-5-5"));
    assert_eq!(json_source(&rec), "unresolved");
    let json = serde_json::to_value(&rec).unwrap();
    assert_eq!(json["tokens"]["input"], "not_reported");
    assert_eq!(json["tokens"]["output"], "not_reported");
    assert_eq!(json["cost_basis"], "not_reported");
    assert!(json["equivalent_cost_usd"].is_null());
    assert_eq!(json["usage_source"], "none");
    assert_eq!(rec.run_id, None);
}

#[test]
fn per_role_totals_sum_to_the_run_total() {
    let fx = Fixture::new();
    let usage = |i, o| TokenUsage {
        input_tokens: i,
        output_tokens: o,
        ..TokenUsage::default()
    };
    for (role, u) in [
        ("orc", usage(2_000, 300)),
        ("implementer", usage(80_000, 9_000)),
        ("reviewer", usage(15_000, 1_200)),
        ("orc", usage(500, 40)),
    ] {
        fx.factory.account("claude-work").next_turn(outcome(
            Some("claude-sonnet-4-5"),
            u,
            Some(UsageReported::all()),
        ));
        fx.run(role, Some("run-7"));
    }
    let recs = fx.records();
    let filter = TotalsFilter {
        run_id: Some("run-7".into()),
        ..TotalsFilter::default()
    };
    let s = summarize(&recs, &filter, &[GroupBy::Role]);
    let roles = &s.groups[&GroupBy::Role];
    assert_eq!(
        roles
            .iter()
            .find(|r| r.key == "orchestrator")
            .unwrap()
            .turns,
        2
    );
    assert_eq!(roles.iter().map(|r| r.turns).sum::<u64>(), s.total.turns);
    assert_eq!(
        roles.iter().map(|r| r.equivalent_cost_micros).sum::<i64>(),
        s.total.equivalent_cost_micros
    );
    assert!(s.total.equivalent_cost_micros > 0);
}

/// A hub for one Claude account registered with `config`, every work role ranked on it, and
/// `path` as its PATH.
fn cli_hub(
    dir: &std::path::Path,
    path: &std::path::Path,
    config: Value,
) -> (Arc<ProviderHub>, Arc<ScriptedFactory>) {
    let factory = ScriptedFactory::new();
    let mut hub_config = HubConfig::new(dir.join("providers"));
    hub_config.factory = factory.clone();
    hub_config.ambient = AmbientEnv::Fixed(vec![("PATH".into(), path.display().to_string())]);
    hub_config.env_secrets = Arc::new(MemoryEnvSecrets::default());
    let hub = Arc::new(
        ProviderHub::open(
            hub_config,
            Arc::new(|_| {}),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    hub.register(spec(json!({
        "instance_id": "claude-cli", "driver": "claude", "account": "cli",
        "models": ["claude-haiku-4-5"], "billing": Billing::Api, "config": config,
    })))
    .unwrap();
    let roles: Vec<Value> = tamma_providers::roles::CanonicalRole::ALL
        .iter()
        .map(|r| json!({"role": r.as_str(), "entries": [{"instance_id": "claude-cli", "model": "claude-haiku-4-5"}]}))
        .collect();
    hub.set_roles(spec(json!({"roles": roles}))).unwrap();
    (hub, factory)
}

/// Runs one turn on `claude-cli` and returns the CLI its dispatch recorded.
fn cli_of_turn(hub: &ProviderHub, factory: &ScriptedFactory) -> tamma_providers::detect::TurnCli {
    let slot = tamma_providers::driver::CliSlot::default();
    let exec =
        TurnExecutionContext::new(Arc::new(FnSink(|_: TurnEvent| {}))).with_cli_slot(slot.clone());
    let mut turn = Fixture::claude_turn_spec("wf-cli");
    turn.model = Some(spec(
        json!({"instance_id": "claude-cli", "model": "claude-haiku-4-5"}),
    ));
    factory.account("claude-cli").next_turn(outcome(
        Some("claude-haiku-4-5"),
        TokenUsage::default(),
        None,
    ));
    let done = hub.run_turn_streaming(turn, &exec).unwrap();
    assert_eq!(done["status"], "completed", "{done}");
    let cli = slot.lock().unwrap().clone();
    cli.expect("the CLI is recorded")
}

/// Each dispatch tells the turn which CLI it runs: the account's chosen program and where it
/// is. Its version is read in the background, never by the turn: a later turn records it.
#[cfg(unix)]
#[test]
fn a_dispatch_records_the_cli_it_runs_for_the_turn() {
    let dir = tempfile::tempdir().unwrap();
    let bin_dir = tempfile::tempdir().unwrap();
    let bin = bin_dir.path().join("claude");
    tamma_core::spawn_retry::write_executable(
        &bin,
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n  echo \"2.1.337 (Claude Code)\"\n  exit 0\nfi\nexit 1\n",
    )
    .unwrap();
    let (hub, factory) = cli_hub(dir.path(), bin_dir.path(), json!({"binary": bin}));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let mut versions = Vec::new();
    loop {
        let tamma_providers::detect::TurnCli::Program {
            name,
            version,
            path,
        } = cli_of_turn(&hub, &factory)
        else {
            panic!("a program");
        };
        assert_eq!((name.as_str(), path.as_ref()), ("claude", Some(&bin)));
        versions.push(version.clone());
        if version == "2.1.337" || std::time::Instant::now() > deadline {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_eq!(
        versions.first().map(String::as_str),
        Some("unknown"),
        "{versions:?}"
    );
    assert_eq!(
        versions.last().map(String::as_str),
        Some("2.1.337"),
        "{versions:?}"
    );
}

/// On the Agent SDK, Tamma passes the SDK the `claude` it finds (the hub pins the program it
/// resolves into the turn's `binary`, which the bridge hands the SDK as its executable), so
/// that program is the one recorded. Only when Tamma finds none does the SDK run its own
/// bundled CLI: the turn says so, and never names a `claude` that didn't run.
#[cfg(unix)]
#[test]
fn rev586_agent_sdk_turn_without_binary_does_not_record_the_path_claude() {
    let bin_dir = tempfile::tempdir().unwrap();
    let claude = bin_dir.path().join("claude");
    tamma_core::spawn_retry::write_executable(&claude, "#!/bin/sh\necho \"9.9.9 (Claude Code)\"\n")
        .unwrap();
    let bridge_dir = tempfile::tempdir().unwrap();
    let bridge = bridge_dir.path().join("bridge.js");
    std::fs::write(&bridge, "").unwrap();
    let config = json!({"transport": "agent_sdk", "bridge_command": bridge});

    let dir = tempfile::tempdir().unwrap();
    let (hub, factory) = cli_hub(dir.path(), bin_dir.path(), config.clone());
    let tamma_providers::detect::TurnCli::Program { path, .. } = cli_of_turn(&hub, &factory) else {
        panic!("Tamma passes the SDK the claude it found");
    };
    assert_eq!(path, Some(claude));

    let dir = tempfile::tempdir().unwrap();
    let (hub, factory) = cli_hub(dir.path(), bridge_dir.path(), config);
    assert_eq!(
        cli_of_turn(&hub, &factory),
        tamma_providers::detect::TurnCli::Bundled
    );
}

/// A step's turn is recorded under the owner's role whose model list ran it, with its stage, step,
/// sub-thread, live turn and (when from Brain) raw `brainRole`; a plain turn adds none of those.
#[test]
fn a_step_turn_records_its_place_and_real_role_and_a_plain_turn_adds_nothing() {
    let fx = Fixture::new();
    let mut step: TurnSpec = spec(json!({
        "workflow_id": "wf-steps", "role": "planner", "task": "requirements: assess",
        "input": "go", "project_id": "p1", "run_id": "wf-steps"
    }));
    step.stage_id = Some("requirements".into());
    step.place.step_id = Some("assess-1".into());
    step.place.stage = Some("assess".into());
    step.place.brain_role = Some("planner".into());
    step.place.sub_thread_id = Some("wf-steps:requirements".into());
    step.place.live_turn_id = Some("live-1".into());
    assert_eq!(fx.hub.run_turn(step).unwrap()["status"], "completed");
    let rec = fx.records().pop().unwrap();
    assert_eq!(rec.role, "architect");
    let t = &rec.trace;
    assert_eq!(t.stage.as_deref(), Some("assess"));
    assert_eq!(t.brain_role.as_deref(), Some("planner"));
    assert_eq!(t.stage_id.as_deref(), Some("requirements"));
    assert_eq!(t.step_id.as_deref(), Some("assess-1"));
    assert_eq!(t.sub_thread_id.as_deref(), Some("wf-steps:requirements"));
    assert_eq!(t.live_turn_id.as_deref(), Some("live-1"));
    assert!(!t.resumed && t.rank_position.is_none() && t.fallback_reason.is_none());
    let resolved = fx
        .events
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find(|e| e.event_type == tamma_providers::events::ROLE_RESOLVED)
        .map(|e| e.payload.clone())
        .unwrap();
    assert_eq!(resolved["role"], "architect");
    assert_eq!(resolved["brainRole"], "planner");
    assert_eq!(resolved["stage"], "assess");
    assert!(
        resolved.get("routingRole").is_none(),
        "{:?}",
        resolved.get("routingRole")
    );
    assert!(
        resolved.get("workRole").is_none(),
        "{:?}",
        resolved.get("workRole")
    );

    // A plain turn: the record carries the owner's role (`chat`) and leaves trace fields out.
    fx.run("orc", Some("run-1"));
    let plain = serde_json::to_value(fx.records().pop().unwrap()).unwrap();
    assert_eq!(plain["role"], "orchestrator");
    for key in [
        "live_turn_id",
        "sub_thread_id",
        "stage_id",
        "step_id",
        "stage",
        "brainRole",
        "routing_role",
        "work_role",
        "requested_model",
        "resumed",
        "rank_position",
        "fallback_reason",
        "person_wait_ms",
    ] {
        assert!(plain.get(key).is_none(), "{key} left out: {plain}");
    }
    // An earlier record, stored before these fields existed, still reads.
    let mut legacy_plain = plain.clone();
    if let Some(obj) = legacy_plain.as_object_mut() {
        obj.remove("launchedModel");
        obj.remove("tokenBreakdown");
        obj.remove("costSource");
    }
    let read: TurnUsageRecord = serde_json::from_value(legacy_plain).unwrap();
    assert_eq!(read.trace, Default::default());
}

#[test]
fn ambiguous_multi_model_turn_records_unknown_and_keeps_launched_model_separate() {
    let fx = Fixture::new();
    fx.factory.account("claude-work").next_turn(TurnOutcome {
        output: "done".into(),
        native_thread_id: Some("n-ambig".into()),
        usage: TokenUsage {
            input_tokens: 100,
            output_tokens: 20_010,
            ..TokenUsage::default()
        },
        reported_cost_micros: None,
        reported_cost_is_incremental: false,
        headers: Vec::new(),
        usage_id: Some("u-ambig".into()),
        model: None,
        launched_model: Some("opus".into()),
        aux_models: vec!["claude-opus-4-1".into(), "claude-opus-4-6".into()],
        model_usage: Vec::new(),
        usage_reported: Some(UsageReported::all()),
        usage_from_session_log: false,
        session_report: None,
        single_request: false,
        tool_activity: false,
    });
    let res = fx.run("planner", Some("run-ambig"));
    assert!(res["model_reported"].is_null(), "{}", res["model_reported"]);
    let rec = fx.records().pop().unwrap();
    assert_eq!(rec.model, "unknown");
    assert_eq!(
        rec.model_source,
        tamma_providers::turn_usage::ModelSource::Unresolved
    );
    assert_eq!(rec.trace.launched_model.as_deref(), Some("opus"));
    assert_eq!(rec.trace.reported_model, None);
    assert_eq!(
        rec.trace.aux_models,
        vec!["claude-opus-4-1".to_owned(), "claude-opus-4-6".to_owned()]
    );
    let events = fx.events.lock().unwrap().clone();
    let finish = events
        .iter()
        .rev()
        .find(|e| e.event_type == tamma_providers::events::TURN_COMPLETED)
        .unwrap();
    assert_eq!(finish.payload["launchedModel"], "opus");
    assert!(finish.payload.get("actualModel").is_none(), "{finish:?}");
    assert_eq!(
        finish.payload["auxModels"],
        json!(["claude-opus-4-1", "claude-opus-4-6"])
    );
    let resolved = events
        .iter()
        .rev()
        .find(|e| e.event_type == tamma_providers::events::ROLE_RESOLVED)
        .unwrap();
    assert_eq!(resolved.payload["launchedModel"], "opus");
    assert!(resolved.payload["actualModel"].is_null(), "{resolved:?}");

    // When the provider does report a primary model, launched and reported remain two separate fields.
    fx.factory.account("claude-work").next_turn(TurnOutcome {
        output: "done".into(),
        native_thread_id: Some("n-sep".into()),
        usage: TokenUsage {
            input_tokens: 100,
            output_tokens: 50,
            ..TokenUsage::default()
        },
        reported_cost_micros: None,
        reported_cost_is_incremental: false,
        headers: Vec::new(),
        usage_id: Some("u-sep".into()),
        model: Some("claude-opus-4-6".into()),
        launched_model: Some("opus".into()),
        aux_models: vec!["claude-sonnet-4-6".into()],
        model_usage: Vec::new(),
        usage_reported: Some(UsageReported::all()),
        usage_from_session_log: false,
        session_report: None,
        single_request: false,
        tool_activity: false,
    });
    fx.run("planner", Some("run-sep"));
    let rec = fx.records().pop().unwrap();
    assert_eq!(rec.model, "claude-opus-4-6");
    assert_eq!(
        rec.model_source,
        tamma_providers::turn_usage::ModelSource::Reported
    );
    assert_eq!(rec.trace.launched_model.as_deref(), Some("opus"));
    assert_eq!(rec.trace.reported_model.as_deref(), Some("claude-opus-4-6"));
    assert_eq!(rec.trace.aux_models, vec!["claude-sonnet-4-6".to_owned()]);
}

#[test]
fn a_turn_run_through_the_registry_records_its_live_turn_and_sub_thread() {
    let fx = Fixture::new();
    let live: Arc<Mutex<Vec<ProviderEvent>>> = Arc::default();
    let sink = live.clone();
    let turns = tamma_providers::turns::ActiveTurnRegistry::new(Arc::new(move |e| {
        sink.lock().unwrap().push(e)
    }));
    let mut step: TurnSpec = spec(json!({"workflow_id": "wf-live", "role": "orc", "input": "go"}));
    step.stage_id = Some("research".into());
    let r = turns
        .run_owned(&fx.hub, step, Some("wf-live:research"), None)
        .unwrap();
    assert_eq!(r["status"], "completed", "{r}");
    let rec = fx.records().pop().unwrap();
    assert_eq!(rec.trace.sub_thread_id.as_deref(), Some("wf-live:research"));
    let live_id = rec.trace.live_turn_id.clone().expect("the live turn id");
    // The same id the registry's own events (and #532's act events) carry as `turnId`.
    let ids: Vec<String> = live
        .lock()
        .unwrap()
        .iter()
        .filter_map(|e| e.payload["turnId"].as_str().map(str::to_owned))
        .collect();
    assert!(ids.contains(&live_id), "{live_id} in {ids:?}");
}

#[test]
fn unreported_model_and_launch_only_opus_stay_unknown_with_estimated_cost() {
    use tamma_providers::turn_usage::{
        cost_note, CostBasis, CostSource, ModelSource, TokenBreakdown,
    };

    let fx = Fixture::new();
    // 1. No reported model, no selection, no modelUsage: catalog has sonnet, but actual model
    //    identity MUST stay "unknown" (never "sonnet" from catalog), with estimated cost.
    fx.factory.account("claude-work").next_turn(outcome(
        None,
        TokenUsage {
            input_tokens: 100,
            output_tokens: 50,
            ..TokenUsage::default()
        },
        Some(UsageReported::all()),
    ));
    let _ = fx.run("developer", Some("run-catalog-only"));
    let rec_catalog = fx.records().pop().unwrap();
    assert_eq!(rec_catalog.model, "unknown");
    assert_eq!(rec_catalog.model_source, ModelSource::Unresolved);
    assert_eq!(rec_catalog.cost_basis, CostBasis::Estimated);
    assert!(
        rec_catalog
            .cost_notes
            .contains(&cost_note::ESTIMATED_MODEL.to_owned()),
        "{:?}",
        rec_catalog.cost_notes
    );

    // 2. Explicit `opus` launch with tokens but no reported model: actual model stays "unknown",
    //    launchedModel stays "opus", pricing uses the separate pricing key, and cost is Estimated
    //    (NEVER ListPrice) with `estimated_model`.
    fx.factory.account("claude-work").next_turn(TurnOutcome {
        output: "ok".into(),
        native_thread_id: Some("n-opus-only".into()),
        usage: TokenUsage {
            input_tokens: 0,
            output_tokens: 1_000,
            ..TokenUsage::default()
        },
        reported_cost_micros: None,
        reported_cost_is_incremental: false,
        headers: Vec::new(),
        usage_id: Some("u-opus-only".into()),
        model: None,
        launched_model: Some("opus".into()),
        aux_models: Vec::new(),
        model_usage: Vec::new(),
        usage_reported: Some(UsageReported::all()),
        usage_from_session_log: false,
        session_report: None,
        single_request: false,
        tool_activity: false,
    });
    // Registering the account starts model discovery in the background; wait for it here so
    // the `opus` pin below never races it (the pin only accepts a model the account lists).
    fx.hub.models_refresh("claude-work").unwrap();
    let res = fx
        .hub
        .run_turn(spec(json!({
            "workflow_id": "wf-launch-only",
            "role": "planner",
            "input": "design",
            "model": {"instance_id": "claude-work", "model": "opus"},
        })))
        .unwrap();
    assert!(res["model_reported"].is_null(), "{}", res["model_reported"]);
    let rec = fx.records().pop().unwrap();
    assert_eq!(rec.model, "unknown");
    assert_eq!(rec.model_source, ModelSource::Unresolved);
    assert_eq!(rec.trace.launched_model.as_deref(), Some("opus"));
    assert_eq!(rec.price_model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(rec.cost_basis, CostBasis::Estimated);
    assert!(
        rec.cost_notes
            .contains(&cost_note::ESTIMATED_MODEL.to_owned()),
        "{:?}",
        rec.cost_notes
    );
    assert_eq!(rec.trace.token_breakdown, Some(TokenBreakdown::SingleTotal));
    assert_eq!(rec.trace.cost_source, Some(CostSource::ModelPriced));
}

#[test]
fn mixed_model_harness_usage_prices_each_model_separately_and_skips_synthetic() {
    use tamma_providers::drivers::harness::claude_result_after_with_models;
    use tamma_providers::turn_usage::{CostBasis, CostSource, ModelSource, TokenBreakdown};

    let fx = Fixture::new();

    // Each turn runs on its own workflow: these are new sessions' own numbers, not a resumed
    // session's (those are covered by the `claude_step` tests).
    // 1. Claude mixed-model result: Sonnet 10 out ($0.000150) + Haiku 1,000 out ($0.005000)
    //    = $0.005150 (5,150 micros), skipping `<synthetic>`.
    let mixed_combined = claude_result_after_with_models(
        &json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "session_id": "s-mix-1",
            "result": "done",
            "model": "claude-sonnet-4-6",
            "usage": {"input_tokens": 0, "output_tokens": 1_010, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0},
            "modelUsage": {
                "claude-sonnet-4-6": {"inputTokens": 0, "outputTokens": 10, "cacheReadInputTokens": 0, "cacheCreationInputTokens": 0},
                "claude-haiku-4-5-20251001": {"inputTokens": 0, "outputTokens": 1_000, "cacheReadInputTokens": 0, "cacheCreationInputTokens": 0},
                "<synthetic>": {"inputTokens": 999, "outputTokens": 999}
            }
        }),
        false,
        None,
        Some("sonnet"),
    )
    .unwrap();
    assert!(
        !mixed_combined
            .model_usage
            .iter()
            .any(|m| m.model.contains("synthetic")),
        "{:?}",
        mixed_combined.model_usage
    );
    fx.factory.account("claude-work").next_turn(mixed_combined);
    fx.run_in("wf-mix-1", "developer", Some("run-mix-1"));
    let rec1 = fx.records().pop().unwrap();
    assert!(!rec1.trace.resumed, "turn 1 must be a new session");
    assert_eq!(rec1.model, "claude-sonnet-4-6");
    assert_eq!(rec1.equivalent_cost_micros, Some(5_150));
    assert_eq!(rec1.equivalent_cost_usd.as_deref(), Some("0.005150"));
    assert_eq!(rec1.cost_basis, CostBasis::ListPrice);
    assert_eq!(rec1.trace.token_breakdown, Some(TokenBreakdown::PerModel));
    assert_eq!(rec1.trace.cost_source, Some(CostSource::ModelPriced));
    assert_eq!(rec1.trace.model_usage.len(), 2);

    // 2. Same per-model split when top-level `usage` only covers Sonnet (10 out):
    //    must still total $0.005150, never $0.000150.
    let mixed_sonnet_only_top = claude_result_after_with_models(
        &json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "session_id": "s-mix-2",
            "result": "done",
            "model": "claude-sonnet-4-6",
            "usage": {"input_tokens": 0, "output_tokens": 10, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0},
            "modelUsage": {
                "claude-sonnet-4-6": {"inputTokens": 0, "outputTokens": 10, "cacheReadInputTokens": 0, "cacheCreationInputTokens": 0},
                "claude-haiku-4-5-20251001": {"inputTokens": 0, "outputTokens": 1_000, "cacheReadInputTokens": 0, "cacheCreationInputTokens": 0}
            }
        }),
        false,
        None,
        Some("sonnet"),
    )
    .unwrap();
    fx.factory
        .account("claude-work")
        .next_turn(mixed_sonnet_only_top);
    fx.run_in("wf-mix-2", "developer", Some("run-mix-2"));
    let rec2 = fx.records().pop().unwrap();
    assert!(!rec2.trace.resumed, "turn 2 must be a new session");
    assert_eq!(rec2.equivalent_cost_micros, Some(5_150));
    assert_eq!(rec2.equivalent_cost_usd.as_deref(), Some("0.005150"));
    assert_eq!(rec2.cost_basis, CostBasis::ListPrice);

    // 3. Ambiguous Opus (`claude-opus-4-5` + `claude-opus-5-5`) with launched `"opus"`:
    //    actual model stays "unknown", priced from per-model harness breakdown (NOT $0 unpriced).
    let ambig_opus = claude_result_after_with_models(
        &json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "session_id": "s-mix-3",
            "result": "done",
            "usage": {"input_tokens": 0, "output_tokens": 30, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0},
            "modelUsage": {
                "claude-opus-4-5": {"inputTokens": 0, "outputTokens": 10, "cacheReadInputTokens": 0, "cacheCreationInputTokens": 0},
                "claude-opus-5-5": {"inputTokens": 0, "outputTokens": 20, "cacheReadInputTokens": 0, "cacheCreationInputTokens": 0}
            }
        }),
        false,
        None,
        Some("opus"),
    )
    .unwrap();
    fx.factory.account("claude-work").next_turn(ambig_opus);
    fx.run_in("wf-mix-3", "planner", Some("run-mix-3"));
    let rec3 = fx.records().pop().unwrap();
    assert!(!rec3.trace.resumed, "turn 3 must be a new session");
    assert_eq!(rec3.model, "unknown");
    assert_eq!(rec3.model_source, ModelSource::Unresolved);
    // 10 out @ $25/Mtok (250 micros) + 20 out @ $20/Mtok (400 micros) = 650 micros.
    assert_eq!(rec3.equivalent_cost_micros, Some(650));
    assert_eq!(rec3.trace.token_breakdown, Some(TokenBreakdown::PerModel));
    assert_eq!(rec3.trace.cost_source, Some(CostSource::ModelPriced));

    // 4. Unlisted model in `modelUsage` without a provider-reported cost stays unpriced
    //    (`None`, never `$0`) with `cost_source = Unpriced`.
    let unpriced_model = claude_result_after_with_models(
        &json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "session_id": "s-mix-4",
            "result": "done",
            "model": "claude-opus-99-unlisted",
            "usage": {"input_tokens": 0, "output_tokens": 50, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0},
            "modelUsage": {
                "claude-opus-99-unlisted": {"inputTokens": 0, "outputTokens": 50, "cacheReadInputTokens": 0, "cacheCreationInputTokens": 0}
            }
        }),
        false,
        None,
        Some("opus"),
    )
    .unwrap();
    fx.factory.account("claude-work").next_turn(unpriced_model);
    fx.run_in("wf-mix-4", "planner", Some("run-mix-4"));
    let rec4 = fx.records().pop().unwrap();
    assert!(!rec4.trace.resumed, "turn 4 must be a new session");
    assert_eq!(rec4.equivalent_cost_micros, None);
    assert_eq!(rec4.trace.cost_source, Some(CostSource::Unpriced));
}

#[test]
fn single_cost_feeds_subscription_ledger_and_finish_event() {
    use tamma_providers::drivers::harness::claude_result_after_with_models;

    let fx = Fixture::new();
    // Even with a custom price_book covering only the selected model, the ledger MUST consume
    // the single per-model cost from `turn_usage_record` ($0.005150), never pricing aggregate
    // tokens with the selected model ($0.015150).
    fx.hub
        .budget_set(spec(json!({
            "prices": {"version": "probe", "models": {
                "claude-sonnet-4-5": {"input_per_mtok": 3_000_000, "output_per_mtok": 15_000_000}
            }}
        })))
        .unwrap();
    let mixed = claude_result_after_with_models(
        &json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "session_id": "s-ledger-mix",
            "result": "done",
            "model": "claude-sonnet-4-5",
            "usage": {"input_tokens": 0, "output_tokens": 1_010, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0},
            "modelUsage": {
                "claude-sonnet-4-5": {"inputTokens": 0, "outputTokens": 10, "cacheReadInputTokens": 0, "cacheCreationInputTokens": 0},
                "claude-haiku-4-5": {"inputTokens": 0, "outputTokens": 1_000, "cacheReadInputTokens": 0, "cacheCreationInputTokens": 0}
            }
        }),
        false,
        None,
        Some("claude-sonnet-4-5"),
    )
    .unwrap();
    fx.factory.account("claude-work").next_turn(mixed);
    let _ = fx
        .hub
        .run_turn(spec(json!({
            "workflow_id": "wf-ledger-mix",
            "role": "developer",
            "input": "code",
            "model": {"instance_id": "claude-work", "model": "claude-sonnet-4-5"},
        })))
        .unwrap();

    let rec = fx.records().pop().unwrap();
    assert_eq!(rec.equivalent_cost_micros, Some(5_150));

    let events = fx.events.lock().unwrap().clone();
    let ledger = events
        .iter()
        .rev()
        .find(|e| e.event_type == tamma_providers::events::COST_RECORDED)
        .expect("COST.RECORDED event");
    assert_eq!(ledger.payload["amountMicros"], 5_150, "{ledger:?}");
    assert_eq!(ledger.payload["amountUsd"], "0.005150", "{ledger:?}");

    let finish = events
        .iter()
        .rev()
        .find(|e| e.event_type == tamma_providers::events::TURN_COMPLETED)
        .expect("PROVIDER_RUN.FINISH.SUCCEEDED");
    assert_eq!(finish.payload["costMicros"], 5_150, "{finish:?}");
    assert_eq!(finish.payload["costSource"], "model_priced", "{finish:?}");
    assert_eq!(
        finish.payload["modelUsage"].as_array().unwrap().len(),
        2,
        "{finish:?}"
    );
}

#[test]
fn provider_reported_cost_per_model_grouping_incomplete_pricing_and_legacy_normalization() {
    use tamma_providers::driver::ModelTokenUsage;
    use tamma_providers::pricing::Pricing;
    use tamma_providers::turn_usage::{
        cost_note, price_turn, summarize, CostBasis, CostSource, GroupBy, ModelSource, TokenCount,
        TotalsFilter, TurnFacts, TurnTokens, UsageSource,
    };

    let p = Pricing::shipped();
    let base_facts =
        |id: &str, model: &str, model_usage: Vec<ModelTokenUsage>, rep: Option<i64>| TurnFacts {
            turn_id: id.into(),
            at_ms: 1_795_910_399_000,
            project_id: Some("p1".into()),
            run_id: Some("r1".into()),
            role: "developer".into(),
            agent_id: "a1".into(),
            account_id: "claude-work".into(),
            provider: "claude".into(),
            billing: "subscription".into(),
            model: model.into(),
            model_source: ModelSource::Reported,
            pricing_model: None,
            model_usage,
            multi_model_single_total: false,
            tokens: TurnTokens {
                input: TokenCount::reported(0),
                output: TokenCount::reported(1_010),
                cache_read: TokenCount::reported(0),
                cache_write: TokenCount::reported(0),
                reasoning: TokenCount::NOT_REPORTED,
            },
            usage_source: UsageSource::Turn,
            duration_ms: Some(1_000),
            provider_reported_cost_micros: rep,
            single_request: false,
            session_totals: tamma_providers::turn_usage::SessionTotals::TurnOwn,
        };

    let sonnet_10 = ModelTokenUsage {
        model: "claude-sonnet-4-5".into(),
        usage: TokenUsage {
            output_tokens: 10,
            ..TokenUsage::default()
        },
        reported: Some(UsageReported::all()),
        reported_cost_micros: None,
    };
    let haiku_1000 = ModelTokenUsage {
        model: "claude-haiku-4-5".into(),
        usage: TokenUsage {
            output_tokens: 1_000,
            ..TokenUsage::default()
        },
        reported: Some(UsageReported::all()),
        reported_cost_micros: None,
    };

    // 1. Mixed turn splits cleanly across contributing models in GroupBy::Model.
    let mixed = price_turn(
        &p,
        base_facts(
            "t-mixed",
            "claude-sonnet-4-5",
            vec![sonnet_10.clone(), haiku_1000.clone()],
            None,
        ),
    );
    let s_mixed = summarize([&mixed], &TotalsFilter::default(), &[GroupBy::Model]);
    let rows = &s_mixed.groups[&GroupBy::Model];
    assert_eq!(rows.len(), 2, "{rows:?}");
    let sonnet_row = rows.iter().find(|r| r.key == "claude-sonnet-4-5").unwrap();
    let haiku_row = rows.iter().find(|r| r.key == "claude-haiku-4-5").unwrap();
    assert_eq!(
        (sonnet_row.tokens.output, sonnet_row.equivalent_cost_micros),
        (10, 150)
    );
    assert_eq!(
        (haiku_row.tokens.output, haiku_row.equivalent_cost_micros),
        (1_000, 5_000)
    );
    assert_eq!(s_mixed.total.equivalent_cost_micros, 5_150);

    // 2. Provider-reported $0.42 wins over list-price $0.005150 AND on unknown-rate models.
    let reported_known = price_turn(
        &p,
        base_facts(
            "t-rep-known",
            "claude-sonnet-4-5",
            vec![sonnet_10.clone(), haiku_1000.clone()],
            Some(420_000),
        ),
    );
    assert_eq!(reported_known.equivalent_cost_micros, Some(420_000));
    assert_eq!(
        reported_known.trace.cost_source,
        Some(CostSource::ProviderReported)
    );
    let s_rep = summarize(
        [&reported_known],
        &TotalsFilter::default(),
        &[GroupBy::Model],
    );
    assert_eq!(s_rep.total.equivalent_cost_micros, 420_000);
    assert!(
        reported_known
            .cost_notes
            .iter()
            .any(|n| n == tamma_providers::turn_usage::cost_note::SPLIT_MISMATCH),
        "{:?}",
        reported_known.cost_notes
    );
    // Per-model breakdown keeps each entry's own priced cost ($0.00015 Sonnet, $0.005 Haiku)
    // while the authoritative turn total stays $0.42.
    assert_eq!(
        s_rep.groups[&GroupBy::Model]
            .iter()
            .find(|r| r.key == "claude-sonnet-4-5")
            .unwrap()
            .equivalent_cost_micros,
        150
    );
    assert_eq!(
        s_rep.groups[&GroupBy::Model]
            .iter()
            .find(|r| r.key == "claude-haiku-4-5")
            .unwrap()
            .equivalent_cost_micros,
        5_000
    );

    let reported_unknown = price_turn(
        &p,
        base_facts("t-rep-unk", "custom-unpriced", Vec::new(), Some(420_000)),
    );
    assert_eq!(reported_unknown.equivalent_cost_micros, Some(420_000));
    assert_eq!(
        reported_unknown.trace.cost_source,
        Some(CostSource::ProviderReported)
    );
    let s_rep_unk = summarize(
        [&reported_unknown],
        &TotalsFilter::default(),
        &[GroupBy::Model],
    );
    assert_eq!(s_rep_unk.total.equivalent_cost_micros, 420_000);
    assert!(s_rep_unk.total.unpriced_models.is_empty());

    // 3. Unpriced helper preserves priced primary, marks incomplete_pricing, and blames only helper.
    let unpriced_helper = ModelTokenUsage {
        model: "custom-helper".into(),
        usage: TokenUsage {
            output_tokens: 1_000,
            ..TokenUsage::default()
        },
        reported: Some(UsageReported::all()),
        reported_cost_micros: None,
    };
    let partial_priced = price_turn(
        &p,
        base_facts(
            "t-unk-helper",
            "claude-sonnet-4-5",
            vec![sonnet_10.clone(), unpriced_helper],
            None,
        ),
    );
    assert_eq!(partial_priced.equivalent_cost_micros, Some(150));
    assert_eq!(partial_priced.cost_basis, CostBasis::Estimated);
    assert!(partial_priced
        .cost_notes
        .contains(&cost_note::INCOMPLETE_PRICING.to_owned()));
    let s_helper = summarize(
        [&partial_priced],
        &TotalsFilter::default(),
        &[GroupBy::Model],
    );
    assert_eq!(s_helper.total.equivalent_cost_micros, 150);
    assert_eq!(s_helper.total.incomplete_pricing_turns, 1);
    assert_eq!(
        s_helper.total.unpriced_models,
        vec!["custom-helper".to_owned()]
    );

    // 4. Per-entry channel availability stays per message: omitting cache_read on one model does
    //    NOT borrow `reported` from top-level tokens.
    let missing_cache_entry = ModelTokenUsage {
        model: "claude-sonnet-4-5".into(),
        usage: TokenUsage {
            output_tokens: 10,
            ..TokenUsage::default()
        },
        reported: Some(UsageReported {
            input: false,
            output: true,
            cache_read: false,
            cache_write: false,
        }),
        reported_cost_micros: None,
    };
    let per_entry = price_turn(
        &p,
        base_facts(
            "t-chan",
            "claude-sonnet-4-5",
            vec![missing_cache_entry],
            None,
        ),
    );
    assert_eq!(per_entry.cost_basis, CostBasis::Estimated);
    assert!(per_entry
        .cost_notes
        .contains(&cost_note::TOKENS_MISSING.to_owned()));

    // 5. Legacy records without `model_source` or with `selected`/`catalog`/`account_default`
    //    deserialize cleanly and group under `"unknown"`.
    for src in [
        None,
        Some("selected"),
        Some("catalog"),
        Some("account_default"),
    ] {
        let mut raw = json!({
            "record_version": 1,
            "turn_id": format!("t-legacy-{}", src.unwrap_or("none")),
            "at_ms": 1_700_000_000_000i64,
            "role": "developer",
            "agent_id": "a",
            "account_id": "claude-work",
            "provider": "claude",
            "billing": "subscription",
            "model": "selected-only",
            "tokens": {"input": 10, "output": 10, "cache_read": 0, "cache_write": 0, "reasoning": "not_reported"},
            "usage_source": "turn",
            "cost_basis": "estimated",
            "price_table_version": "test",
            "unit_prices_per_mtok": {}
        });
        if let Some(s) = src {
            raw["model_source"] = json!(s);
        }
        let rec: TurnUsageRecord = serde_json::from_value(raw).unwrap();
        assert_eq!(rec.effective_model(), "unknown");
        let s = summarize([&rec], &TotalsFilter::default(), &[GroupBy::Model]);
        assert_eq!(s.groups[&GroupBy::Model][0].key, "unknown");
    }
}

#[test]
fn unattributed_remainder_stays_its_own_entry_and_matches_ledger_and_finish_event() {
    use tamma_providers::driver::ModelTokenUsage;
    use tamma_providers::turn_usage::{cost_note, summarize, CostSource, GroupBy, TotalsFilter};
    let fx = Fixture::with_billing(Billing::Subscription);
    fx.factory.account("claude-work").next_turn(TurnOutcome {
        output: "ok".into(),
        native_thread_id: Some("s-rem".into()),
        usage: TokenUsage {
            output_tokens: 1_010,
            ..TokenUsage::default()
        },
        reported_cost_micros: None,
        reported_cost_is_incremental: false,
        headers: Vec::new(),
        usage_id: Some("u-rem".into()),
        model: Some("claude-sonnet-4-5".into()),
        launched_model: Some("claude-sonnet-4-5".into()),
        aux_models: Vec::new(),
        model_usage: vec![ModelTokenUsage {
            model: "claude-sonnet-4-5".into(),
            usage: TokenUsage {
                output_tokens: 10,
                ..TokenUsage::default()
            },
            reported: Some(UsageReported::all()),
            reported_cost_micros: None,
        }],
        usage_reported: Some(UsageReported::all()),
        usage_from_session_log: false,
        session_report: None,
        single_request: false,
        tool_activity: false,
    });
    let mut turn = Fixture::claude_turn_spec("wf-rem");
    turn.strict_pin = true;
    fx.hub.run_turn(turn).unwrap();

    // Authoritative turn cost prices only the 10 attributed Sonnet tokens ($0.000150) and keeps
    // the 1,000 unattributed tokens as an explicit `"unknown"` unpriced entry — never inventing
    // a $0.015150 Sonnet cost or dropping the 1,000 tokens from `modelUsage`.
    let rec = fx.records().pop().unwrap();
    assert_eq!(rec.equivalent_cost_micros, Some(150));
    assert!(rec
        .cost_notes
        .contains(&cost_note::INCOMPLETE_PRICING.to_owned()));
    assert_eq!(
        rec.trace.model_usage.len(),
        2,
        "{:?}",
        rec.trace.model_usage
    );
    let sonnet = rec
        .trace
        .model_usage
        .iter()
        .find(|e| e.model == "claude-sonnet-4-5")
        .unwrap();
    let unattributed = rec
        .trace
        .model_usage
        .iter()
        .find(|e| e.model == "unknown")
        .unwrap();
    assert_eq!(sonnet.usage.output_tokens, 10);
    assert_eq!(sonnet.cost_micros, Some(150));
    assert_eq!(sonnet.cost_source, CostSource::ModelPriced);
    assert_eq!(unattributed.usage.output_tokens, 1_000);
    assert_eq!(unattributed.cost_micros, None);
    assert_eq!(unattributed.cost_source, CostSource::Unpriced);

    // Ledger, `PROVIDER_RUN.FINISH.SUCCEEDED`, and `GroupBy::Model` all agree.
    let budget = fx.hub.budget_status(None).unwrap();
    assert_eq!(
        budget["totals"]["imputed_subscription_value_usd"]["micros"],
        150
    );
    let evs = fx.events.lock().unwrap().clone();
    let finish = evs
        .iter()
        .find(|e| e.event_type == "PROVIDER_RUN.FINISH.SUCCEEDED")
        .unwrap();
    assert_eq!(finish.payload["costMicros"], 150);
    assert_eq!(finish.payload["modelUsage"].as_array().unwrap().len(), 2);

    let s = summarize([&rec], &TotalsFilter::default(), &[GroupBy::Model]);
    assert_eq!(s.total.equivalent_cost_micros, 150);
    assert_eq!(s.total.tokens.output, 1_010);
    let unk_row = s.groups[&GroupBy::Model]
        .iter()
        .find(|r| r.key == "unknown")
        .unwrap();
    assert_eq!(unk_row.tokens.output, 1_000);
    assert_eq!(unk_row.equivalent_cost_micros, 0);
    assert_eq!(unk_row.incomplete_pricing_turns, 1);
}

#[test]
fn untied_turn_level_reported_cost_stays_under_unknown_without_allocating_to_models() {
    use tamma_providers::driver::ModelTokenUsage;
    use tamma_providers::pricing::Pricing;
    use tamma_providers::turn_usage::{
        price_turn, summarize, CostSource, GroupBy, ModelSource, TokenCount, TotalsFilter,
        TurnFacts, TurnTokens, UsageSource,
    };
    let p = Pricing::shipped();
    // $0.42 turn: provider-reported $0.30 primary + unpriced helper (1,000 out).
    // Turn cost stays $0.42 (`ProviderReported`), primary stays $0.30 (`ProviderReported`),
    // helper stays unpriced (never allocated a share), and because the per-model split disagrees
    // with the reported turn total, the turn is flagged `split_mismatch` without fabricating a
    // synthetic remainder entry.
    let rec = price_turn(
        &p,
        TurnFacts {
            turn_id: "t-p1-2".into(),
            at_ms: 1_700_000_000_000,
            project_id: Some("p1".into()),
            run_id: Some("r1".into()),
            role: "developer".into(),
            agent_id: "a1".into(),
            account_id: "claude-work".into(),
            provider: "claude".into(),
            billing: "api".into(),
            model: "claude-sonnet-4-5".into(),
            model_source: ModelSource::Reported,
            pricing_model: None,
            model_usage: vec![
                ModelTokenUsage {
                    model: "claude-sonnet-4-5".into(),
                    usage: TokenUsage {
                        output_tokens: 10,
                        ..TokenUsage::default()
                    },
                    reported: Some(UsageReported::all()),
                    reported_cost_micros: Some(300_000),
                },
                ModelTokenUsage {
                    model: "custom-unpriced-helper".into(),
                    usage: TokenUsage {
                        output_tokens: 1_000,
                        ..TokenUsage::default()
                    },
                    reported: Some(UsageReported::all()),
                    reported_cost_micros: None,
                },
            ],
            multi_model_single_total: false,
            tokens: TurnTokens {
                input: TokenCount::reported(0),
                output: TokenCount::reported(1_010),
                cache_read: TokenCount::reported(0),
                cache_write: TokenCount::reported(0),
                reasoning: TokenCount::NOT_REPORTED,
            },
            usage_source: UsageSource::Turn,
            duration_ms: Some(1_000),
            provider_reported_cost_micros: Some(420_000),
            single_request: false,
            session_totals: tamma_providers::turn_usage::SessionTotals::TurnOwn,
        },
    );
    assert_eq!(rec.equivalent_cost_micros, Some(420_000));
    assert_eq!(rec.trace.cost_source, Some(CostSource::ProviderReported));
    assert!(
        rec.cost_notes
            .iter()
            .any(|n| n == tamma_providers::turn_usage::cost_note::SPLIT_MISMATCH),
        "{:?}",
        rec.cost_notes
    );
    let primary = rec
        .trace
        .model_usage
        .iter()
        .find(|e| e.model == "claude-sonnet-4-5")
        .unwrap();
    let helper = rec
        .trace
        .model_usage
        .iter()
        .find(|e| e.model == "custom-unpriced-helper")
        .unwrap();
    assert!(
        rec.trace.model_usage.iter().all(|e| e.model != "unknown"),
        "disagreeing split must not fabricate a synthetic remainder entry: {:?}",
        rec.trace.model_usage
    );
    assert_eq!(primary.cost_micros, Some(300_000));
    assert_eq!(primary.cost_source, CostSource::ProviderReported);
    assert_eq!(helper.cost_micros, None);
    assert_eq!(helper.cost_source, CostSource::Unpriced);

    // Turn-level $0.42 over two named models with no per-model reported cost:
    // - Priced models keep their own token-priced entries (Sonnet $0.00015, Haiku $0.005 — never
    //   erased), while the authoritative turn total stays $0.42 and `split_mismatch` is flagged.
    let priced_vs_total = price_turn(
        &p,
        TurnFacts {
            turn_id: "t-p1-2-both".into(),
            at_ms: 1_700_000_000_000,
            project_id: Some("p1".into()),
            run_id: Some("r1".into()),
            role: "developer".into(),
            agent_id: "a1".into(),
            account_id: "claude-work".into(),
            provider: "claude".into(),
            billing: "api".into(),
            model: "claude-sonnet-4-5".into(),
            model_source: ModelSource::Reported,
            pricing_model: None,
            model_usage: vec![
                ModelTokenUsage {
                    model: "claude-sonnet-4-5".into(),
                    usage: TokenUsage {
                        output_tokens: 10,
                        ..TokenUsage::default()
                    },
                    reported: Some(UsageReported::all()),
                    reported_cost_micros: None,
                },
                ModelTokenUsage {
                    model: "claude-haiku-4-5".into(),
                    usage: TokenUsage {
                        output_tokens: 1_000,
                        ..TokenUsage::default()
                    },
                    reported: Some(UsageReported::all()),
                    reported_cost_micros: None,
                },
            ],
            multi_model_single_total: false,
            tokens: TurnTokens {
                input: TokenCount::reported(0),
                output: TokenCount::reported(1_010),
                cache_read: TokenCount::reported(0),
                cache_write: TokenCount::reported(0),
                reasoning: TokenCount::NOT_REPORTED,
            },
            usage_source: UsageSource::Turn,
            duration_ms: Some(1_000),
            provider_reported_cost_micros: Some(420_000),
            single_request: false,
            session_totals: tamma_providers::turn_usage::SessionTotals::TurnOwn,
        },
    );
    assert_eq!(priced_vs_total.equivalent_cost_micros, Some(420_000));
    assert_eq!(
        priced_vs_total.trace.cost_source,
        Some(CostSource::ProviderReported)
    );
    assert!(
        priced_vs_total
            .cost_notes
            .iter()
            .any(|n| n == tamma_providers::turn_usage::cost_note::SPLIT_MISMATCH),
        "{:?}",
        priced_vs_total.cost_notes
    );
    let sonnet_entry = priced_vs_total
        .trace
        .model_usage
        .iter()
        .find(|e| e.model == "claude-sonnet-4-5")
        .unwrap();
    let haiku_entry = priced_vs_total
        .trace
        .model_usage
        .iter()
        .find(|e| e.model == "claude-haiku-4-5")
        .unwrap();
    assert_eq!(sonnet_entry.cost_micros, Some(150));
    assert_eq!(sonnet_entry.cost_source, CostSource::ModelPriced);
    assert_eq!(haiku_entry.cost_micros, Some(5_000));
    assert_eq!(haiku_entry.cost_source, CostSource::ModelPriced);

    // When NO entry has a cost at all (unpriced models with no per-model cost), keep the untied
    // $0.42 on `"unknown"` (`ProviderReported`) without inventing shares.
    let untied_unpriced = price_turn(
        &p,
        TurnFacts {
            turn_id: "t-p1-2-unpriced".into(),
            at_ms: 1_700_000_000_000,
            project_id: Some("p1".into()),
            run_id: Some("r1".into()),
            role: "developer".into(),
            agent_id: "a1".into(),
            account_id: "claude-work".into(),
            provider: "claude".into(),
            billing: "api".into(),
            model: "custom-model-a".into(),
            model_source: ModelSource::Reported,
            pricing_model: None,
            model_usage: vec![
                ModelTokenUsage {
                    model: "custom-model-a".into(),
                    usage: TokenUsage {
                        output_tokens: 10,
                        ..TokenUsage::default()
                    },
                    reported: Some(UsageReported::all()),
                    reported_cost_micros: None,
                },
                ModelTokenUsage {
                    model: "custom-model-b".into(),
                    usage: TokenUsage {
                        output_tokens: 1_000,
                        ..TokenUsage::default()
                    },
                    reported: Some(UsageReported::all()),
                    reported_cost_micros: None,
                },
            ],
            multi_model_single_total: false,
            tokens: TurnTokens {
                input: TokenCount::reported(0),
                output: TokenCount::reported(1_010),
                cache_read: TokenCount::reported(0),
                cache_write: TokenCount::reported(0),
                reasoning: TokenCount::NOT_REPORTED,
            },
            usage_source: UsageSource::Turn,
            duration_ms: Some(1_000),
            provider_reported_cost_micros: Some(420_000),
            single_request: false,
            session_totals: tamma_providers::turn_usage::SessionTotals::TurnOwn,
        },
    );
    let unk = untied_unpriced
        .trace
        .model_usage
        .iter()
        .find(|e| e.model == "unknown")
        .unwrap();
    assert_eq!(unk.cost_micros, Some(420_000));
    assert_eq!(unk.cost_source, CostSource::ProviderReported);
    let s = summarize(
        [&untied_unpriced],
        &TotalsFilter::default(),
        &[GroupBy::Model],
    );
    assert_eq!(s.total.equivalent_cost_micros, 420_000);
    assert_eq!(
        s.groups[&GroupBy::Model]
            .iter()
            .map(|r| r.equivalent_cost_micros)
            .sum::<i64>(),
        420_000
    );
}

#[test]
fn contentless_failed_attempt_preserves_reported_model_cost_and_finish_roles() {
    use tamma_providers::turn_usage::CostSource;
    let fx = Fixture::with_billing(Billing::Api);
    let acct = fx.factory.account("claude-work");
    // Attempt 1: requested `claude-haiku-4-5`, provider returns contentless Sonnet reply with
    // $0.30 reported cost. Safe to replay (`allowed_tools: []`), so hub retries and Attempt 2 succeeds.
    acct.next_turn(TurnOutcome {
        output: String::new(),
        native_thread_id: Some("s-empty-1".into()),
        usage: TokenUsage {
            output_tokens: 10,
            ..TokenUsage::default()
        },
        reported_cost_micros: Some(300_000),
        reported_cost_is_incremental: true,
        headers: Vec::new(),
        usage_id: Some("u-empty-1".into()),
        model: Some("claude-sonnet-4-5".into()),
        launched_model: Some("claude-haiku-4-5".into()),
        aux_models: Vec::new(),
        model_usage: Vec::new(),
        usage_reported: Some(UsageReported::all()),
        usage_from_session_log: false,
        session_report: None,
        single_request: true,
        tool_activity: false,
    });
    acct.next_turn(TurnOutcome {
        output: "real answer".into(),
        native_thread_id: Some("s-empty-2".into()),
        usage: TokenUsage {
            output_tokens: 20,
            ..TokenUsage::default()
        },
        reported_cost_micros: Some(50_000),
        reported_cost_is_incremental: true,
        headers: Vec::new(),
        usage_id: Some("u-empty-2".into()),
        model: Some("claude-haiku-4-5".into()),
        launched_model: Some("claude-haiku-4-5".into()),
        aux_models: Vec::new(),
        model_usage: Vec::new(),
        usage_reported: Some(UsageReported::all()),
        usage_from_session_log: false,
        session_report: None,
        single_request: true,
        tool_activity: false,
    });
    // Register a second API account so `empty_no_work` rotates to it cleanly on retry.
    fx.hub
        .register(spec(json!({
            "instance_id": "claude-work-2",
            "driver": "claude",
            "account": "work-2",
            "account_home": "isolated",
            "billing": "api",
            "models": ["claude-haiku-4-5", "claude-sonnet-4-5"],
        })))
        .unwrap();
    fx.factory.account("claude-work-2").next_turn(TurnOutcome {
        output: "real answer".into(),
        native_thread_id: Some("s-empty-2".into()),
        usage: TokenUsage {
            output_tokens: 20,
            ..TokenUsage::default()
        },
        reported_cost_micros: Some(50_000),
        reported_cost_is_incremental: true,
        headers: Vec::new(),
        usage_id: Some("u-empty-2".into()),
        model: Some("claude-haiku-4-5".into()),
        launched_model: Some("claude-haiku-4-5".into()),
        aux_models: Vec::new(),
        model_usage: Vec::new(),
        usage_reported: Some(UsageReported::all()),
        usage_from_session_log: false,
        session_report: None,
        single_request: true,
        tool_activity: false,
    });
    fx.hub
        .set_roles(spec(json!({
            "roles": [{
                "role": "architect",
                "entries": [
                    {"instance_id": "claude-work", "model": "claude-haiku-4-5"},
                    {"instance_id": "claude-work-2", "model": "claude-haiku-4-5"},
                ]
            }]
        })))
        .unwrap();
    let res = fx
        .hub
        .run_turn(spec(json!({
            "workflow_id": "wf-empty-retry",
            "role": "planner",
            "input": "design",
            "allowed_tools": [],
        })))
        .unwrap();
    assert_eq!(res["status"], "completed", "{res}");

    let recs = fx.records();
    assert_eq!(recs.len(), 2, "{recs:?}");
    // Failed contentless attempt recorded reported Sonnet + $0.30 (NOT Haiku $0.000050).
    assert_eq!(recs[0].model, "claude-sonnet-4-5");
    assert_eq!(recs[0].equivalent_cost_micros, Some(300_000));
    assert_eq!(
        recs[0].trace.cost_source,
        Some(CostSource::ProviderReported)
    );
    // Ledger holds $0.30 (failed) + $0.05 (retry) = $0.35 actual spend.
    let budget = fx.hub.budget_status(None).unwrap();
    assert_eq!(budget["totals"]["actual_usd"]["micros"], 350_000);

    // Both finish events (failed + successful retry) carry canonical owner role `"architect"`.
    let evs = fx.events.lock().unwrap().clone();
    let failed = evs
        .iter()
        .find(|e| e.event_type == tamma_providers::events::TURN_FAILED)
        .unwrap();
    assert_eq!(failed.payload["role"], "architect");
    assert_eq!(failed.payload["actualModel"], "claude-sonnet-4-5");
    assert_eq!(failed.payload["costMicros"], 300_000);
    assert_eq!(failed.payload["costSource"], "provider_reported");
    let succeeded = evs
        .iter()
        .find(|e| e.event_type == tamma_providers::events::TURN_COMPLETED)
        .unwrap();
    assert_eq!(succeeded.payload["role"], "architect");
}

#[test]
fn failed_api_attempt_with_spent_tokens_settles_ledger_and_finish_cost() {
    let fx = Fixture::with_billing(Billing::Api);
    let acct = fx.factory.account("claude-work");
    // 12_000 input ($1/MTok = 12_000 micros) + 2_000 output ($5/MTok = 10_000 micros) = 22_000 micros
    // on claude-haiku-4-5.
    acct.stream_next_turn(vec![TurnEvent::UsageUpdated(TokenUsage {
        input_tokens: 12_000,
        output_tokens: 2_000,
        ..TokenUsage::default()
    })]);
    acct.fail_next_turn(ProviderError::new(
        ErrorKind::InvalidRequest,
        "context rejected after partial spend",
    ));
    let mut turn = Fixture::claude_turn_spec("wf-fail-spend");
    turn.strict_pin = true;
    let exec = TurnExecutionContext::new(Arc::new(FnSink(|_| {})));
    let res = fx.hub.run_turn_streaming(turn, &exec).unwrap();
    assert_eq!(res["status"], "failed", "{res}");

    let rec = fx.records().pop().unwrap();
    let expected = rec.equivalent_cost_micros.expect("spent tokens must price");
    assert_eq!(expected, 22_000);

    // Ledger received the exact same cost (no longer $0 while COST.TURN.RECORDED had 22_000).
    let budget = fx.hub.budget_status(None).unwrap();
    assert_eq!(budget["totals"]["estimated_usd"]["micros"], expected);

    // Both `PROVIDER_RUN.FINISH.FAILED` and `COST.RECORDED` carry the exact same cost.
    let evs = fx.events.lock().unwrap().clone();
    let failed = evs
        .iter()
        .find(|e| e.event_type == "PROVIDER_RUN.FINISH.FAILED")
        .unwrap();
    assert_eq!(failed.payload["costMicros"], expected);
    assert_eq!(failed.payload["usage"]["input_tokens"], 12_000);
    assert_eq!(failed.payload["usage"]["output_tokens"], 2_000);
    let ledger_ev = evs
        .iter()
        .find(|e| e.event_type == tamma_providers::events::COST_RECORDED)
        .expect("failed spent attempt must emit COST.USAGE.RECORDED");
    assert_eq!(ledger_ev.payload["amountMicros"], expected);
}

#[test]
fn per_model_reporting_flags_survive_serialization_into_grouped_totals() {
    use tamma_providers::driver::ModelTokenUsage;
    use tamma_providers::pricing::Pricing;
    use tamma_providers::turn_usage::{
        price_turn, summarize, GroupBy, ModelSource, TokenCount, TotalsFilter, TurnFacts,
        TurnTokens, UsageSource,
    };
    let p = Pricing::shipped();
    let rec = price_turn(
        &p,
        TurnFacts {
            turn_id: "t-flags-rt".into(),
            at_ms: 1_700_000_000_000,
            project_id: Some("p1".into()),
            run_id: Some("r1".into()),
            role: "developer".into(),
            agent_id: "a1".into(),
            account_id: "claude-work".into(),
            provider: "claude".into(),
            billing: "subscription".into(),
            model: "claude-sonnet-4-5".into(),
            model_source: ModelSource::Reported,
            pricing_model: None,
            model_usage: vec![ModelTokenUsage {
                model: "claude-sonnet-4-5".into(),
                usage: TokenUsage {
                    input_tokens: 100,
                    output_tokens: 10,
                    cached_input_tokens: 0,
                    cache_write_input_tokens: 0,
                    reasoning_tokens: 0,
                },
                reported: Some(UsageReported {
                    input: true,
                    output: true,
                    cache_read: false,
                    cache_write: false,
                }),
                reported_cost_micros: None,
            }],
            multi_model_single_total: false,
            tokens: TurnTokens {
                input: TokenCount::reported(100),
                output: TokenCount::reported(10),
                cache_read: TokenCount::NOT_REPORTED,
                cache_write: TokenCount::NOT_REPORTED,
                reasoning: TokenCount::NOT_REPORTED,
            },
            usage_source: UsageSource::Turn,
            duration_ms: Some(1_000),
            provider_reported_cost_micros: None,
            single_request: false,
            session_totals: tamma_providers::turn_usage::SessionTotals::TurnOwn,
        },
    );
    // Round-trip through JSON (as stored in the event log / read back by daemon totals).
    let json = serde_json::to_string(&rec).unwrap();
    let roundtripped: TurnUsageRecord = serde_json::from_str(&json).unwrap();
    assert_eq!(
        roundtripped.trace.model_usage[0].reported,
        Some(UsageReported {
            input: true,
            output: true,
            cache_read: false,
            cache_write: false,
        })
    );
    let s = summarize([&roundtripped], &TotalsFilter::default(), &[GroupBy::Model]);
    let row = s.groups[&GroupBy::Model]
        .iter()
        .find(|r| r.key == "claude-sonnet-4-5")
        .unwrap();
    assert_eq!(row.tokens.input, 100);
    assert_eq!(row.tokens.output, 10);
    assert_eq!(row.tokens.input_not_reported, 0);
    assert_eq!(row.tokens.output_not_reported, 0);
    assert_eq!(row.tokens.cache_read_not_reported, 1);
    assert_eq!(row.tokens.cache_write_not_reported, 1);
}

#[test]
fn reported_turn_total_wins_over_disagreeing_splits_and_flags_split_mismatch() {
    use tamma_providers::driver::ModelTokenUsage;
    use tamma_providers::pricing::Pricing;
    use tamma_providers::turn_usage::{
        cost_note, price_turn, summarize, CostSource, GroupBy, ModelSource, TokenCount,
        TotalsFilter, TurnFacts, TurnTokens, UsageSource,
    };

    let rec = price_turn(
        &Pricing::shipped(),
        TurnFacts {
            turn_id: "t-split-mismatch".into(),
            at_ms: 1_700_000_000_000,
            project_id: Some("p1".into()),
            run_id: Some("r1".into()),
            role: "developer".into(),
            agent_id: "a1".into(),
            account_id: "claude-work".into(),
            provider: "claude".into(),
            billing: "api".into(),
            model: "claude-sonnet-4-5".into(),
            model_source: ModelSource::Reported,
            pricing_model: None,
            model_usage: vec![
                ModelTokenUsage {
                    model: "claude-sonnet-4-5".into(),
                    usage: TokenUsage {
                        output_tokens: 100,
                        ..TokenUsage::default()
                    },
                    reported: Some(UsageReported::all()),
                    reported_cost_micros: Some(300_000),
                },
                ModelTokenUsage {
                    model: "claude-haiku-4-5".into(),
                    usage: TokenUsage {
                        output_tokens: 1_000,
                        ..TokenUsage::default()
                    },
                    reported: Some(UsageReported::all()),
                    reported_cost_micros: Some(200_000),
                },
            ],
            multi_model_single_total: false,
            tokens: TurnTokens {
                input: TokenCount::reported(0),
                output: TokenCount::reported(1_100),
                cache_read: TokenCount::reported(0),
                cache_write: TokenCount::reported(0),
                reasoning: TokenCount::NOT_REPORTED,
            },
            usage_source: UsageSource::Turn,
            duration_ms: Some(1_000),
            provider_reported_cost_micros: Some(420_000),
            single_request: false,
            session_totals: tamma_providers::turn_usage::SessionTotals::TurnOwn,
        },
    );
    // Authoritative turn total is $0.42 (NOT $0.50); entries stay as reported ($0.30, $0.20)
    // and the turn is flagged `split_mismatch`.
    assert_eq!(rec.equivalent_cost_micros, Some(420_000));
    assert_eq!(rec.trace.cost_source, Some(CostSource::ProviderReported));
    assert!(
        rec.cost_notes
            .iter()
            .any(|n| n == cost_note::SPLIT_MISMATCH),
        "{:?}",
        rec.cost_notes
    );
    assert_eq!(rec.trace.model_usage.len(), 2);
    assert_eq!(
        rec.trace
            .model_usage
            .iter()
            .find(|e| e.model == "claude-sonnet-4-5")
            .unwrap()
            .cost_micros,
        Some(300_000)
    );
    assert_eq!(
        rec.trace
            .model_usage
            .iter()
            .find(|e| e.model == "claude-haiku-4-5")
            .unwrap()
            .cost_micros,
        Some(200_000)
    );
    let s = summarize([&rec], &TotalsFilter::default(), &[GroupBy::Model]);
    assert_eq!(s.total.equivalent_cost_micros, 420_000);
    assert_eq!(s.total.cost_known_turns, 1);
}

#[test]
fn failed_attempt_with_partial_outcome_on_error_settles_model_and_charge() {
    use tamma_providers::turn_usage::CostSource;
    let fx = Fixture::with_billing(Billing::Api);
    let acct = fx.factory.account("claude-work");
    // Round 1 ran claude-sonnet-4-5 and reported $0.10, then round 2 failed with HTTP 500.
    let partial = TurnOutcome {
        output: String::new(),
        native_thread_id: None,
        usage: TokenUsage {
            input_tokens: 0,
            output_tokens: 10,
            ..TokenUsage::default()
        },
        reported_cost_micros: Some(100_000),
        reported_cost_is_incremental: true,
        headers: Vec::new(),
        usage_id: Some("u-partial-err".into()),
        model: Some("claude-sonnet-4-5".into()),
        launched_model: Some("claude-haiku-4-5".into()),
        aux_models: Vec::new(),
        model_usage: vec![tamma_providers::driver::ModelTokenUsage {
            model: "claude-sonnet-4-5".into(),
            usage: TokenUsage {
                output_tokens: 10,
                ..TokenUsage::default()
            },
            reported: Some(UsageReported::all()),
            reported_cost_micros: Some(100_000),
        }],
        usage_reported: Some(UsageReported::all()),
        usage_from_session_log: false,
        session_report: None,
        single_request: false,
        tool_activity: true,
    };
    acct.fail_next_turn(
        ProviderError::new(ErrorKind::Unavailable, "round 2 HTTP 500")
            .with_partial_outcome(partial),
    );
    let mut turn = Fixture::claude_turn_spec("wf-partial-fail");
    turn.strict_pin = true;
    let exec = TurnExecutionContext::new(Arc::new(FnSink(|_| {})));
    let res = fx.hub.run_turn_streaming(turn, &exec).unwrap();
    assert_eq!(res["status"], "failed", "{res}");

    let rec = fx.records().pop().unwrap();
    assert_eq!(rec.model, "claude-sonnet-4-5");
    assert_eq!(rec.equivalent_cost_micros, Some(100_000));
    assert_eq!(rec.trace.cost_source, Some(CostSource::ProviderReported));

    let budget = fx.hub.budget_status(None).unwrap();
    assert_eq!(budget["totals"]["actual_usd"]["micros"], 100_000);

    let evs = fx.events.lock().unwrap().clone();
    let failed = evs
        .iter()
        .find(|e| e.event_type == tamma_providers::events::TURN_FAILED)
        .unwrap();
    assert_eq!(failed.payload["actualModel"], "claude-sonnet-4-5");
    assert_eq!(failed.payload["costMicros"], 100_000);
    assert_eq!(failed.payload["costSource"], "provider_reported");
    assert!(failed.payload["error"]["partial_outcome"].is_null());
}

#[test]
fn known_model_with_no_reported_tokens_or_cost_reports_zero_cost_known_turns() {
    use tamma_providers::pricing::Pricing;
    use tamma_providers::turn_usage::{
        price_turn, summarize, GroupBy, ModelSource, TokenCount, TotalsFilter, TurnFacts,
        TurnTokens, UsageSource,
    };
    let rec = price_turn(
        &Pricing::shipped(),
        TurnFacts {
            turn_id: "t-known-no-tokens".into(),
            at_ms: 1_700_000_000_000,
            project_id: Some("p1".into()),
            run_id: Some("r1".into()),
            role: "developer".into(),
            agent_id: "a1".into(),
            account_id: "claude-work".into(),
            provider: "claude".into(),
            billing: "subscription".into(),
            model: "claude-sonnet-4-5".into(),
            model_source: ModelSource::Reported,
            pricing_model: None,
            model_usage: Vec::new(),
            multi_model_single_total: false,
            tokens: TurnTokens {
                input: TokenCount::NOT_REPORTED,
                output: TokenCount::NOT_REPORTED,
                cache_read: TokenCount::NOT_REPORTED,
                cache_write: TokenCount::NOT_REPORTED,
                reasoning: TokenCount::NOT_REPORTED,
            },
            usage_source: UsageSource::Turn,
            duration_ms: Some(1_000),
            provider_reported_cost_micros: None,
            single_request: true,
            session_totals: tamma_providers::turn_usage::SessionTotals::TurnOwn,
        },
    );
    assert_eq!(rec.equivalent_cost_micros, None);
    let s = summarize([&rec], &TotalsFilter::default(), &[GroupBy::Model]);
    assert_eq!(s.total.turns, 1);
    assert_eq!(s.total.cost_known_turns, 0);
    assert_eq!(s.total.price_unknown_turns, 0);
    assert_eq!(s.total.not_reported_turns, 1);
    let row = s.groups[&GroupBy::Model]
        .iter()
        .find(|r| r.key == "claude-sonnet-4-5")
        .unwrap();
    assert_eq!(row.turns, 1);
    assert_eq!(row.cost_known_turns, 0);
    let json = serde_json::to_value(&s.total).unwrap();
    assert_eq!(json["cost_known_turns"], 0);
}
