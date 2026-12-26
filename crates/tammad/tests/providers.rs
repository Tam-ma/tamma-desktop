//! Epic D3 end-to-end daemon tests: `provider.*` RPC against deterministic scripted drivers.
//!
//! No paid accounts, binaries or network: every provider is a [`ScriptedFactory`] account and
//! the ambient environment is a fixed canary set.
#![allow(clippy::disallowed_types)]
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;

use common::*;
use serde_json::{json, Value};
use tamma_core::ErrorCode;
use tamma_providers::driver::ProviderError;
use tamma_providers::drivers::{RedeemMode, ScriptedFactory};
use tamma_providers::usage::{ResetCredit, UsageSnapshot, UsageWindow, WindowKind};
use tamma_providers::{AmbientEnv, HubConfig};
use tammad::{Client, RunningDaemon};

const SECRET: &str = "fake-api-credential-for-tests";

fn canaries() -> Vec<(String, String)> {
    [
        ("PATH", "/usr/bin:/bin"),
        ("LANG", "C.UTF-8"),
        ("HOME", "/real/home/of/user"),
        ("ANTHROPIC_API_KEY", "ambient-canary-anthropic"),
        ("OPENAI_API_KEY", "ambient-canary-openai"),
        ("Anthropic_Api_Key", "ambient-canary-mixed"),
        ("SSH_AUTH_SOCK", "/tmp/ambient-canary.sock"),
        ("LD_PRELOAD", "/ambient-canary.so"),
        ("CLAUDE_CONFIG_DIR", "/real/home/of/user/.claude"),
    ]
    .iter()
    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
    .collect()
}

async fn start(home: &Home, factory: &Arc<ScriptedFactory>) -> RunningDaemon {
    let mut config = home.config();
    config.providers = HubConfig {
        providers_dir: home.root.path().join("providers"),
        factory: factory.clone(),
        clock: Arc::new(tamma_providers::clock::SystemClock),
        ambient: AmbientEnv::Fixed(canaries()),
        default_mcp_servers: Vec::new(),
        secrets: None,
        env_secrets: std::sync::Arc::new(tamma_providers::env_secrets::NoKeychain),
        sign_in_keychain: std::sync::Arc::new(tamma_providers::sign_ins::NoKeychainItems),
    };
    tammad::start(config).await.unwrap()
}

fn now_ms() -> i64 {
    i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

fn code(err: &tammad::ClientError) -> Option<ErrorCode> {
    err.rpc().and_then(|e| e.kind())
}

async fn all_events(c: &mut Client) -> Vec<Value> {
    let mut out = Vec::new();
    let mut after = "0".to_owned();
    loop {
        let page = c
            .call("events.replay", json!({"after_seq": after, "limit": 128}))
            .await
            .unwrap();
        out.extend(page["events"].as_array().unwrap().iter().cloned());
        if page["has_more"] != true {
            return out;
        }
        after = page["next_after_seq"].as_str().unwrap().to_owned();
    }
}

fn of_type<'a>(events: &'a [Value], ty: &str) -> Vec<&'a Value> {
    events.iter().filter(|e| e["type"] == ty).collect()
}

async fn register(c: &mut Client, params: Value) -> Value {
    c.call("provider.account.register", params).await.unwrap()
}

fn weekly(pct: f64, at: i64) -> UsageSnapshot {
    UsageSnapshot {
        checked_at_ms: at,
        full: true,
        windows: vec![
            UsageWindow {
                id: "session".into(),
                kind: WindowKind::Session,
                label: "5h".into(),
                used_percent: 10.0,
                resets_at_ms: Some(at + 3_600_000),
                window_duration_mins: Some(300),
                model_scope: None,
                group: None,
                provenance: tamma_providers::usage::Provenance::UpstreamProbe,
            },
            UsageWindow {
                id: "weekly".into(),
                kind: WindowKind::Weekly,
                label: "weekly".into(),
                used_percent: pct,
                resets_at_ms: Some(at + 86_400_000),
                window_duration_mins: Some(10_080),
                model_scope: None,
                group: None,
                provenance: tamma_providers::usage::Provenance::UpstreamProbe,
            },
        ],
        reset_credits: vec![],
        zero_spend_cap: None,
        source: tamma_providers::usage::Provenance::UpstreamProbe,
        runtime: None,
        renewal: None,
    }
}

