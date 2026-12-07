//! Every event the hub emits must be accepted by the real `tamma-store` (event-type grammar,
//! tag rules and the `provider_instances` projection contract), carry no secrets and no machine
//! paths. A rejected append is only logged by the daemon, so this guards against silently lost
//! `PROVIDER.*` evidence.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tamma_core::{EventType, NewEvent};
use tamma_providers::clock::SystemClock;
use tamma_providers::driver::ProviderError;
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::usage::{Provenance, ResetCredit, UsageSnapshot, UsageWindow, WindowKind};
use tamma_providers::{AmbientEnv, EventSink, HubConfig, ProviderEvent, ProviderHub};
use tamma_store::{AppendRequest, Store, StoreConfig};

const SECRET: &str = "fake-api-credential-for-contract-test";

fn now_ms() -> i64 {
    i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

fn weekly(pct: f64, at: i64, credits: Vec<ResetCredit>) -> UsageSnapshot {
    UsageSnapshot {
        checked_at_ms: at,
        full: true,
        windows: vec![UsageWindow {
            id: "weekly".into(),
            kind: WindowKind::Weekly,
            label: "weekly".into(),
            used_percent: pct,
            resets_at_ms: Some(at + 86_400_000),
            window_duration_mins: Some(10_080),
            model_scope: None,
            group: None,
            provenance: Provenance::UpstreamProbe,
        }],
        reset_credits: credits,
        zero_spend_cap: None,
        source: Provenance::UpstreamProbe,
        runtime: None,
        renewal: None,
    }
}

fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

#[derive(Default)]
struct Seen {
    types: BTreeSet<&'static str>,
    rejected: Vec<String>,
    payloads: Vec<String>,
}

#[test]
fn every_emitted_event_is_accepted_by_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_at(
        &dir.path().join("tamma.db"),
        &dir.path().join("blobs"),
        StoreConfig::default(),
    )
    .unwrap();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let sink: EventSink = {
        let seen = seen.clone();
        Arc::new(move |e: ProviderEvent| {
            let mut s = seen.lock().unwrap();
            s.types.insert(e.event_type);
            s.payloads.push(e.payload.to_string());
            let result = EventType::parse(e.event_type)
                .map_err(|err| err.to_string())
                .and_then(|ty| {
                    e.tags
                        .iter()
                        .try_fold(NewEvent::new(ty, e.payload.clone()), |ev, (k, v)| {
                            ev.with_tag(k, v).map_err(|err| err.to_string())
                        })
                })
                .and_then(|ev| {
                    store
                        .append(AppendRequest::events(vec![ev]))
                        .map_err(|err| err.to_string())
                });
            if let Err(err) = result {
                s.rejected.push(format!("{}: {err}", e.event_type));
            }
        })
    };

    let factory = ScriptedFactory::new();
    let providers_dir = dir.path().join("providers");
    let hub = Arc::new(
        ProviderHub::open(
            HubConfig {
                providers_dir: providers_dir.clone(),
                factory: factory.clone(),
                clock: Arc::new(SystemClock),
                ambient: AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]),
                default_mcp_servers: Vec::new(),
                secrets: None,
                env_secrets: std::sync::Arc::new(tamma_providers::env_secrets::NoKeychain),
                sign_in_keychain: std::sync::Arc::new(tamma_providers::sign_ins::NoKeychainItems),
            },
            sink,
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );

    // Registry, chains and a cross-vendor failover with handoff.
    for p in [
        json!({"instance_id": "claude-work", "driver": "claude", "account": "work", "models": ["claude-opus-5-5"]}),
        json!({"instance_id": "codex-work", "driver": "codex", "account": "work", "models": ["gpt-6.2-astra"]}),
        json!({"instance_id": "api-work", "driver": "anthropicApi", "credential": {"source": "inline", "value": SECRET}}),
    ] {
        hub.register(spec(p)).unwrap();
    }
    hub.set_chain(spec(
        json!({"chain": {"id": "coding", "scope": {"role": "coder"}, "entries": [
            {"instance_id": "claude-work", "model": "claude-opus-5-5"},
            {"instance_id": "codex-work", "model": "gpt-6.2-astra"}
        ]}}),
    ))
    .unwrap();
    hub.set_chain(spec(
        json!({"chain": {"id": "paid", "scope": {"project": "billing", "role": "orchestrator"}, "entries": [
            {"instance_id": "api-work", "model": "claude-sonnet-5-5"}
        ]}}),
    ))
    .unwrap();
    let turn = |input: &str| {
        spec(json!({"workflow_id": "wf-1", "role": "coder", "task": "t", "input": input}))
    };
    hub.run_turn(turn("step 1")).unwrap();
    factory
        .account("claude-work")
        .fail_next_turn(ProviderError::quota(
            "weekly",
            WindowKind::Weekly,
            Some(now_ms() + 86_400_000),
        ));
    let r = hub.run_turn(turn("step 2")).unwrap();
    assert_eq!(r["selected"]["instance_id"], "codex-work", "{r}");

    // Verified recovery → switch-back; explicit redemption (including an uncertain attempt).
    let t0 = now_ms() + 1_000;
    let credit = ResetCredit {
        id: "credit-1".into(),
        label: "Weekly reset".into(),
        window_id: Some("weekly".into()),
        expires_at_ms: None,
    };
    let claude = factory.account("claude-work");
    claude.set_credits(&["credit-1"]);
    claude.set_probe(Ok(weekly(5.0, t0, vec![credit.clone()])));
    assert_eq!(hub.probe("claude-work").unwrap()["recovered"], true);
    claude.set_redeem_mode(tamma_providers::drivers::RedeemMode::TimeoutAfterSpend);
    hub.redeem(spec(json!({"command_id": "7d3f6f0e-4a8b-4d2c-9e1f-0a1b2c3d4e5f", "instance_id": "claude-work", "credit_id": "credit-1"})))
        .unwrap();
    claude.set_probe(Ok(weekly(0.0, t0 + 1_000, vec![])));
    hub.probe("claude-work").unwrap();
    hub.run_turn(turn("step 3")).unwrap();

    // Budgets: price book, soft alert, hard veto, cost buckets.
    hub.budget_set(spec(json!({
        "prices": {"version": "2026-11", "models": {"claude-sonnet-5-5": {"input_per_mtok": 3_000_000, "output_per_mtok": 15_000_000}}},
        "scope": "project:billing", "period": "daily", "hard_limit_micros": 10_000, "soft_limit_micros": 1
    })))
    .unwrap();
    let paid = |input: &str, max: u64| {
        spec(
            json!({"workflow_id": "wf-b", "project_id": "billing", "input": input, "max_output_tokens": max}),
        )
    };
    assert_eq!(
        hub.run_turn(paid("big", 10_000)).unwrap()["status"],
        "suspended"
    );
    assert_eq!(
        hub.run_turn(paid("small", 100)).unwrap()["status"],
        "completed"
    );

    // Manual switch, credential replacement, sign-out, removal.
    hub.select(spec(
        json!({"workflow_id": "wf-1", "role": "coder", "target_instance_id": "codex-work"}),
    ))
    .unwrap();
    hub.set_credential(
        "api-work",
        None,
        spec(json!({"source": "inline", "value": "replacement-fake-credential"})),
    )
    .unwrap();
    hub.sign_out("codex-work").unwrap();
    hub.remove("api-work", None).unwrap();

    let s = seen.lock().unwrap();
    assert!(
        s.rejected.is_empty(),
        "store rejected events: {:#?}",
        s.rejected
    );
    for ty in [
        "PROVIDER.ACCOUNT.REGISTERED",
        "PROVIDER.QUOTA.UPDATED",
        "PROVIDER.QUOTA.EXHAUSTED",
        "PROVIDER.FAILOVER.SWITCHED",
        "PROVIDER.QUOTA.RECOVERED",
        "PROVIDER.CREDENTIAL.REPLACED",
        "PROVIDER.ACCOUNT.SIGNED_OUT",
        "PROVIDER.ACCOUNT.REMOVED",
        "BUDGET.RESERVE.DENIED",
        "COST.USAGE.RECORDED",
        "QUOTA.CREDIT.UNCERTAIN",
    ] {
        assert!(
            s.types.contains(ty),
            "scenario did not exercise {ty}; saw {:?}",
            s.types
        );
    }
    let root = dir.path().to_str().unwrap();
    for p in &s.payloads {
        assert!(
            !p.contains(SECRET) && !p.contains("replacement-fake-credential"),
            "secret in {p}"
        );
        assert!(!p.contains(root), "machine path in {p}");
    }
}

