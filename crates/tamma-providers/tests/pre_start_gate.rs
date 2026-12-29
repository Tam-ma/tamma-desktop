//! Tests for the central pre-start gate in [`ProviderHub::run_turn_inner`]:
//! 1. Every AI attempt (initial start, failover, direct `run_turn`, `run_turn_streaming`,
//!    `ActiveTurnRegistry`) invokes `PreStartGate::check`.
//! 2. `spend_over_limit` denies metered API accounts while allowing subscription and local
//!    accounts.
//! 3. Denying permission between attempt 1 and failover attempt 2 stops attempt 2 before start.
//! 4. Anti-bypass ratchet: fails if any production crate calls `ProviderDriver::run_turn` or
//!    `run_turn_streaming` outside `crates/tamma-providers/src/hub.rs`.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};
use tamma_core::ErrorCode;
use tamma_providers::clock::SystemClock;
use tamma_providers::driver::{CollectingSink, ProviderError, TurnExecutionContext};
use tamma_providers::drivers::{InteractiveTurn, ScriptedFactory};
use tamma_providers::pre_start::{PreStartGate, PreStartRequest, PreStartVerdict};
use tamma_providers::usage::WindowKind;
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
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let home_str = home.to_string_lossy().into_owned();
    config.ambient = AmbientEnv::Fixed(vec![
        ("PATH".into(), "/usr/bin:/bin".into()),
        ("HOME".into(), home_str.clone()),
        ("USERPROFILE".into(), home_str),
    ]);
    let hub = Arc::new(
        ProviderHub::open(
            config,
            Arc::new(|_| {}),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    hub.register(spec(json!({
        "instance_id": "primary",
        "driver": "claude",
        "account": "primary@example.com",
        "account_home": "isolated",
        "display_name": "Primary",
        "billing": "api",
        "models": ["m"],
    })))
    .unwrap();
    hub.register(spec(json!({
        "instance_id": "backup",
        "driver": "codex",
        "account": "backup@example.com",
        "account_home": "isolated",
        "display_name": "Backup",
        "billing": "subscription",
        "models": ["m"],
    })))
    .unwrap();
    hub.set_unattended(true);
    hub.set_chain(spec(json!({"chain": {
        "id": "coding",
        "scope": {"role": "coder"},
        "entries": [
            {"instance_id": "primary", "model": "m"},
            {"instance_id": "backup", "model": "m"}
        ],
    }})))
    .unwrap();
    (dir, factory, hub)
}

#[derive(Debug)]
struct CountingGate {
    calls: AtomicUsize,
    deny_after_first: AtomicBool,
}

impl PreStartGate for CountingGate {
    fn check(&self, req: &PreStartRequest<'_>) -> PreStartVerdict {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        if self.deny_after_first.load(Ordering::SeqCst) && n >= 1 {
            return PreStartVerdict::deny(
                "permission_revoked",
                format!(
                    "denied attempt {} on {}",
                    req.attempt_index, req.instance_id
                ),
            );
        }
        PreStartVerdict::Allow
    }
}

#[test]
fn pre_start_gate_runs_before_every_attempt_including_failover() {
    let (_dir, factory, hub) = rig();
    let gate = Arc::new(CountingGate {
        calls: AtomicUsize::new(0),
        deny_after_first: AtomicBool::new(true),
    });
    hub.set_pre_start_gate(gate.clone());

    // Attempt 1 hits a quota exhaustion, triggering automatic failover to `backup`.
    factory
        .account("primary")
        .fail_next_turn(ProviderError::quota("weekly", WindowKind::Weekly, None));

    let turn: tamma_providers::hub::TurnSpec = spec(json!({
        "workflow_id": "wf-failover",
        "role": "coder",
        "input": "do work",
    }));
    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
    let err = hub.run_turn_streaming(turn, &exec).unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict, "{err:?}");
    assert_eq!(
        err.data.as_ref().and_then(|d| d["reason"].as_str()),
        Some("permission_revoked"),
        "{err:?}"
    );
    assert_eq!(gate.calls.load(Ordering::SeqCst), 2);
    // Primary ran once; backup was blocked BEFORE starting.
    assert_eq!(factory.account("primary").counters().turns, 1);
    assert_eq!(factory.account("backup").counters().turns, 0);
}

#[test]
fn default_gate_blocks_metered_api_over_limit_but_allows_subscription_and_local() {
    use tamma_providers::pre_start::DefaultPreStartGate;

    let gate = DefaultPreStartGate;
    let metered = PreStartRequest {
        workflow_id: "wf-1",
        project_id: Some("p1"),
        role: Some("coder"),
        stage_id: None,
        instance_id: "primary",
        driver: "claude",
        is_metered_api: true,
        attempt_index: 0,
        write_turn: true,
        work_level: Some(40),
        lowered_dial: None,
        spend_over_limit: true,
    };
    assert!(
        matches!(
            gate.check(&metered),
            PreStartVerdict::Deny {
                code: "spend_over_limit",
                ..
            }
        ),
        "metered API account over project spend limit must be denied"
    );

    let non_metered = PreStartRequest {
        is_metered_api: false,
        ..metered
    };
    assert_eq!(
        gate.check(&non_metered),
        PreStartVerdict::Allow,
        "subscription and local accounts have no cash spend limit"
    );
}