#[tokio::test]
async fn multi_account_isolation_registry_and_restart() {
    let home = Home::new();
    let factory = ScriptedFactory::new();
    let daemon = start(&home, &factory).await;
    let mut c = client(&daemon).await;
    let features = &c.ack.as_ref().unwrap().capabilities.features;
    assert!(features.iter().any(|f| f == "providers"));

    register(&mut c, json!({"instance_id": "claude-work", "driver": "claude", "account_home": "isolated", "account": "work", "plan": "max", "models": ["claude-opus-5-5"]})).await;
    register(&mut c, json!({"instance_id": "claude-personal", "driver": "claude", "account_home": "isolated", "account": "personal", "plan": "pro", "models": ["claude-opus-5-5"]})).await;
    let api = register(
        &mut c,
        json!({"instance_id": "api-work", "driver": "anthropicApi", "models": ["claude-sonnet-5-5"],
               "credential": {"source": "inline", "value": SECRET}}),
    )
    .await;
    assert_eq!(api["credential"]["source"], "vault");
    assert_eq!(api["billing"], "api");
    assert!(
        !api.to_string().contains(SECRET),
        "secrets are never echoed"
    );

    // Case-colliding alias and forbidden overrides are rejected.
    let err = c
        .call(
            "provider.account.register",
            json!({"instance_id": "Claude-Work", "driver": "claude"}),
        )
        .await
        .unwrap_err();
    assert_eq!(code(&err), Some(ErrorCode::Conflict));
    let err = c
        .call("provider.account.register", json!({"instance_id": "x", "driver": "claude", "env": {"NODE_OPTIONS": "--require evil"}}))
        .await
        .unwrap_err();
    assert_eq!(code(&err), Some(ErrorCode::InvalidParams));

    for (id, project, model) in [
        ("claude-work", "work", "claude-opus-5-5"),
        ("claude-personal", "personal", "claude-opus-5-5"),
        ("api-work", "api", "claude-sonnet-5-5"),
    ] {
        c.call(
            "provider.routing.chain.set",
            json!({"chain": {"id": format!("{project}-chain"), "scope": {"project": project, "role": "orchestrator"}, "entries": [{"instance_id": id, "model": model}]}}),
        )
        .await
        .unwrap();
        let r = c
            .call("provider.turn.run", json!({"workflow_id": format!("wf-{project}"), "project_id": project, "input": "hello", "max_output_tokens": 64}))
            .await
            .unwrap();
        assert_eq!(r["status"], "completed", "{r}");
        assert_eq!(r["selected"]["instance_id"], id);
    }

    let env_of = |id: &str| factory.account(id).env_seen().last().cloned().unwrap();
    let (work, personal, api_env) = (
        env_of("claude-work"),
        env_of("claude-personal"),
        env_of("api-work"),
    );
    let providers_dir = home.root.path().join("providers");
    assert_eq!(work["HOME"], "/real/home/of/user");
    assert_eq!(personal["HOME"], work["HOME"]);
    assert_ne!(work["CLAUDE_CONFIG_DIR"], personal["CLAUDE_CONFIG_DIR"]);
    for env in [&work, &personal, &api_env] {
        for (k, v) in env {
            assert!(
                !v.contains("ambient-canary"),
                "{k} leaked an ambient canary"
            );
        }
        assert!(!env.contains_key("SSH_AUTH_SOCK") && !env.contains_key("LD_PRELOAD"));
    }
    assert!(
        !work.contains_key("ANTHROPIC_API_KEY"),
        "no ambient fallback for subscriptions"
    );
    assert_eq!(
        api_env["ANTHROPIC_API_KEY"], SECRET,
        "explicit binding only"
    );

    let status = c
        .call(
            "provider.account.status",
            json!({"instance_id": "claude-work"}),
        )
        .await
        .unwrap();
    assert_eq!(status["health"]["status"], "healthy");
    assert_eq!(status["capabilities"]["protocol"], "scripted");
    assert_eq!(
        factory.account("claude-work").counters().sessions_started,
        1,
        "health starts no session"
    );

    // Removal: stale generation rejected, profile purged, and the id is free again.
    let err = c
        .call(
            "provider.account.remove",
            json!({"instance_id": "claude-personal", "expected_generation": 9}),
        )
        .await
        .unwrap_err();
    assert_eq!(code(&err), Some(ErrorCode::Conflict));
    let personal = c
        .call(
            "provider.account.status",
            json!({"instance_id":"claude-personal"}),
        )
        .await
        .unwrap();
    c.call(
        "provider.account.remove",
        json!({"instance_id": "claude-personal", "expected_generation": personal["account"]["config_generation"]}),
    )
    .await
    .unwrap();
    assert!(!providers_dir.join("claude-personal").exists());
    let again = c
        .call(
            "provider.account.register",
            json!({"instance_id": "claude-personal", "driver": "codex"}),
        )
        .await
        .unwrap();
    // A new account under the old name: its generations start above the removed one's.
    assert!(
        again["config_generation"].as_u64().unwrap()
            > personal["account"]["config_generation"].as_u64().unwrap()
    );

    // Events: projected account shapes, no secrets or machine paths.
    let events = all_events(&mut c).await;
    let updates = of_type(&events, "PROVIDER.QUOTA.UPDATED");
    let u = updates
        .iter()
        .find(|e| e["payload"]["accountId"] == "claude-work")
        .unwrap();
    assert_eq!(u["payload"]["provider"], "claude");
    assert_eq!(u["payload"]["account"], "work");
    assert!(u["payload"]["live"].is_object() && u["payload"]["passive"].is_object());
    assert!(u["tags"].to_string().contains("providerInstanceId"));
    assert_eq!(of_type(&events, "PROVIDER.ACCOUNT.REGISTERED").len(), 4);
    assert_eq!(of_type(&events, "PROVIDER.ACCOUNT.REMOVED").len(), 1);
    let all = serde_json::to_string(&events).unwrap();
    assert!(!all.contains(SECRET));
    assert!(!all.contains("account_key") && !all.contains("accountKey"));
    let saved = std::fs::read_to_string(providers_dir.join("state.json")).unwrap();
    assert!(
        !saved.contains(SECRET),
        "the API key is never stored in the state"
    );
    assert!(
        !all.contains(home.root.path().to_str().unwrap()),
        "no machine paths in events"
    );

    // Restart preserves bindings; the removed account is history only.
    drop(c);
    daemon.shutdown().await;
    let daemon = start(&home, &factory).await;
    let mut c = client(&daemon).await;
    let list = c
        .call("provider.account.list", json!({"include_removed": true}))
        .await
        .unwrap();
    let accounts = list["accounts"].as_array().unwrap();
    assert_eq!(accounts.len(), 3);
    assert!(accounts
        .iter()
        .any(|a| a["instance_id"] == "claude-personal" && a["driver"] == "codex"));
    assert!(accounts.iter().all(|a| a["state"] != "removed"));
    assert!(!list.to_string().contains("account_key"));
    let r = c
        .call("provider.turn.run", json!({"workflow_id": "wf-api", "project_id": "api", "input": "again", "max_output_tokens": 64}))
        .await
        .unwrap();
    assert_eq!(r["status"], "completed");
    assert_eq!(env_of("api-work")["ANTHROPIC_API_KEY"], SECRET);
    daemon.shutdown().await;
}

