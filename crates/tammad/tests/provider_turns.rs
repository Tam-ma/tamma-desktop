//! Wave 13D end-to-end daemon tests: streaming `provider.turn.*` RPCs (start → events →
//! approval → steer → completed, cancel, fail-closed approval timeout), guided setup, official
//! login tracking and explicit model refresh — all against deterministic scripted drivers.
#![allow(clippy::disallowed_types)]
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use serde_json::{json, Value};
use tamma_core::ErrorCode;
use tamma_providers::driver::{ErrorKind, ProviderError, TokenUsage};
use tamma_providers::drivers::{InteractiveTurn, ScriptedFactory};
use tamma_providers::setup::{AuthState, AuthStatus, LoginOutcome, LoginProgress};
use tamma_providers::{AmbientEnv, HubConfig};
use tammad::{Client, RunningDaemon};

async fn start(home: &Home, factory: &Arc<ScriptedFactory>) -> RunningDaemon {
    start_with(home, factory, Vec::new()).await
}

async fn start_with(
    home: &Home,
    factory: &Arc<ScriptedFactory>,
    mcp: Vec<tamma_providers::driver::McpServerSpec>,
) -> RunningDaemon {
    let mut config = home.config();
    config.inject_tamma_mcp = false;
    config.providers = HubConfig {
        providers_dir: home.root.path().join("providers"),
        factory: factory.clone(),
        clock: Arc::new(tamma_providers::clock::SystemClock),
        ambient: AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]),
        default_mcp_servers: mcp,
        secrets: None,
        env_secrets: std::sync::Arc::new(tamma_providers::env_secrets::NoKeychain),
        sign_in_keychain: std::sync::Arc::new(tamma_providers::sign_ins::NoKeychainItems),
    };
    tammad::start(config).await.unwrap()
}

fn code(err: &tammad::ClientError) -> Option<ErrorCode> {
    err.rpc().and_then(|e| e.kind())
}

async fn register_claude(c: &mut Client, id: &str) {
    c.call(
        "provider.account.register",
        json!({"instance_id": id, "driver": "claude", "account": id, "models": ["claude-opus-5-5"]}),
    )
    .await
    .unwrap();
    c.call(
        "provider.routing.chain.set",
        json!({"chain": {"id": format!("{id}-chain"), "scope": {"project": id, "role": "orchestrator"},
               "entries": [{"instance_id": id, "model": "claude-opus-5-5"}]}}),
    )
    .await
    .unwrap();
}

