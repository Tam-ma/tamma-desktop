//! Every completed turn appends one `COST.TURN.RECORDED` record: Tamma's own turns included,
//! with the model that actually ran, unknown counts kept as "not reported", and the price-table
//! version and unit prices stored with the cost.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tamma_providers::clock::SystemClock;
use tamma_providers::driver::{TokenUsage, TurnOutcome, UsageReported};
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::events::TURN_USAGE_RECORDED;
use tamma_providers::turn_usage::{summarize, GroupBy, TotalsFilter, TurnUsageRecord};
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
        headers: Vec::new(),
        usage_id: None,
        model: model.map(str::to_owned),
        usage_reported: reported,
        usage_from_session_log: false,
        single_request: false,
        tool_activity: false,
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    hub: Arc<ProviderHub>,
    factory: Arc<ScriptedFactory>,
    events: Arc<Mutex<Vec<ProviderEvent>>>,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink: EventSink = {
            let events = events.clone();
            Arc::new(move |e: ProviderEvent| events.lock().unwrap().push(e))
        };
        let factory = ScriptedFactory::new();
        let hub = Arc::new(
            ProviderHub::open(
                HubConfig {
                    providers_dir: dir.path().join("providers"),
                    factory: factory.clone(),
                    clock: Arc::new(SystemClock),
                    ambient: AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]),
                    default_mcp_servers: Vec::new(),
                    env_secrets: std::sync::Arc::new(tamma_providers::env_secrets::NoKeychain),
                    sign_in_keychain: std::sync::Arc::new(
                        tamma_providers::sign_ins::NoKeychainItems,
                    ),
                },
                sink,
                tamma_core::agent_pids::AgentPidRegistry::new(),
            )
            .unwrap(),
        );
        hub.register(spec(json!({
            "instance_id": "claude-work", "driver": "claude", "account": "work",
            "models": ["claude-haiku-4-5", "claude-sonnet-4-5"]
        })))
        .unwrap();
        // The person ranked this account, with its default model, for every kind of work.
        let roles: Vec<Value> = tamma_providers::roles::WORK_ROLES
            .iter()
            .map(
                |w| json!({"role": w.id, "entries": [{"instance_id": "claude-work", "model": ""}]}),
            )
            .collect();
        hub.set_roles(spec(json!({"roles": roles}))).unwrap();
        Fixture {
            _dir: dir,
            hub,
            factory,
            events,
        }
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
        self.hub
            .run_turn(spec(json!({
                "workflow_id": format!("thread-{role}"), "role": role, "task": "t", "input": "go",
                "project_id": "p1", "run_id": run, "agent_id": format!("agent-{role}")
            })))
            .unwrap()
    }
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
    fx.run("implementer", None);
    let rec = fx.records().pop().unwrap();
    assert!(!rec.model.is_empty(), "the model is never empty");
    // The account lists several Sonnet generations, so the alias names no single model: it is
    // kept, and the price table maps Claude Code's `sonnet` to the current generation.
    assert_eq!(rec.model, "sonnet");
    assert_eq!(rec.price_model.as_deref(), Some("claude-sonnet-5-5"));
    assert_eq!(json_source(&rec), "account_default");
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