#[tokio::test]
async fn weekly_exhaustion_failover_handoff_and_verified_switchback() {
    let home = Home::new();
    let factory = ScriptedFactory::new();
    let daemon = start(&home, &factory).await;
    let mut c = client(&daemon).await;
    register(&mut c, json!({"instance_id": "claude-work", "driver": "claude", "account": "work", "models": ["claude-opus-5-5"]})).await;
    register(&mut c, json!({"instance_id": "codex-work", "driver": "codex", "account": "work", "models": ["gpt-6.2-astra"]})).await;
    let chain = c
        .call(
            "provider.routing.chain.set",
            json!({
                "expected_revision": 0,
                "tiers": [{"id": "frontier-architect", "models": ["claude-opus-5-5", "gpt-6.2-astra"]}],
                "chain": {"id": "coding", "scope": {"role": "coder"}, "entries": [
                    {"instance_id": "claude-work", "model": "claude-opus-5-5", "tier": "frontier-architect"},
                    {"instance_id": "codex-work", "model": "gpt-6.2-astra", "tier": "frontier-architect"}
                ]}
            }),
        )
        .await
        .unwrap();
    assert_eq!(chain["revision"], 1);

    let turn = |input: &str| json!({"workflow_id": "wf-1", "role": "coder", "task": "implement feature", "input": input});
    for i in 1..=2 {
        let r = c
            .call("provider.turn.run", turn(&format!("step {i}")))
            .await
            .unwrap();
        assert_eq!(r["selected"]["instance_id"], "claude-work");
    }
    let claude = factory.account("claude-work");
    let codex = factory.account("codex-work");
    let claude_thread = claude.requests()[1].native_thread_id.clone().unwrap();

    // Scripted weekly exhaustion → automatic cross-vendor failover with a full handoff.
    claude.fail_next_turn(ProviderError::quota(
        "weekly",
        WindowKind::Weekly,
        Some(now_ms() + 86_400_000),
    ));
    let r = c.call("provider.turn.run", turn("step 3")).await.unwrap();
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["selected"]["instance_id"], "codex-work");
    assert_eq!(r["attempts"].as_array().unwrap().len(), 2);
    assert_eq!(r["handoff"]["strategy"], "full");
    assert_eq!(r["handoff"]["covered_runs"], json!([1, 2]));
    let codex_req = codex.requests()[0].clone();
    assert_eq!(codex_req.input, "step 3", "user input carried separately");
    assert!(codex_req
        .handoff
        .as_ref()
        .unwrap()
        .summary
        .contains("step 2"));

    let r = c.call("provider.turn.run", turn("step 4")).await.unwrap();
    assert_eq!(r["selected"]["instance_id"], "codex-work");
    assert!(r["handoff"].is_null(), "codex already covers every run");

    // A probe still showing 100% is not a recovery; a past-looking reset is not trusted either.
    let t0 = now_ms() + 1_000;
    claude.set_probe(Ok(weekly(100.0, t0)));
    let p = c
        .call(
            "provider.quota.probe",
            json!({"instance_id": "claude-work"}),
        )
        .await
        .unwrap();
    assert_eq!(p["recovered"], false);
    assert_eq!(p["usage"]["status"], "exhausted");
    assert_eq!(p["usage"]["windows"][0]["badge"], "Live");

    // Verified recovery → automatic switch-back at this safe (idle) boundary.
    claude.set_probe(Ok(weekly(12.0, t0 + 1_000)));
    let p = c
        .call(
            "provider.quota.probe",
            json!({"instance_id": "claude-work"}),
        )
        .await
        .unwrap();
    assert_eq!(p["recovered"], true);
    assert_eq!(p["usage"]["status"], "active");

    let retried = c
        .call(
            "provider.limits.try_again",
            json!({"instance_id":"claude-work"}),
        )
        .await
        .unwrap();
    assert_eq!(retried["status"], "back");
    assert_eq!(retried["method"], "usage_read");
    let totals = c.call("provider.usage.totals", json!({})).await.unwrap();
    assert_eq!(
        totals["price_table_version"],
        tamma_providers::pricing::Pricing::shipped().version()
    );

    // The resumed native thread receives only the missed runs.
    let r = c.call("provider.turn.run", turn("step 5")).await.unwrap();
    assert_eq!(r["selected"]["instance_id"], "claude-work");
    assert_eq!(r["handoff"]["strategy"], "delta");
    assert_eq!(r["handoff"]["covered_runs"], json!([3, 4]));
    let last = claude.requests().last().cloned().unwrap();
    assert_eq!(
        last.native_thread_id.as_deref(),
        Some(claude_thread.as_str())
    );
    let summary = last.handoff.unwrap().summary;
    assert!(
        summary.contains("step 3") && summary.contains("step 4") && !summary.contains("step 2")
    );

    let plan = c
        .call(
            "provider.handoff.plan",
            json!({"workflow_id": "wf-1", "target_instance_id": "codex-work"}),
        )
        .await
        .unwrap();
    assert_eq!(plan["strategy"], "delta");
    assert_eq!(plan["covered_runs"], json!([5]));
    // A fresh-session step (a workflow step) of the same work is handed nothing here (no
    // stopped attempt of its stage) and resumes no session, as its turn would be; so is a review.
    for step in [
        json!({"fresh_session": true, "stage_id": "implement"}),
        json!({"review": true}),
    ] {
        let mut params = json!({"workflow_id": "wf-1", "target_instance_id": "codex-work"});
        params
            .as_object_mut()
            .unwrap()
            .extend(step.as_object().unwrap().clone());
        let fresh = c.call("provider.handoff.plan", params).await.unwrap();
        assert_eq!(fresh["covered_runs"], json!([]), "{fresh}");
        assert_eq!(fresh["summary"], "", "{fresh}");
        assert!(fresh["target_native_thread_id"].is_null(), "{fresh}");
    }

    let events = all_events(&mut c).await;
    let ex = of_type(&events, "PROVIDER.QUOTA.EXHAUSTED");
    assert_eq!(ex.len(), 1);
    assert_eq!(ex[0]["payload"]["accountId"], "claude-work");
    assert_eq!(ex[0]["payload"]["to"], "codex-work");
    assert_eq!(ex[0]["payload"]["task"], "implement feature");
    assert_eq!(ex[0]["payload"]["window"], "weekly");
    let rec = of_type(&events, "PROVIDER.QUOTA.RECOVERED");
    assert_eq!(rec.len(), 1);
    assert_eq!(rec[0]["payload"]["accountId"], "claude-work");
    assert_eq!(rec[0]["payload"]["switchedFrom"], "codex-work");
    assert_eq!(of_type(&events, "PROVIDER.SWITCHBACK.COMPLETED").len(), 1);
    let trig = of_type(&events, "PROVIDER.FAILOVER.TRIGGERED");
    assert_eq!(trig.len(), 1);
    assert_eq!(trig[0]["payload"]["chainRevision"], 1);
    assert!(trig[0]["payload"]["decisions"].as_array().unwrap().len() == 2);
    let prepared = of_type(&events, "CONTEXT_HANDOFF.PREPARE.SUCCEEDED");
    assert_eq!(prepared.len(), 2);
    assert_eq!(prepared[1]["payload"]["strategy"], "delta");
    // Causal order: exhausted before the replacement turn completed.
    let pos = |ty: &str| events.iter().position(|e| e["type"] == ty).unwrap();
    assert!(pos("PROVIDER.FAILOVER.TRIGGERED") < pos("PROVIDER.QUOTA.EXHAUSTED"));
    assert!(pos("PROVIDER.QUOTA.EXHAUSTED") < pos("CONTEXT_HANDOFF.PREPARE.SUCCEEDED"));
    daemon.shutdown().await;
}

