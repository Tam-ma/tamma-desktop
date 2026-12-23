//! `ProviderHub::account_health`: what the Orchestrator tells the person about an account —
//! its issue (out of usage with the reset time, needs sign-in, not responding), and whether
//! another ranked account is ready to take its work. It names none: which account takes a
//! turn depends on that turn's role and ranking.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use serde_json::{json, Value};
use tamma_providers::clock::ManualClock;
use tamma_providers::driver::{ErrorKind, ProviderError};
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::health::HealthIssue;
use tamma_providers::usage::WindowKind;
use tamma_providers::{AmbientEnv, EventSink, HubConfig, ProviderHub};

const T0: i64 = 1_800_000_000_000;
const HOUR: i64 = 3_600_000;

fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

struct Rig {
    _dir: tempfile::TempDir,
    factory: Arc<ScriptedFactory>,
    hub: Arc<ProviderHub>,
}

/// Accounts `a`, `b`, `c`, ranked in that order for the chat and for agents.
fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let sink: EventSink = Arc::new(|_| {});
    let factory = ScriptedFactory::new();
    let hub = Arc::new(
        ProviderHub::open(
            HubConfig {
                providers_dir: dir.path().join("providers"),
                factory: factory.clone(),
                clock: Arc::new(ManualClock::new(T0)),
                ambient: AmbientEnv::Fixed(vec![("PATH".into(), "/usr/bin:/bin".into())]),
                default_mcp_servers: Vec::new(),
                secrets: None,
                env_secrets: Arc::new(tamma_providers::env_secrets::NoKeychain),
                sign_in_keychain: Arc::new(tamma_providers::sign_ins::NoKeychainItems),
            },
            sink,
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    for id in ["a", "b", "c"] {
        hub.register(spec(json!({
            "instance_id": id, "driver": "claude", "account": format!("claude-{id}"),
            "account_home": "isolated", "display_name": "Tool", "models": ["m"],
        })))
        .unwrap();
    }
    let entries = json!([
        {"instance_id": "a", "model": "m"},
        {"instance_id": "b", "model": "m"},
        {"instance_id": "c", "model": "m"},
    ]);
    for (id, role) in [("coding", "coder"), ("chat", "orchestrator")] {
        hub.set_chain(spec(
            json!({"chain": {"id": id, "scope": {"role": role}, "entries": entries}}),
        ))
        .unwrap();
    }
    Rig {
        _dir: dir,
        factory,
        hub,
    }
}

impl Rig {
    fn turn(&self) -> Value {
        self.hub
            .run_turn(spec(
                json!({"workflow_id": "wf", "role": "coder", "input": "work"}),
            ))
            .unwrap()
    }
}

#[test]
fn a_healthy_account_has_no_issue_and_needs_no_other_account() {
    let rig = rig();
    let h = rig.hub.account_health("a").unwrap();
    assert_eq!(h.issue, None);
    assert!(!h.other_ready);
    assert!(h.enabled);
    assert_eq!(h.account.display_name(), "claude-a");
    assert!(rig.hub.account_health("nobody").is_none());
}

#[test]
fn an_out_account_says_when_it_is_back_and_who_takes_over() {
    let rig = rig();
    let resets = T0 + 3 * HOUR;
    rig.factory
        .account("a")
        .fail_next_turn(ProviderError::quota(
            "weekly",
            WindowKind::Weekly,
            Some(resets),
        ));
    assert_eq!(rig.turn()["selected"]["instance_id"], "b");
    let h = rig.hub.account_health("a").unwrap();
    assert_eq!(h.issue, Some(HealthIssue::Out));
    assert_eq!(h.resets_at_ms, Some(resets));
    assert!(h.other_ready);
}

#[test]
fn another_ready_account_skips_accounts_that_cannot_take_the_work() {
    let rig = rig();
    rig.factory
        .account("a")
        .fail_next_turn(ProviderError::quota(
            "weekly",
            WindowKind::Weekly,
            Some(T0 + HOUR),
        ));
    rig.factory
        .account("b")
        .fail_next_turn(ProviderError::new(ErrorKind::AuthExpired, "signed out"));
    // A sign-in failure stops that turn (it is not the work's fault); the next one skips both.
    let _ = rig.turn();
    let _ = rig.turn();
    let b = rig.hub.account_health("b").unwrap();
    assert_eq!(b.issue, Some(HealthIssue::SignIn));
    assert!(b.other_ready);
    // `b` needs sign-in, but `c` can still take `a`'s work.
    assert!(rig.hub.account_health("a").unwrap().other_ready);
    // With `c` turned off, neither the signed-out `b` nor `c` can take it.
    rig.hub
        .update(spec(json!({"instance_id": "c", "enabled": false})))
        .unwrap();
    assert!(!rig.hub.account_health("a").unwrap().other_ready);
    assert!(!rig.hub.account_health("b").unwrap().other_ready);
}

#[test]
fn no_other_account_when_no_ranked_account_is_ready() {
    let rig = rig();
    for id in ["a", "b", "c"] {
        rig.factory.account(id).fail_next_turn(ProviderError::quota(
            "weekly",
            WindowKind::Weekly,
            Some(T0 + HOUR),
        ));
    }
    let _ = rig.hub.run_turn(spec(
        json!({"workflow_id": "wf", "role": "coder", "input": "work"}),
    ));
    for id in ["a", "b", "c"] {
        let h = rig.hub.account_health(id).unwrap();
        assert_eq!(h.issue, Some(HealthIssue::Out), "{id}");
        assert!(!h.other_ready, "{id}");
    }
}

fn snapshot(rig: &Rig, id: &str) -> Value {
    rig.hub.quota_snapshot(Some(id)).unwrap()["accounts"][0].clone()
}

/// The status bar reads these fields: it must call an account what the Orchestrator calls it.
#[test]
fn the_usage_view_says_turned_off_and_needs_sign_in_like_the_health() {
    let rig = rig();
    rig.hub
        .update(spec(json!({"instance_id": "c", "enabled": false})))
        .unwrap();
    assert_eq!(snapshot(&rig, "c")["enabled"], false);
    assert!(!rig.hub.account_health("c").unwrap().enabled);
    assert_eq!(snapshot(&rig, "a")["enabled"], true);

    rig.factory
        .account("a")
        .fail_next_turn(ProviderError::new(ErrorKind::AuthExpired, "signed out"));
    let _ = rig.turn();
    assert_eq!(
        rig.hub.account_health("a").unwrap().issue,
        Some(HealthIssue::SignIn)
    );
    assert_eq!(
        snapshot(&rig, "a")["unavailable"]["reason"],
        "auth_required"
    );
}