#[test]
fn changing_the_binary_retries_an_unsupported_quota_method() {
    let dir = tempfile::tempdir().unwrap();
    let factory = ScriptedFactory::new();
    let hub = Arc::new(
        ProviderHub::open(
            HubConfig {
                factory: factory.clone(),
                // Tamma's folder beside the program set by path, not around it.
                ..HubConfig::new(dir.path().join("tamma").join("providers"))
            },
            Arc::new(|_| {}),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    hub.register(spec(json!({"instance_id":"work","driver":"codex"})))
        .unwrap();
    factory
        .account("work")
        .set_probe(Err(ProviderError::unsupported("no quota method")));
    assert_eq!(
        hub.probe("work").unwrap()["usage"]["probe_supported"],
        false
    );
    hub.update(spec(
        json!({"instance_id":"work","display_name":"New label"}),
    ))
    .unwrap();
    let supported =
        || hub.quota_snapshot(Some("work")).unwrap()["accounts"][0]["probe_supported"].clone();
    assert_eq!(supported(), false);
    // A program Tamma can start: a chosen file is checked like one found by name.
    let cli = dir.path().join(if cfg!(windows) {
        "new-cli.exe"
    } else {
        "new-cli"
    });
    std::fs::write(&cli, "#!/bin/sh\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    hub.update(spec(json!({"instance_id":"work","binary":cli})))
        .unwrap();
    assert!(supported().is_null());
}

/// Run history (which account and model did each role's work) is a record of runs, not a
/// change to the account: it must never be folded into the `provider_instances` read model.
#[test]
fn run_history_never_patches_the_account_projection() {
    use tamma_providers::events as ev;
    let t = ev::ROLE_RESOLVED;
    let parsed = EventType::parse(t).unwrap();
    assert_ne!(parsed.aggregate(), "PROVIDER", "{t}");
    assert!(
        tamma_store::projection::spec_for(parsed.aggregate()).is_none(),
        "{t} would patch a read model"
    );
}