#[tokio::test]
async fn hard_budget_veto_and_ledger_buckets() {
    let home = Home::new();
    let factory = ScriptedFactory::new();
    let daemon = start(&home, &factory).await;
    let mut c = client(&daemon).await;
    register(&mut c, json!({"instance_id": "api-work", "driver": "anthropicApi", "credential": {"source": "inline", "value": SECRET}})).await;
    register(
        &mut c,
        json!({"instance_id": "claude-work", "driver": "claude"}),
    )
    .await;
    c.call(
        "provider.routing.chain.set",
        json!({"chain": {"id": "paid", "scope": {"project": "billing", "role": "orchestrator"}, "entries": [{"instance_id": "api-work", "model": "claude-sonnet-5-5"}]}}),
    )
    .await
    .unwrap();
    c.call(
        "provider.routing.chain.set",
        json!({"chain": {"id": "sub", "scope": {"project": "sub", "role": "orchestrator"}, "entries": [{"instance_id": "claude-work", "model": "claude-sonnet-5-5"}]}}),
    )
    .await
    .unwrap();
    c.call(
        "provider.budget.set",
        json!({
            "prices": {"version": "2026-11", "models": {"claude-sonnet-5-5": {"input_per_mtok": 3_000_000, "output_per_mtok": 15_000_000}}},
            "scope": "project:billing", "period": "daily", "hard_limit_micros": 10_000, "soft_limit_micros": 1
        }),
    )
    .await
    .unwrap();
    let err = c
        .call(
            "provider.budget.set",
            json!({"scope": "team:x", "hard_limit_micros": 1}),
        )
        .await
        .unwrap_err();
    assert_eq!(code(&err), Some(ErrorCode::InvalidParams));

    // Estimate above the hard cap: vetoed before admission; the driver is never called.
    let r = c
        .call("provider.turn.run", json!({"workflow_id": "wf-b", "project_id": "billing", "input": "big job", "max_output_tokens": 10_000}))
        .await
        .unwrap();
    assert_eq!(r["status"], "suspended", "{r}");
    assert_eq!(r["suspension"]["reason"], "all_candidates_unavailable");
    assert!(r["suspension"]["detail"]
        .as_str()
        .unwrap()
        .contains("budget veto"));
    // Unknown estimate under a hard cap is denied too.
    let r = c
        .call(
            "provider.turn.run",
            json!({"workflow_id": "wf-b", "project_id": "billing", "input": "unbounded"}),
        )
        .await
        .unwrap();
    assert_eq!(r["status"], "suspended");
    assert!(r["suspension"]["detail"]
        .as_str()
        .unwrap()
        .contains("finite"));
    assert_eq!(factory.account("api-work").counters().turns, 0);

    // A bounded request fits: estimated spend lands in `estimated_usd`.
    let r = c
        .call("provider.turn.run", json!({"workflow_id": "wf-b", "project_id": "billing", "input": "small job", "max_output_tokens": 100}))
        .await
        .unwrap();
    assert_eq!(r["status"], "completed", "{r}");
    // Subscription usage is valued separately and never touches cash.
    let r = c
        .call(
            "provider.turn.run",
            json!({"workflow_id": "wf-s", "project_id": "sub", "input": "subscription job"}),
        )
        .await
        .unwrap();
    assert_eq!(r["status"], "completed");

    let status = c.call("provider.budget.status", json!({})).await.unwrap();
    let est = status["totals"]["estimated_usd"]["micros"]
        .as_i64()
        .unwrap();
    let imputed = status["totals"]["imputed_subscription_value_usd"]["micros"]
        .as_i64()
        .unwrap();
    assert!(est > 0 && imputed > 0);
    assert_eq!(status["totals"]["actual_usd"]["micros"], 0);
    let b = &status["budgets"][0];
    assert_eq!(
        b["spent_micros"].as_i64().unwrap(),
        est,
        "imputed value excluded from cash"
    );
    assert_eq!(b["held_micros"], 0, "hold released on settle");

    let events = all_events(&mut c).await;
    assert!(!of_type(&events, "PROVIDER_FAILOVER.CHAIN.EXHAUSTED").is_empty());
    assert!(of_type(&events, "BUDGET.RESERVE.DENIED")
        .iter()
        .any(|e| e["payload"]["stage"] == "admission"));
    assert_eq!(
        of_type(&events, "BUDGET.ALERT.TRIGGERED").len(),
        1,
        "soft alert fires once"
    );
    let buckets: Vec<&Value> = of_type(&events, "COST.USAGE.RECORDED")
        .iter()
        .map(|e| &e["payload"]["bucket"])
        .collect();
    assert!(buckets.contains(&&json!("estimated_usd")));
    assert!(buckets.contains(&&json!("imputed_subscription_value_usd")));
    daemon.shutdown().await;
}