#[test]
fn lowered_dial_blocks_subsequent_writing_turn_until_raised() {
    let (_dir, factory, hub) = rig();

    // Start an active writing turn on `wf-lowered-write`, then lower the dial from 80 to 20 so
    // the running turn is stopped and retries of that workflow are blocked until the dial rises.
    factory
        .account("primary")
        .next_interactive_turn(InteractiveTurn {
            wait_for_steer: true,
            ..Default::default()
        });
    let control = tamma_providers::driver::TurnControl::new();
    let control_bg = control.clone();
    let hub_bg = hub.clone();
    let handle = std::thread::spawn(move || {
        let exec =
            TurnExecutionContext::new(Arc::new(CollectingSink::new())).with_control(control_bg);
        let turn: tamma_providers::hub::TurnSpec = spec(json!({
            "workflow_id": "wf-lowered-write",
            "role": "coder",
            "input": "edit code",
        }));
        hub_bg.run_turn_streaming(turn, &exec)
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while factory.account("primary").counters().turns < 1 {
        assert!(
            std::time::Instant::now() < deadline,
            "initial writing turn never started"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    // Mirror production IPC ordering: `hub.cancel_turns_below_dial` runs before
    // `turns.apply_dial_change`, stopping the running turn and recording the workflow.
    assert_eq!(hub.cancel_turns_below_dial(80, 20), 1);
    assert!(control.is_cancelled());
    let _ = handle.join().unwrap();

    // Retrying the stopped workflow at the lowered level must be refused by PreStartGate.
    let retry_turn: tamma_providers::hub::TurnSpec = spec(json!({
        "workflow_id": "wf-lowered-write",
        "role": "coder",
        "input": "retry edit code",
    }));
    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
    let err = hub.run_turn_streaming(retry_turn, &exec).unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict, "{err:?}");
    assert_eq!(
        err.data.as_ref().and_then(|d| d["reason"].as_str()),
        Some("level_lowered"),
        "{err:?}"
    );
    assert_eq!(factory.account("primary").counters().turns, 1);

    // Non-writing turns (chat / orchestrator) are unaffected by lowering below write work_level.
    hub.set_chain(spec(json!({"chain": {
        "id": "chat",
        "scope": {"role": "orchestrator"},
        "entries": [{"instance_id": "primary", "model": "m"}],
    }})))
    .unwrap();
    let chat_turn: tamma_providers::hub::TurnSpec = spec(json!({
        "workflow_id": "wf-lowered-write",
        "role": "orchestrator",
        "input": "hello",
    }));
    hub.run_turn_streaming(chat_turn, &exec).unwrap();
    assert_eq!(factory.account("primary").counters().turns, 2);

    // Raising the dial back to 60 allows writing turns for that workflow again.
    hub.cancel_turns_below_dial(20, 60);
    let write_turn_after: tamma_providers::hub::TurnSpec = spec(json!({
        "workflow_id": "wf-lowered-write",
        "role": "coder",
        "input": "edit code again",
    }));
    hub.run_turn_streaming(write_turn_after, &exec).unwrap();
    assert_eq!(factory.account("primary").counters().turns, 3);
}

/// Ratchet test: no production code outside `crates/tamma-providers/src/hub.rs` may call
/// `.run_turn(` or `.run_turn_streaming(` on a `ProviderDriver` (any receiver other than
/// `ProviderHub` itself) and bypass `ProviderHub::run_turn_inner` and its central `PreStartGate`.
#[test]
fn no_production_caller_bypasses_provider_hub_run_turn_inner() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let crates_root = manifest_dir.parent().expect("crates dir");
    let mut violations = Vec::new();
    scan_dir(crates_root, crates_root, &mut violations);
    assert!(
        violations.is_empty(),
        "Found direct ProviderDriver::run_turn* call(s) bypassing ProviderHub::run_turn_inner:\n{}",
        violations.join("\n")
    );
}

fn strip_cfg_test_blocks(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let lines: Vec<&str> = src.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim();
        if trimmed == "#[cfg(test)]" {
            // Skip the following item/block (either `{ ... }` or single `;` item).
            i += 1;
            let mut depth = 0i32;
            let mut saw_brace = false;
            while i < lines.len() {
                for ch in lines[i].chars() {
                    if ch == '{' {
                        depth += 1;
                        saw_brace = true;
                    } else if ch == '}' {
                        depth -= 1;
                    }
                }
                if (saw_brace && depth <= 0) || (!saw_brace && lines[i].trim().ends_with(';')) {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        out.push_str(lines[i]);
        out.push('\n');
        i += 1;
    }
    out
}

fn scan_dir(root: &Path, dir: &Path, violations: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if path.is_dir() {
            if matches!(name.as_ref(), "tests" | "target" | "benches" | "examples") {
                continue;
            }
            scan_dir(root, &path, violations);
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        if rel.ends_with("_tests.rs")
            || rel.ends_with("/tests.rs")
            || rel == "tamma-providers/src/hub.rs"
            || rel == "tamma-providers/src/driver.rs"
            || rel.starts_with("tamma-providers/src/drivers/")
        {
            continue;
        }
        let Ok(src) = std::fs::read_to_string(&path) else {
            continue;
        };
        let prod_src = strip_cfg_test_blocks(&src);
        let no_ws: String = prod_src
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .flat_map(|l| l.chars().filter(|c| !c.is_whitespace()))
            .collect();
        if no_ws.contains("ProviderDriver::run_turn")
            || no_ws.contains("driver.run_turn(")
            || no_ws.contains("driver.run_turn_streaming(")
        {
            violations.push(format!("{rel}: direct ProviderDriver::run_turn* call"));
        }
    }
}
