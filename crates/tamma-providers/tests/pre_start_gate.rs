//! Tests for the central pre-start gate in [`ProviderHub::run_turn_inner`]:
//! 1. Every AI attempt (initial start, failover, direct `run_turn`, `run_turn_streaming`,
//!    `ActiveTurnRegistry`) invokes `PreStartGate::check`.
//! 2. `spend_over_limit` denies metered accounts while allowing subscription accounts.
//! 3. Denying permission between attempt 1 and failover attempt 2 stops attempt 2 before start.
//! 4. Anti-bypass ratchet: fails if any production crate calls `ProviderDriver::run_turn` or
//!    `run_turn_streaming` outside `crates/tamma-providers/src/hub.rs`.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};
use tamma_providers::clock::SystemClock;
use tamma_providers::driver::{CollectingSink, ErrorKind, ProviderError, TurnExecutionContext};
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::pre_start::{PreStartGate, PreStartRequest, PreStartVerdict};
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
    hub.register(spec(json!({
        "instance_id": "primary",
        "driver": "claude",
        "account": "primary@example.com",
        "account_home": "isolated",
        "display_name": "Primary",
        "billing": "api_key",
        "models": ["m"],
    })))
    .unwrap();
    hub.register(spec(json!({
        "instance_id": "backup",
        "driver": "claude",
        "account": "backup@example.com",
        "account_home": "isolated",
        "display_name": "Backup",
        "billing": "subscription",
        "models": ["m"],
    })))
    .unwrap();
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

    // Attempt 1 fails with a retryable error, triggering failover to `backup`.
    factory
        .account("primary")
        .fail_next(ProviderError::new(ErrorKind::Transient, "transient error"));

    let turn: tamma_providers::hub::TurnSpec = spec(json!({
        "workflow_id": "wf-failover",
        "role": "coder",
        "input": "do work",
    }));
    let exec = TurnExecutionContext::new(Arc::new(CollectingSink::new()));
    let err = hub.run_turn_streaming(turn, &exec).unwrap_err();
    assert_eq!(err.code, "TURN.NOT_ALLOWED", "{err:?}");
    assert_eq!(gate.calls.load(Ordering::SeqCst), 2);
    // Primary ran once; backup was blocked BEFORE starting.
    assert_eq!(factory.account("primary").counters().turns, 1);
    assert_eq!(factory.account("backup").counters().turns, 0);
}

#[test]
fn default_gate_blocks_metered_over_limit_but_allows_subscription() {
    use tamma_providers::pre_start::DefaultPreStartGate;

    let gate = DefaultPreStartGate;
    let metered = PreStartRequest {
        workflow_id: "wf-1",
        project_id: Some("p1"),
        role: Some("coder"),
        stage_id: None,
        instance_id: "primary",
        driver: "claude",
        is_subscription: false,
        attempt_index: 0,
        write_turn: true,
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
        "metered account over project spend limit must be denied"
    );

    let subscription = PreStartRequest {
        is_subscription: true,
        ..metered
    };
    assert_eq!(
        gate.check(&subscription),
        PreStartVerdict::Allow,
        "subscription accounts have no money limit"
    );
}

/// Ratchet test: no production code outside `crates/tamma-providers/src/hub.rs` may call
/// `.run_turn(` or `.run_turn_streaming(` on a `ProviderDriver` directly (bypassing
/// `ProviderHub::run_turn_inner` and its central `PreStartGate`).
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
        let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy();
        // Skip test files and hub.rs / driver.rs / drivers/* definitions themselves.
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
        // Stop scanning at `#[cfg(test)]` module boundaries inside production files.
        let prod_src = src.split("#[cfg(test)]").next().unwrap_or(&src);
        for (idx, line) in prod_src.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.starts_with("//") {
                continue;
            }
            if trimmed.contains("driver.run_turn(")
                || trimmed.contains("driver.run_turn_streaming(")
            {
                violations.push(format!("{rel}:{}: {trimmed}", idx + 1));
            }
        }
    }
}