#[tokio::test]
async fn idempotent_explicit_credit_redemption() {
    let home = Home::new();
    let factory = ScriptedFactory::new();
    let daemon = start(&home, &factory).await;
    let mut c = client(&daemon).await;
    register(
        &mut c,
        json!({"instance_id": "codex-work", "driver": "codex"}),
    )
    .await;
    let codex = factory.account("codex-work");
    codex.set_credits(&["credit-1", "credit-2"]);
    let credits = vec![
        ResetCredit {
            id: "credit-1".into(),
            label: "Weekly reset".into(),
            window_id: Some("weekly".into()),
            expires_at_ms: None,
        },
        ResetCredit {
            id: "credit-2".into(),
            label: "Weekly reset".into(),
            window_id: Some("weekly".into()),
            expires_at_ms: None,
        },
    ];
    let t0 = now_ms();
    let mut snap = weekly(100.0, t0);
    snap.reset_credits = credits.clone();
    codex.set_probe(Ok(snap));
    let p = c
        .call("provider.quota.probe", json!({"instance_id": "codex-work"}))
        .await
        .unwrap();
    assert_eq!(p["usage"]["status"], "exhausted");
    assert_eq!(p["usage"]["reset_credits"].as_array().unwrap().len(), 2);
    assert_eq!(codex.counters().redeem_dispatches, 0, "probes never redeem");

    // After the reset upstream shows a fresh window.
    let mut fresh = weekly(0.0, t0 + 1_000);
    fresh.reset_credits = credits.clone();
    codex.set_probe(Ok(fresh));
    let cmd_a = uuid::Uuid::new_v4().to_string();
    let redeem = |cmd: &str, credit: &str| json!({"command_id": cmd, "instance_id": "codex-work", "credit_id": credit, "window_id": "weekly"});
    let r = c
        .call("provider.quota.redeem", redeem(&cmd_a, "credit-1"))
        .await
        .unwrap();
    assert_eq!(r["redemption"]["status"], "reset");
    assert_eq!(r["refresh"]["recovered"], true, "post-confirmation refresh");
    // Same command → original result, no second dispatch.
    let again = c
        .call("provider.quota.redeem", redeem(&cmd_a, "credit-1"))
        .await
        .unwrap();
    assert_eq!(again["replayed"], true);
    assert_eq!(again["redemption"]["status"], "reset");
    // A competing command for the same credit cannot redeem twice.
    let other = c
        .call(
            "provider.quota.redeem",
            redeem(&uuid::Uuid::new_v4().to_string(), "credit-1"),
        )
        .await
        .unwrap();
    assert_eq!(other["redemption"]["status"], "alreadyRedeemed");
    let err = c
        .call("provider.quota.redeem", redeem(&cmd_a, "credit-2"))
        .await
        .unwrap_err();
    assert_eq!(code(&err), Some(ErrorCode::CommandIdReuse));
    assert_eq!(codex.counters().redeem_dispatches, 1);

    // Uncertain timeout after spend: never resent; reconciled from the next observation.
    codex.set_redeem_mode(RedeemMode::TimeoutAfterSpend);
    let cmd_c = uuid::Uuid::new_v4().to_string();
    let r = c
        .call("provider.quota.redeem", redeem(&cmd_c, "credit-2"))
        .await
        .unwrap();
    assert_eq!(r["redemption"]["status"], "uncertain");
    let d = c
        .call(
            "provider.quota.redeem",
            redeem(&uuid::Uuid::new_v4().to_string(), "credit-2"),
        )
        .await
        .unwrap();
    assert_eq!(d["redemption"]["status"], "uncertain");
    assert_eq!(codex.counters().redeem_dispatches, 2, "no blind resend");
    let mut later = weekly(0.0, t0 + 2_000);
    later.reset_credits = credits;
    codex.set_probe(Ok(later));
    c.call("provider.quota.probe", json!({"instance_id": "codex-work"}))
        .await
        .unwrap();
    let replay = c
        .call("provider.quota.redeem", redeem(&cmd_c, "credit-2"))
        .await
        .unwrap();
    assert_eq!(
        replay["redemption"]["status"], "reset",
        "reconciled: credit no longer listed"
    );
    assert_eq!(codex.counters().credits_spent, 2);
    assert!(codex.credits_remaining().is_empty());

    let events = all_events(&mut c).await;
    assert_eq!(of_type(&events, "QUOTA.CREDIT.UNCERTAIN").len(), 1);
    assert!(of_type(&events, "QUOTA.CREDIT.SUCCEEDED")
        .iter()
        .any(|e| e["payload"]["reconciled"] == true));
    daemon.shutdown().await;
}

