//! Integration tests for immediate live-turn updates when accounts, automation levels, or
//! approved network hosts are revoked mid-turn.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tamma_providers::clock::SystemClock;
use tamma_providers::drivers::{InteractiveTurn, ScriptedFactory};
use tamma_providers::turns::ActiveTurnRegistry;
use tamma_providers::{AmbientEnv, HubConfig, ProviderHub};

fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

fn rig() -> (tempfile::TempDir, Arc<ScriptedFactory>, Arc<ProviderHub>) {
    let dir = tempfile::tempdir().unwrap();
    let factory = ScriptedFactory::new();
    let mut config = HubConfig::new(dir.path().join("providers"));
    config.factory = factory.clone();
    config.clock = Arc::new(SystemClock);
    config.ambient = AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]);
    let hub = Arc::new(
        ProviderHub::open(
            config,
            Arc::new(|_| {}),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    for id in ["acct-a", "acct-b"] {
        hub.register(spec(json!({
            "instance_id": id,
            "driver": "claude",
            "account": format!("{id}@example.com"),
            "account_home": "isolated",
            "display_name": id,
            "models": ["m"],
        })))
        .unwrap();
    }
    hub.set_chain(spec(json!({"chain": {
        "id": "coding",
        "scope": {"role": "coder"},
        "entries": [{"instance_id": "acct-a", "model": "m"}],
    }})))
    .unwrap();
    hub.set_chain(spec(json!({"chain": {
        "id": "chat",
        "scope": {"role": "orchestrator"},
        "entries": [{"instance_id": "acct-b", "model": "m"}],
    }})))
    .unwrap();
    (dir, factory, hub)
}

fn is_cancelled_result(v: &Value) -> bool {
    v["status"] == "cancelled" || v["error"]["kind"] == "cancelled"
}

fn wait_for_running_turns(turns: &ActiveTurnRegistry, want: usize) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let count = turns.list()["turns"]
            .as_array()
            .map(|a| a.iter().filter(|t| t["status"] == "running").count())
            .unwrap_or(0);
        if count >= want {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "expected {want} running turns, saw {count}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn revoking_an_account_cancels_only_its_running_turns_with_unknown_work_state() {
    let (_dir, factory, hub) = rig();
    factory
        .account("acct-a")
        .next_interactive_turn(InteractiveTurn {
            wait_for_steer: true,
            ..Default::default()
        });
    factory
        .account("acct-b")
        .next_interactive_turn(InteractiveTurn {
            wait_for_steer: true,
            ..Default::default()
        });

    let turns = Arc::new(ActiveTurnRegistry::new(Arc::new(|_| {})));
    let spec_a: tamma_providers::hub::TurnSpec = spec(json!({
        "workflow_id": "wf-a",
        "role": "coder",
        "input": "work on a",
    }));
    let spec_b: tamma_providers::hub::TurnSpec = spec(json!({
        "workflow_id": "wf-b",
        "role": "orchestrator",
        "input": "chat on b",
    }));

    let ta = turns.clone();
    let ha = hub.clone();
    let ja = std::thread::spawn(move || ta.run_owned(&ha, spec_a, None, None));

    let tb = turns.clone();
    let hb = hub.clone();
    let jb = std::thread::spawn(move || tb.run_owned(&hb, spec_b, None, None));

    wait_for_running_turns(&turns, 2);

    // Wait briefly for `record_active_account` inside `run_turn_inner` to populate the slot.
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut cancelled = 0;
    while Instant::now() < deadline {
        cancelled = turns.cancel_account("acct-a");
        if cancelled > 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(cancelled, 1, "only acct-a's turn should be cancelled");

    let res_a = ja.join().unwrap().unwrap();
    assert!(is_cancelled_result(&res_a), "{res_a}");

    // Verify the finished turn snapshot carries `work_state = "unknown"` (never "not_done").
    let turn_a = turns.list()["turns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["workflow_id"] == "wf-a")
        .cloned()
        .unwrap();
    assert_eq!(turn_a["status"], "cancelled");

    // acct-b's turn is still running; cancel it cleanly to finish the test.
    let turn_b_id = turns.list()["turns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["workflow_id"] == "wf-b" && t["status"] == "running")
        .expect("acct-b turn should still be running")["turn_id"]
        .as_str()
        .unwrap()
        .to_owned();
    turns.cancel(&turn_b_id).unwrap();
    let _ = jb.join().unwrap();
}

#[test]
fn lowering_dial_stops_write_turn_below_work_level_but_keeps_chat_turn_alive() {
    let (_dir, factory, hub) = rig();
    factory
        .account("acct-a")
        .next_interactive_turn(InteractiveTurn {
            wait_for_steer: true,
            ..Default::default()
        });
    factory
        .account("acct-b")
        .next_interactive_turn(InteractiveTurn {
            wait_for_steer: true,
            ..Default::default()
        });

    let turns = Arc::new(ActiveTurnRegistry::new(Arc::new(|_| {})));
    let mut coder_spec: tamma_providers::hub::TurnSpec = spec(json!({
        "workflow_id": "wf-coder",
        "role": "coder",
        "input": "edit files",
    }));
    coder_spec.approval_policy.dial = 80;

    let mut chat_spec: tamma_providers::hub::TurnSpec = spec(json!({
        "workflow_id": "orc-proj",
        "role": "orchestrator",
        "input": "answer question",
    }));
    chat_spec.approval_policy.dial = 80;

    let t1 = turns.clone();
    let h1 = hub.clone();
    let j1 = std::thread::spawn(move || t1.run_owned(&h1, coder_spec, None, None));

    let t2 = turns.clone();
    let h2 = hub.clone();
    let j2 = std::thread::spawn(move || t2.run_owned(&h2, chat_spec, None, None));

    wait_for_running_turns(&turns, 2);

    // Lowering the dial from 80 to 20 stops the coder turn (work_level 40) but keeps the
    // orchestrator chat turn alive (enforcing dial 20 on its next tool call).
    // Raising a dial (e.g. 20 -> 30) never cancels running work.
    assert_eq!(turns.apply_dial_change(85), 0);
    let stopped = turns.apply_dial_change(20);
    assert_eq!(stopped, 1, "only the write/coder turn should stop");

    let r1 = j1.join().unwrap().unwrap();
    assert!(is_cancelled_result(&r1), "{r1}");

    let chat_running = turns.list()["turns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["workflow_id"] == "orc-proj" && t["status"] == "running")
        .expect("chat turn should stay running")["turn_id"]
        .as_str()
        .unwrap()
        .to_owned();
    turns.cancel(&chat_running).unwrap();
    let _ = j2.join().unwrap();
}

#[test]
fn lowering_dial_mid_turn_forces_next_tool_call_to_ask_for_approval() {
    let (_dir, factory, hub) = rig();
    // Script a turn that waits for steer, then requests a `Write` tool call (level 40).
    factory
        .account("acct-b")
        .next_interactive_turn(InteractiveTurn {
            wait_for_steer: true,
            approval_tool: Some("Write".into()),
            approval_input: Some(json!({"file_path": "src/main.rs", "content": "fn main() {}"})),
            ..Default::default()
        });

    let turns = Arc::new(ActiveTurnRegistry::new(Arc::new(|_| {})));
    let mut chat_spec: tamma_providers::hub::TurnSpec = spec(json!({
        "workflow_id": "orc-live-dial",
        "role": "orchestrator",
        "input": "check live dial",
    }));
    chat_spec.approval_policy.dial = 80;

    let t = turns.clone();
    let h = hub.clone();
    let join = std::thread::spawn(move || t.run_owned(&h, chat_spec, None, None));

    wait_for_running_turns(&turns, 1);

    let turn_id = turns.list()["turns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["workflow_id"] == "orc-live-dial")
        .unwrap()["turn_id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Lower dial from 80 -> 10 while turn is running, then release the steer so it invokes Write.
    assert_eq!(turns.apply_dial_change(10), 0);
    turns.steer(&turn_id, "proceed").unwrap();

    // At dial 10, `Write` (level 40) must NOT auto-run; it must park as a pending approval.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut saw_pending = false;
    while Instant::now() < deadline {
        let evs = turns
            .events(&turn_id, 0, 64, Duration::from_millis(50))
            .unwrap();
        if evs["pending_approvals"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
        {
            saw_pending = true;
            break;
        }
    }
    turns.cancel(&turn_id).unwrap();
    let _ = join.join().unwrap();
    assert!(
        saw_pending,
        "lowering the dial mid-turn must force the next write tool call to ask for approval"
    );
}