/// Long-polls `provider.turn.events` until `pred` matches an event (returns every event seen).
async fn events_until(
    c: &mut Client,
    turn_id: &str,
    after: &mut u64,
    pred: impl Fn(&Value) -> bool,
) -> (Vec<Value>, Value) {
    let mut seen = Vec::new();
    for _ in 0..50 {
        let page = c
            .call(
                "provider.turn.events",
                json!({"turn_id": turn_id, "after_seq": *after, "wait_ms": 2000}),
            )
            .await
            .unwrap();
        *after = page["next_after_seq"].as_u64().unwrap();
        let events: Vec<Value> = page["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["event"].clone())
            .collect();
        let hit = events.iter().any(&pred);
        seen.extend(events);
        if hit {
            return (seen, page);
        }
    }
    panic!("the expected event never arrived; saw {seen:?}");
}

fn types(events: &[Value]) -> Vec<String> {
    events
        .iter()
        .map(|e| e["type"].as_str().unwrap_or_default().to_owned())
        .collect()
}

#[tokio::test]
async fn streaming_turn_with_approval_and_steering_completes() {
    let home = Home::new();
    let factory = ScriptedFactory::new();
    let spec =
        tamma_providers::driver::McpServerSpec::new("tamma", "/opt/tamma/bin/tamma").arg("mcp");
    let daemon = start_with(&home, &factory, vec![spec]).await;
    let mut c = client(&daemon).await;
    register_claude(&mut c, "work").await;
    factory
        .account("work")
        .next_interactive_turn(InteractiveTurn {
            text_before: "planning".into(),
            approval_tool: Some("Bash".into()),
            wait_for_steer: true,
            text_after: " done".into(),
            ..Default::default()
        });

    let started = c
        .call(
            "provider.turn.start",
            json!({"workflow_id": "wf-live", "project_id": "work", "input": "build it"}),
        )
        .await
        .unwrap();
    assert_eq!(started["status"], "running");
    let turn_id = started["turn_id"].as_str().unwrap().to_owned();

    // Live notifications reach the starting connection.
    let n = c.next_notification(WAIT).await.unwrap();
    assert_eq!(n.method, "provider.turn.event");
    assert_eq!(n.params["turn_id"], turn_id.as_str());

    // A second connection follows the same turn through the cursor-paged buffer.
    let mut follower = client(&daemon).await;
    let mut after = 0;
    let (seen, page) = events_until(&mut follower, &turn_id, &mut after, |e| {
        e["type"] == "approval_requested"
    })
    .await;
    assert!(types(&seen).starts_with(&["turn_started".to_owned()]));
    let pending = page["pending_approvals"].as_array().unwrap();
    assert_eq!(pending.len(), 1, "{page}");
    let request_id = pending[0]["request"]["request_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(pending[0]["request"]["tool_name"], "Bash");

    // A second turn for the same workflow is refused while this one runs.
    let err = c
        .call(
            "provider.turn.start",
            json!({"workflow_id": "wf-live", "project_id": "work", "input": "again"}),
        )
        .await
        .unwrap_err();
    assert_eq!(code(&err), Some(ErrorCode::Conflict));

    let r = follower
        .call(
            "provider.turn.approval.respond",
            json!({"turn_id": turn_id, "request_id": request_id, "decision": "allow_once"}),
        )
        .await
        .unwrap();
    assert_eq!(r["decision"]["decision"], "allow_once", "{r}");
    // Answering twice is refused (the request is no longer pending).
    let err = follower
        .call(
            "provider.turn.approval.respond",
            json!({"turn_id": turn_id, "request_id": request_id, "decision": "deny"}),
        )
        .await
        .unwrap_err();
    assert_eq!(code(&err), Some(ErrorCode::NotFound));

    let (seen, _) = events_until(&mut follower, &turn_id, &mut after, |e| {
        e["type"] == "tool_call_completed"
    })
    .await;
    assert!(types(&seen).contains(&"approval_resolved".to_owned()));
    follower
        .call(
            "provider.turn.steer",
            json!({"turn_id": turn_id, "input": "use the fast path"}),
        )
        .await
        .unwrap();
    let (seen, page) = events_until(&mut follower, &turn_id, &mut after, |e| {
        e["type"] == "turn_finished"
    })
    .await;
    let t = types(&seen);
    assert!(t.contains(&"turn_completed".to_owned()), "{t:?}");
    assert_eq!(page["status"], "completed");
    assert_eq!(page["result"]["status"], "completed");
    assert!(page["result"]["output"]
        .as_str()
        .unwrap()
        .contains("steered: use the fast path"));

    let shim = factory.account("work");
    assert!(shim.decisions()[0].is_allow());
    assert_eq!(shim.steers(), vec!["use the fast path"]);
    // The daemon's default MCP servers reach the driver context.
    assert_eq!(shim.mcp_seen(), vec![vec!["tamma".to_owned()]]);

    // Steering a finished turn is a conflict; the turn stays listed.
    let err = follower
        .call(
            "provider.turn.steer",
            json!({"turn_id": turn_id, "input": "late"}),
        )
        .await
        .unwrap_err();
    assert_eq!(code(&err), Some(ErrorCode::Conflict));
    let list = follower
        .call("provider.turn.list", json!({}))
        .await
        .unwrap();
    assert_eq!(list["turns"][0]["status"], "completed");

    // Lifecycle (not deltas) is recorded under the non-projected PROVIDER_RUN type.
    let replay = c
        .call("events.replay", json!({"after_seq": "0", "limit": 512}))
        .await
        .unwrap();
    let streamed: Vec<&Value> = replay["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["type"] == "PROVIDER_RUN.TURN.STREAMED")
        .collect();
    assert!(!streamed.is_empty());
    // Deltas, and every chunk with its own durable record, stay in the live buffer only (the
    // follower above still saw `tool_call_completed`): the tool call is ACT.TOOL.*, the
    // session's start ACT.SESSION.STARTED.
    for kind in tamma_providers::turns::LIVE_ONLY {
        assert!(
            streamed
                .iter()
                .all(|e| e["payload"]["event"]["type"] != kind),
            "{kind} was stored"
        );
    }
    let recorded = |ty: &str| {
        replay["events"].as_array().unwrap().iter().any(|e| {
            // A slimmed act event leaves out a `workflowId` its thread tag already names.
            let thread = e["tags"]
                .as_array()
                .and_then(|tags| {
                    tags.iter()
                        .find(|t| t["key"] == tamma_core::act_events::TAG_THREAD)
                })
                .and_then(|t| t["value"].as_str());
            e["type"] == ty
                && tamma_core::act_events::envelope(ty, &e["payload"], thread).workflow_id
                    == Some("wf-live")
        })
    };
    for ty in [
        "ACT.TOOL.STARTED",
        "ACT.TOOL.COMPLETED",
        "ACT.SESSION.STARTED",
    ] {
        assert!(recorded(ty), "{ty}");
    }

    // `provider.turn.run` is unchanged.
    let r = c
        .call(
            "provider.turn.run",
            json!({"workflow_id": "wf-blocking", "project_id": "work", "input": "hello"}),
        )
        .await
        .unwrap();
    assert_eq!(r["status"], "completed", "{r}");
    daemon.shutdown().await;
}

/// Runs one scripted turn to its end (it reports a session start, a rate limit on the
/// `session` window at 25% and its usage) and returns the store's events.
async fn finished_turn(daemon: &RunningDaemon, factory: &Arc<ScriptedFactory>) -> Vec<Value> {
    let mut c = client(daemon).await;
    register_claude(&mut c, "work").await;
    factory
        .account("work")
        .next_interactive_turn(InteractiveTurn {
            text_after: "done".into(),
            ..Default::default()
        });
    let started = c
        .call(
            "provider.turn.start",
            json!({"workflow_id": "wf-read", "run_id": "wf-read", "project_id": "work", "input": "go"}),
        )
        .await
        .unwrap();
    let turn_id = started["turn_id"].as_str().unwrap().to_owned();
    let mut after = 0;
    events_until(&mut c, &turn_id, &mut after, |e| {
        e["type"] == "turn_finished"
    })
    .await;
    let replay = c
        .call("events.replay", json!({"after_seq": "0", "limit": 512}))
        .await
        .unwrap();
    let events = replay["events"].as_array().unwrap().clone();
    let stored_kinds: Vec<&Value> = events
        .iter()
        .filter(|e| e["type"] == "PROVIDER_RUN.TURN.STREAMED")
        .map(|e| &e["payload"]["event"]["type"])
        .collect();
    for kind in ["session_started", "usage_updated"] {
        assert!(!stored_kinds.contains(&&json!(kind)), "{kind} was stored");
    }
    // Every status a turn reports is kept, in order: the account's limits keep only a window's
    // latest reading.
    assert!(stored_kinds.contains(&&json!("rate_limit_observed")));
    events
}

/// The desktop usage display (`provider.usage.totals`) reads a turn's tokens from its
/// COST.TURN.RECORDED, not from the streamed usage chunk, which is no longer stored.
#[tokio::test]
async fn the_usage_display_reads_a_turns_tokens_from_its_cost_record() {
    let home = Home::new();
    let factory = ScriptedFactory::new();
    let daemon = start(&home, &factory).await;
    let events = finished_turn(&daemon, &factory).await;
    assert!(events.iter().any(|e| e["type"] == "COST.TURN.RECORDED"));
    let mut c = client(&daemon).await;
    let totals = c
        .call("provider.usage.totals", json!({"run_id": "wf-read"}))
        .await
        .unwrap();
    assert_eq!(totals["total"]["turns"], 1, "{totals}");
    assert!(
        totals["total"]["tokens"]["output"].as_u64().unwrap() > 0,
        "{totals}"
    );
    daemon.shutdown().await;
}

/// The quota view (`provider.quota.snapshot`, behind the desktop's limits UI) reads a turn's
/// rate-limit report from the account's limits, filled by the driver's tap before the report
/// reaches the turn registry, not from the streamed chunk, which is no longer stored.
#[tokio::test]
async fn the_quota_view_reads_a_turns_rate_limit_from_the_account() {
    let home = Home::new();
    let factory = ScriptedFactory::new();
    let daemon = start(&home, &factory).await;
    finished_turn(&daemon, &factory).await;
    let mut c = client(&daemon).await;
    let snapshot = c
        .call("provider.quota.snapshot", json!({"instance_id": "work"}))
        .await
        .unwrap();
    let windows = snapshot["accounts"][0]["windows"].as_array().unwrap();
    assert!(
        windows
            .iter()
            .any(|w| w["id"] == "session" && w["used_percent"] == 25.0),
        "{snapshot}"
    );
    daemon.shutdown().await;
}

/// A turn that ends without finishing, after its tool streamed usage as running totals (as
/// Codex's `thread/tokenUsage/updated` does): failed, or cancelled while it waits. Returns the
/// run's usage totals.
async fn unfinished_turn_totals(cancel: bool) -> Value {
    let home = Home::new();
    let factory = ScriptedFactory::new();
    let daemon = start(&home, &factory).await;
    let mut c = client(&daemon).await;
    register_claude(&mut c, "work").await;
    let so_far = |input, output| TokenUsage {
        input_tokens: input,
        output_tokens: output,
        ..TokenUsage::default()
    };
    factory
        .account("work")
        .next_interactive_turn(InteractiveTurn {
            usage_so_far: vec![so_far(5, 1), so_far(9, 3)],
            wait_for_steer: cancel,
            fail: (!cancel).then_some(ErrorKind::Unknown),
            ..Default::default()
        });
    let started = c
        .call(
            "provider.turn.start",
            json!({"workflow_id": "wf-spent", "run_id": "wf-spent", "project_id": "work", "input": "go"}),
        )
        .await
        .unwrap();
    let turn_id = started["turn_id"].as_str().unwrap().to_owned();
    let mut after = 0;
    if cancel {
        events_until(&mut c, &turn_id, &mut after, |e| {
            e["type"] == "usage_updated"
        })
        .await;
        c.call("provider.turn.cancel", json!({"turn_id": turn_id}))
            .await
            .unwrap();
    }
    let (_, page) = events_until(&mut c, &turn_id, &mut after, |e| {
        e["type"] == "turn_finished"
    })
    .await;
    let want = if cancel { "cancelled" } else { "failed" };
    assert_eq!(page["status"], want, "{page}");
    let totals = c
        .call("provider.usage.totals", json!({"run_id": "wf-spent"}))
        .await
        .unwrap();
    daemon.shutdown().await;
    totals
}

/// A failed turn's spent tokens are recorded (its last running total, not the totals summed),
/// so the usage display counts them.
#[tokio::test]
async fn a_failed_turn_records_the_tokens_it_spent() {
    let totals = unfinished_turn_totals(false).await;
    assert_eq!(totals["total"]["turns"], 1, "{totals}");
    assert_eq!(totals["total"]["tokens"]["input"], 9, "{totals}");
    assert_eq!(totals["total"]["tokens"]["output"], 3, "{totals}");
}

/// A cancelled turn's spent tokens are recorded too.
#[tokio::test]
async fn a_cancelled_turn_records_the_tokens_it_spent() {
    let totals = unfinished_turn_totals(true).await;
    assert_eq!(totals["total"]["turns"], 1, "{totals}");
    assert_eq!(totals["total"]["tokens"]["input"], 9, "{totals}");
    assert_eq!(totals["total"]["tokens"]["output"], 3, "{totals}");
}

#[tokio::test]
async fn cancel_and_approval_timeout_fail_closed() {
    let home = Home::new();
    let factory = ScriptedFactory::new();
    let daemon = start(&home, &factory).await;
    let mut c = client(&daemon).await;
    register_claude(&mut c, "work").await;
    let shim = factory.account("work");

    // An unanswered approval denies after its bound and the turn continues.
    shim.next_interactive_turn(InteractiveTurn {
        text_before: "t".into(),
        approval_tool: Some("Write".into()),
        wait_for_steer: false,
        text_after: "".into(),
        ..Default::default()
    });
    let started = c
        .call(
            "provider.turn.start",
            json!({"workflow_id": "wf-timeout", "project_id": "work", "input": "x",
                   "approval_timeout_ms": 1000}),
        )
        .await
        .unwrap();
    let turn_id = started["turn_id"].as_str().unwrap().to_owned();
    let mut after = 0;
    let (seen, page) = events_until(&mut c, &turn_id, &mut after, |e| {
        e["type"] == "turn_finished"
    })
    .await;
    let resolved = seen
        .iter()
        .find(|e| e["type"] == "approval_resolved")
        .expect("the approval resolved");
    assert_eq!(resolved["cause"], "timeout");
    assert_eq!(resolved["decision"]["decision"], "deny");
    assert!(!shim.decisions()[0].is_allow());
    assert!(page["pending_approvals"].as_array().unwrap().is_empty());

    // Cancelling a turn parked on an approval denies it and ends the turn as cancelled.
    shim.next_interactive_turn(InteractiveTurn {
        text_before: "t".into(),
        approval_tool: Some("Bash".into()),
        wait_for_steer: true,
        text_after: "".into(),
        ..Default::default()
    });
    let started = c
        .call(
            "provider.turn.start",
            json!({"workflow_id": "wf-cancel", "project_id": "work", "input": "x"}),
        )
        .await
        .unwrap();
    let turn_id = started["turn_id"].as_str().unwrap().to_owned();
    let mut after = 0;
    events_until(&mut c, &turn_id, &mut after, |e| {
        e["type"] == "approval_requested"
    })
    .await;
    let r = c
        .call("provider.turn.cancel", json!({"turn_id": turn_id}))
        .await
        .unwrap();
    assert_eq!(r["cancelled"], true);
    let (_, page) = events_until(&mut c, &turn_id, &mut after, |e| {
        e["type"] == "turn_finished"
    })
    .await;
    assert_eq!(page["status"], "cancelled", "{page}");
    assert!(!shim.decisions()[1].is_allow());

    // Unknown turns / params are rejected.
    let err = c
        .call("provider.turn.cancel", json!({"turn_id": "nope"}))
        .await
        .unwrap_err();
    assert_eq!(code(&err), Some(ErrorCode::NotFound));
    let err = c
        .call(
            "provider.turn.approval.respond",
            json!({"turn_id": turn_id, "request_id": "r", "decision": "always"}),
        )
        .await
        .unwrap_err();
    assert_eq!(code(&err), Some(ErrorCode::InvalidParams));
    daemon.shutdown().await;
}

#[tokio::test]
async fn setup_check_login_and_models_refresh() {
    let home = Home::new();
    let factory = ScriptedFactory::new();
    let daemon = start(&home, &factory).await;
    let mut c = client(&daemon).await;
    register_claude(&mut c, "work").await;
    let shim = factory.account("work");

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let list = c.call("provider.account.list", json!({})).await.unwrap();
            if list["accounts"][0]["discovered_at_ms"].is_number() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(shim.counters().discoveries, 1);
    // Signed out: the setup check reports a sign-in step and never starts a login itself.
    shim.set_auth(AuthStatus::new(AuthState::Required, "not signed in"));
    let report = c
        .call(
            "provider.account.setup.check",
            json!({"instance_id": "work"}),
        )
        .await
        .unwrap();
    assert_eq!(report["auth"]["state"], "required", "{report}");
    assert_eq!(report["ready"], false);
    assert!(report["pending_login"].is_null());
    assert_eq!(shim.counters().logins, 0);

    // Drive the instance into AuthRequired through a quiet probe.
    shim.set_probe(Err(ProviderError::new(
        ErrorKind::AuthExpired,
        "signed out",
    )));
    c.call("provider.quota.probe", json!({"instance_id": "work"}))
        .await
        .unwrap();
    let st = c
        .call("provider.account.status", json!({"instance_id": "work"}))
        .await
        .unwrap();
    assert_eq!(st["account"]["state"], "auth_required", "{st}");

    shim.script_login(
        LoginProgress {
            verification_uri: Some("https://example.com/device".into()),
            user_code: Some("ABCD-EFGH".into()),
            message: None,
            awaiting_code: None,
        },
        Ok(LoginOutcome {
            verified: true,
            detail: "signed in".into(),
            models: Vec::new(),
        }),
    );
    shim.set_models(Ok(vec!["after-login".into()]));
    let started = c
        .call(
            "provider.account.login.start",
            json!({"instance_id": "work"}),
        )
        .await
        .unwrap();
    assert_eq!(started["started"], true);
    let login_id = started["login"]["login_id"].as_str().unwrap().to_owned();
    // Starting again while pending returns the same session.
    let again = c
        .call(
            "provider.account.login.start",
            json!({"instance_id": "work"}),
        )
        .await
        .unwrap();
    assert_eq!(again["started"], false);
    assert_eq!(again["login"]["login_id"], login_id.as_str());

    let mut status = Value::Null;
    for _ in 0..100 {
        status = c
            .call(
                "provider.account.login.status",
                json!({"login_id": login_id}),
            )
            .await
            .unwrap();
        if status["login"]["user_code"] == "ABCD-EFGH" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(status["login"]["status"], "pending", "{status}");
    assert_eq!(
        status["login"]["verification_uri"],
        "https://example.com/device"
    );
    assert_eq!(status["instance_state"], "auth_required");

    shim.release_login();
    for _ in 0..200 {
        status = c
            .call(
                "provider.account.login.status",
                json!({"instance_id": "work"}),
            )
            .await
            .unwrap();
        if status["login"]["status"] != "pending" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(status["login"]["status"], "completed", "{status}");
    assert_eq!(status["login"]["verified"], true);
    assert_eq!(status["instance_state"], "active");
    assert_eq!(shim.counters().logins, 1);
    assert_eq!(shim.counters().discoveries, 2);
    let list = c.call("provider.account.list", json!({})).await.unwrap();
    assert_eq!(list["accounts"][0]["models"][0], "after-login");

    // Explicit model refresh persists the catalog and bumps the config generation.
    shim.set_models(Ok(vec![
        "claude-opus-5-5".into(),
        "claude-sonnet-5-5".into(),
    ]));
    let r = c
        .call(
            "provider.account.models.refresh",
            json!({"instance_id": "work"}),
        )
        .await
        .unwrap();
    assert_eq!(r["changed"], true, "{r}");
    assert_eq!(r["models"], json!(["claude-opus-5-5", "claude-sonnet-5-5"]));
    let r2 = c
        .call(
            "provider.account.models.refresh",
            json!({"instance_id": "work"}),
        )
        .await
        .unwrap();
    assert_eq!(r2["changed"], false);
    c.call("provider.account.update", json!({"instance_id": "work", "models": ["claude-opus-5-5", "claude-sonnet-5-5", "custom-model"]})).await.unwrap();
    let refreshed = c
        .call(
            "provider.account.models.refresh",
            json!({"instance_id":"work"}),
        )
        .await
        .unwrap();
    assert_eq!(refreshed["models"][2], "custom-model");
    shim.set_models(Err(ProviderError::unsupported("no catalog")));
    let fallback = c
        .call(
            "provider.account.models.refresh",
            json!({"instance_id": "work"}),
        )
        .await
        .unwrap();
    assert!(fallback["models"]
        .as_array()
        .unwrap()
        .contains(&json!("haiku")));

    let replay = c
        .call("events.replay", json!({"after_seq": "0", "limit": 512}))
        .await
        .unwrap();
    let kinds: Vec<&str> = replay["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["type"].as_str())
        .collect();
    assert!(kinds.contains(&"PROVIDER.ACCOUNT.LOGIN_COMPLETED"));
    assert!(kinds.contains(&"PROVIDER.ACCOUNT.MODELS_REFRESHED"));
    // No device code or verification URL is persisted to the event store.
    assert!(!replay.to_string().contains("ABCD-EFGH"));

    // A failed login leaves AuthRequired untouched.
    shim.set_probe(Err(ProviderError::new(
        ErrorKind::AuthExpired,
        "signed out",
    )));
    c.call("provider.quota.probe", json!({"instance_id": "work"}))
        .await
        .unwrap();
    shim.script_login(
        LoginProgress::default(),
        Err(ProviderError::new(ErrorKind::AuthExpired, "denied")),
    );
    shim.release_login();
    let started = c
        .call(
            "provider.account.login.start",
            json!({"instance_id": "work"}),
        )
        .await
        .unwrap();
    let login_id = started["login"]["login_id"].as_str().unwrap().to_owned();
    for _ in 0..200 {
        status = c
            .call(
                "provider.account.login.status",
                json!({"login_id": login_id}),
            )
            .await
            .unwrap();
        if status["login"]["status"] != "pending" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(status["login"]["status"], "failed", "{status}");
    assert_eq!(status["instance_state"], "auth_required");
    daemon.shutdown().await;
}

#[tokio::test]
async fn plan_review_prefers_another_account_and_never_blocks_with_one() {
    use tamma_workflows::documents::{examples::valid_example, DocumentTypeKey as K};

    for with_codex in [false, true] {
        let home = Home::new();
        let factory = ScriptedFactory::new();
        let daemon = start(&home, &factory).await;
        let mut client = client(&daemon).await;
        client
            .call(
                "provider.account.register",
                json!({"instance_id":"a","driver":"claude","models":["sonnet"]}),
            )
            .await
            .unwrap();
        if with_codex {
            client
                .call(
                    "provider.account.register",
                    json!({"instance_id":"b","driver":"codex","models":["gpt-test"]}),
                )
                .await
                .unwrap();
            factory
                .account("b")
                .fail_next_turn(ProviderError::unsupported(
                    "Review fixture stopped after dispatch",
                ));
        }
        for kind in [K::Findings, K::AmbiguityAssessment, K::Plan] {
            factory.account("a").next_turn(
                serde_json::from_value(json!({"output":valid_example(kind).to_string()})).unwrap(),
            );
        }
        if with_codex {
            // The reviewer that takes over approves the plan the review names.
            factory.account("a").next_turn_from(|req| {
                let subject = req
                    .input
                    .lines()
                    .find_map(|l| l.strip_prefix("Review subject: "))
                    .expect("the review names its subject");
                let (kind, rest) = subject.split_once(':').unwrap();
                let (id, revision) = rest.rsplit_once('@').unwrap();
                let answer = json!({"verdict":"approve","issues":[],"summary":"Plan checked.",
                    "subject":{"kind":kind,"id":id,"revision":revision}});
                serde_json::from_value(json!({"output":answer.to_string()})).unwrap()
            });
        }
        if !with_codex {
            for _ in 0..2 {
                factory
                    .account("a")
                    .fail_next_turn(ProviderError::unsupported(
                        "Review fixture stopped after dispatch",
                    ));
            }
        }
        client
            .call("governance.dial.set", json!({"value":100}))
            .await
            .unwrap();
        let start = json!({"definition_id":"adl.plan","issue_id":"issue","project_id":"project"});
        // Nothing starts before the person ranks accounts for every kind of work.
        let refused = client
            .call("workflow.start", start.clone())
            .await
            .unwrap_err();
        let tammad::ClientError::Rpc(refused) = refused else {
            panic!("{refused:?}")
        };
        let data = refused.data.unwrap();
        assert_eq!(data["code"], "ROLES.NEEDS_RANKING", "{data}");
        assert_eq!(data["project_id"], "project", "{data}");
        assert!(factory.account("a").requests().is_empty());
        let ranked: &[(&str, &str)] = if with_codex {
            &[("a", "sonnet"), ("b", "gpt-test")]
        } else {
            &[("a", "sonnet")]
        };
        common::rank_every_role(&mut client, ranked).await;
        let run = client.call("workflow.start", start).await.unwrap();
        if !with_codex {
            // One signed-in account still reviews: never a question, never blocked. The
            // review runs on the same account in a fresh session that has none of the
            // author's conversation.
            let requests = factory.account("a").requests();
            // Another model of the same account is tried first; it cannot review
            // (unsupported), so the review falls back to a fresh session on the ranked model.
            assert_eq!(requests.len(), 5, "{run}");
            let (other_model, review) = (&requests[3], &requests[4]);
            assert!(other_model
                .input
                .contains("Role: reviewer / action: review"));
            assert_ne!(other_model.model, "sonnet");
            assert!(other_model.native_thread_id.is_none());
            assert!(review.input.contains("Role: reviewer / action: review"));
            assert_eq!(review.model, "sonnet");
            assert!(review.native_thread_id.is_none(), "fresh session");
            assert!(review.handoff.is_none(), "no handoff of the author's turns");
            let inbox = client
                .call(
                    "task.inbox",
                    json!({"workflow_id": run["workflow_id"], "state": "all"}),
                )
                .await
                .unwrap();
            assert!(
                inbox["tasks"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|t| t["kind"] != "reviewer"),
                "{inbox}"
            );
            daemon.shutdown().await;
            continue;
        }
        // The other provider reviews first. It cannot take the review, so the review gives way
        // to the next reviewer, another model of the author's account in a fresh session; the
        // run never stops on one failing reviewer.
        let reviewed = factory.account("b").requests();
        assert!(reviewed[0]
            .input
            .contains("Role: reviewer / action: review"));
        let authored = factory.account("a").requests();
        assert!(authored[2]
            .input
            .contains("Role: planner / action: plan-work"));
        let review = &authored[3];
        assert!(review.input.contains("Role: reviewer / action: review"));
        assert_ne!(
            review.model, "sonnet",
            "not the model the plan was written with"
        );
        assert!(review.native_thread_id.is_none(), "fresh session");
        assert!(review.handoff.is_none(), "no handoff of the author's turns");
        assert_ne!(run["status"], "failed", "{run}");
        // The review the next reviewer took completed: the plan was approved and the run ended.
        common::assert_run_ended(&mut client, &run["workflow_id"]).await;
        assert!(
            run["review_history"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["stage"] == "plan" && r["verdict"] == "approve"),
            "{run}"
        );
        // The failed reviewer is on record, handing the turn on rather than ending it.
        let replay = client
            .call("events.replay", json!({"after_seq":"0","limit":512}))
            .await
            .unwrap();
        let failed: Vec<&Value> = replay["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| {
                e["type"] == tamma_providers::events::TURN_FAILED
                    && e["payload"]["accountId"] == "b"
            })
            .collect();
        assert_eq!(failed.len(), 1, "{failed:?}");
        assert_eq!(failed[0]["payload"]["failover"], true, "{failed:?}");
        assert_eq!(
            failed[0]["payload"]["error"]["message"],
            "Review fixture stopped after dispatch"
        );
        daemon.shutdown().await;
    }
}

#[path = "provider_turns/approval_choices.rs"]
mod approval_choices;

#[path = "provider_turns/account_settings.rs"]
mod account_settings;