/// While its first account is under its threshold, a company's accounts switch only on
/// exhaustion or a manual pick, and a recovered account does not take the work back.
#[tokio::test]
async fn same_company_switches_only_on_exhaustion_or_manual_selection() {
    let home = Home::new();
    let account_dir = tempfile::tempdir().unwrap();
    let factory = ScriptedFactory::new();
    let daemon = start(&home, &factory).await;
    let mut c = client(&daemon).await;
    register(
        &mut c,
        json!({"instance_id": "claude-work", "driver": "claude"}),
    )
    .await;
    register(
        &mut c,
        json!({"instance_id": "claude-personal", "driver": "claude", "account_home": {"custom": account_dir.path().canonicalize().unwrap().join(".claude-work")}}),
    )
    .await;
    register(
        &mut c,
        json!({"instance_id":"claude-third", "driver":"claude", "account_home":"isolated"}),
    )
    .await;
    c.call(
        "provider.routing.chain.set",
        json!({"chain": {"id": "solo", "scope": {"role": "orchestrator"}, "entries": [
            {"instance_id": "claude-work", "model": "claude-opus-5-5"},
            {"instance_id": "claude-personal", "model": "claude-opus-5-5"},
            {"instance_id": "claude-third", "model": "claude-opus-5-5"}
        ], "policy": {"mode": "auto_any_in_chain"}}}),
    )
    .await
    .unwrap();
    let sim = c
        .call("provider.routing.simulate", json!({"workflow_id": "wf-x"}))
        .await
        .unwrap();
    assert_eq!(sim["dry_run"], true);
    assert_eq!(sim["selected"]["instance_id"], "claude-work");

    let turn = || json!({"workflow_id": "wf-x", "input": "continue"});
    let work = factory.account("claude-work");
    let checked = now_ms();
    // Under its threshold: a sibling with room does not take the work.
    work.set_probe(Ok(weekly(50.0, checked)));
    c.call(
        "provider.quota.probe",
        json!({"instance_id": "claude-work"}),
    )
    .await
    .unwrap();
    for _ in 0..3 {
        let r = c.call("provider.turn.run", turn()).await.unwrap();
        assert_eq!(r["selected"]["instance_id"], "claude-work");
    }

    work.fail_next_turn(ProviderError::quota(
        "weekly",
        WindowKind::Weekly,
        Some(checked + 3_600_000),
    ));
    let r = c.call("provider.turn.run", turn()).await.unwrap();
    assert_eq!(r["status"], "completed");
    assert_eq!(r["selected"]["instance_id"], "claude-personal");
    work.set_probe(Ok(weekly(10.0, now_ms() + 1000)));
    let p = c
        .call(
            "provider.quota.probe",
            json!({"instance_id": "claude-work"}),
        )
        .await
        .unwrap();
    assert_eq!(p["recovered"], true);
    for _ in 0..3 {
        let r = c.call("provider.turn.run", turn()).await.unwrap();
        assert_eq!(r["selected"]["instance_id"], "claude-personal");
    }
    factory
        .account("claude-personal")
        .fail_next_turn(ProviderError::quota(
            "weekly",
            WindowKind::Weekly,
            Some(checked + 3_600_000),
        ));
    assert_eq!(
        c.call("provider.turn.run", turn()).await.unwrap()["selected"]["instance_id"],
        "claude-third"
    );
    let sel = c
        .call(
            "provider.routing.select",
            json!({"workflow_id": "wf-x", "target_instance_id": "claude-work"}),
        )
        .await
        .unwrap();
    assert_eq!(sel["switch"]["reason"], "manual");
    assert_eq!(
        c.call("provider.turn.run", turn()).await.unwrap()["selected"]["instance_id"],
        "claude-work"
    );

    work.set_probe(Ok(weekly(100.0, now_ms() + 2000)));
    c.call(
        "provider.quota.probe",
        json!({"instance_id": "claude-work"}),
    )
    .await
    .unwrap();
    assert_eq!(
        c.call("provider.turn.run", turn()).await.unwrap()["selected"]["instance_id"],
        "claude-third"
    );
    let resets = checked + 3_600_000;
    factory
        .account("claude-third")
        .fail_next_turn(ProviderError::quota(
            "weekly",
            WindowKind::Weekly,
            Some(resets),
        ));
    let r = c.call("provider.turn.run", turn()).await.unwrap();
    assert_eq!(r["status"], "suspended");
    assert_eq!(r["suspension"]["reason"], "all_candidates_unavailable");
    assert_eq!(r["suspension"]["next_eligible_at_ms"], resets);
    daemon.shutdown().await;
}

/// An account past its usage threshold ranks behind a same-company account under its
/// threshold, or with no reading (supervisor's ruling on `preferred`; the unread sibling is
/// the shepherd's call): an account near its limit takes no work while a sibling has room.
#[tokio::test]
async fn an_account_past_its_threshold_gives_turns_to_a_sibling_with_room() {
    let home = Home::new();
    let factory = ScriptedFactory::new();
    let daemon = start(&home, &factory).await;
    let mut c = client(&daemon).await;
    register(
        &mut c,
        json!({"instance_id": "claude-work", "driver": "claude"}),
    )
    .await;
    register(
        &mut c,
        json!({"instance_id": "claude-personal", "driver": "claude", "account_home": "isolated"}),
    )
    .await;
    c.call(
        "provider.routing.chain.set",
        json!({"chain": {"id": "solo", "scope": {"role": "orchestrator"}, "entries": [
            {"instance_id": "claude-work", "model": "claude-opus-5-5"},
            {"instance_id": "claude-personal", "model": "claude-opus-5-5"}
        ], "policy": {"mode": "auto_any_in_chain"}}}),
    )
    .await
    .unwrap();
    let work = factory.account("claude-work");
    work.set_probe(Ok(weekly(95.0, now_ms())));
    c.call(
        "provider.quota.probe",
        json!({"instance_id": "claude-work"}),
    )
    .await
    .unwrap();
    for _ in 0..3 {
        let r = c
            .call(
                "provider.turn.run",
                json!({"workflow_id": "wf-x", "input": "continue"}),
            )
            .await
            .unwrap();
        assert_eq!(r["status"], "completed", "{r}");
        assert_eq!(r["selected"]["instance_id"], "claude-personal", "{r}");
    }
    assert_eq!(work.counters().turns, 0);
    daemon.shutdown().await;
}

#[tokio::test]
async fn desktop_settings_reach_dispatch_and_catalog() {
    let home = Home::new();
    let factory = ScriptedFactory::new();
    let daemon = start(&home, &factory).await;
    let mut c = client(&daemon).await;
    let role = json!({"role":"implementer"});
    for (id, driver, model) in [
        ("claude-work", "claude", "claude-test"),
        ("codex-work", "codex", "gpt-test"),
    ] {
        register(
            &mut c,
            json!({"instance_id":id,"driver":driver,"models":[model]}),
        )
        .await;
        let auto = c
            .call("provider.routing.chain.get", role.clone())
            .await
            .unwrap();
        assert_eq!(auto["automatic"], true);
        assert!(auto["chain"]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["instance_id"] == id));
        assert_eq!(auto["revision"], 0);
    }
    let cases: Value =
        serde_json::from_str(include_str!("fixtures/desktop-settings.json")).unwrap();
    // Switching is saved before any ranking and still applies to the rankings saved after.
    for name in ["switching", "order", "config", "dial"] {
        let req = &cases[name];
        c.call(req["method"].as_str().unwrap(), req["params"].clone())
            .await
            .unwrap();
    }
    for role in ["implementer", "tester"] {
        let req = json!({"role":role});
        let saved = c
            .call("provider.routing.chain.get", req.clone())
            .await
            .unwrap();
        assert_eq!(saved["automatic"], false);
        assert_eq!(saved["chain"]["policy"]["preemptive_threshold_pct"], 88.0);
        let sim = c.call("provider.routing.simulate", req).await.unwrap();
        assert_eq!(sim["dry_run"], true);
        assert_eq!(sim["selected"]["instance_id"], "codex-work");
    }
    daemon.shutdown().await;
    let daemon = start(&home, &factory).await;
    let mut c = client(&daemon).await;
    let config = c.call("config.resolve", json!({})).await.unwrap();
    assert_eq!(config["studio"]["review"]["minApprovals"], 2);
    assert_eq!(config["value"]["config"]["autonomy"], 87);
    let dial = c.call("governance.dial.get", json!({})).await.unwrap();
    assert_eq!(dial["value"], 87);
    daemon.shutdown().await;
}

#[tokio::test]
async fn threshold_and_return_apply_to_other_companies_and_paid_keys() {
    for driver in ["codex", "anthropicApi"] {
        let home = Home::new();
        let factory = ScriptedFactory::new();
        let daemon = start(&home, &factory).await;
        let mut c = client(&daemon).await;
        for (id, kind) in [("first", "claude"), ("second", driver)] {
            let mut params =
                json!({"instance_id": id, "driver": kind, "models": ["claude-sonnet-5-5"]});
            if kind == "anthropicApi" {
                params["credential"] = json!({"source":"inline", "value":SECRET});
            }
            register(&mut c, params).await;
        }
        c.call(
            "provider.routing.chain.set",
            json!({"chain": {"id": "test", "scope": {"role": "orchestrator"}, "entries": [
                {"instance_id": "first", "model": "claude-sonnet-5-5"}, {"instance_id": "second", "model": "claude-sonnet-5-5"}
            ]}}),
        )
        .await
        .unwrap();
        let turn = || json!({"workflow_id":"wf", "input":"go", "max_output_tokens":64});
        assert_eq!(
            c.call("provider.turn.run", turn()).await.unwrap()["selected"]["instance_id"],
            "first"
        );
        for (pct, expected) in [(95.0, "second"), (10.0, "first")] {
            factory
                .account("first")
                .set_probe(Ok(weekly(pct, now_ms())));
            c.call("provider.quota.probe", json!({"instance_id": "first"}))
                .await
                .unwrap();
            let r = c.call("provider.turn.run", turn()).await.unwrap();
            assert_eq!(r["selected"]["instance_id"], expected, "{driver}: {r}");
        }
        daemon.shutdown().await;
    }
}

/// Only the person, in the app, brings back an account set aside for its approvals.
#[tokio::test]
async fn only_the_apps_own_check_brings_a_set_aside_account_back() {
    let home = Home::new();
    let factory = ScriptedFactory::new();
    let daemon = start(&home, &factory).await;
    let mut app = client(&daemon).await;
    app.call(
        "provider.account.register",
        json!({"instance_id": "work", "driver": "claude", "account_home": "isolated", "models": ["m"]}),
    )
    .await
    .unwrap();
    rank_every_role(&mut app, &[("work", "m")]).await;
    let account = factory.account("work");
    account.set_probe(Ok(weekly(10.0, now_ms())));
    account.fail_next_turn(ProviderError::refused(
        tamma_providers::driver::ReasonCode::ClaudeCodeDidNotAsk,
        "x",
    ));
    let turn = |wf: &str| json!({"workflow_id": wf, "role": "coder", "input": "go"});
    let first = app.call("provider.turn.run", turn("wf-1")).await;
    assert!(first.map_or(true, |r| r["status"] != "completed"));

    let mut other = Client::connect_and_hello(daemon.endpoint(), "other")
        .await
        .unwrap();
    let check = |person: bool| json!({"instance_id": "work", "person": person});
    let refused = other.call("provider.quota.probe", check(true)).await;
    let refused = format!("{:?}", refused.unwrap_err());
    assert!(refused.contains("only Tamma Desktop can"), "{refused}");
    // Its quiet check stays open, and changes nothing.
    other
        .call("provider.quota.probe", check(false))
        .await
        .unwrap();
    let set_aside = app.call("provider.turn.run", turn("wf-2")).await;
    assert!(set_aside.map_or(true, |r| r["status"] != "completed"));
    assert_eq!(account.requests().len(), 1, "still set aside");

    app.call("provider.quota.probe", check(true)).await.unwrap();
    let r = app.call("provider.turn.run", turn("wf-3")).await.unwrap();
    assert_eq!(r["selected"]["instance_id"], "work", "{r}");
    assert_eq!(r["status"], "completed", "{r}");
}
