//! `TAMMA_SANDBOX_WRITE_ROOTS` at dispatch: a value Tamma can't use refuses the turn before any
//! driver runs, with an error naming the folder; a good one reaches the driver resolved; unset,
//! the driver gets none. One test, because it sets this process's environment (this file is its
//! own test binary).
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use serde_json::{json, Value};
use tamma_core::sandbox_write_roots::ENV;
use tamma_providers::clock::SystemClock;
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::{AmbientEnv, EventSink, HubConfig, ProviderHub};

fn spec<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

fn hub(dir: &std::path::Path) -> (Arc<ScriptedFactory>, Arc<ProviderHub>) {
    let factory = ScriptedFactory::new();
    let sink: EventSink = Arc::new(|_| {});
    let hub = Arc::new(
        ProviderHub::open(
            HubConfig {
                providers_dir: dir.join("providers"),
                factory: factory.clone(),
                clock: Arc::new(SystemClock),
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
    hub.register(spec(json!({
        "instance_id": "first", "driver": "claude", "account": "first", "account_home": "isolated",
        "display_name": "Tool", "models": ["m"],
        "credential": {"source": "inline", "value": "test-token"},
    })))
    .unwrap();
    hub.set_chain(spec(json!({"chain": {
        "id": "desktop-orchestrator", "scope": {"role": "orchestrator"},
        "entries": [{"instance_id": "first", "model": "m"}]
    }})))
    .unwrap();
    (factory, hub)
}

fn chat(wf: &str) -> tamma_providers::hub::TurnSpec {
    spec(json!({
        "workflow_id": wf, "role": "orchestrator", "task_type": "chat", "input": "hello",
    }))
}

#[test]
fn write_roots_are_checked_before_dispatch_and_handed_to_the_driver() {
    let dir = tempfile::tempdir().unwrap();
    let out = tamma_core::paths::canonicalize(dir.path())
        .unwrap()
        .join("out");
    std::fs::create_dir_all(&out).unwrap();
    let (factory, hub) = hub(dir.path());
    let account = factory.account("first");

    std::env::remove_var(ENV);
    hub.run_turn(chat("a")).unwrap();

    let missing = out.join("not-there");
    for (value, named) in [
        (
            std::env::join_paths([out.as_path(), std::path::Path::new("rel")]).unwrap(),
            "\"rel\"".to_owned(),
        ),
        (
            std::env::join_paths([missing.as_path()]).unwrap(),
            missing.to_string_lossy().into_owned(),
        ),
    ] {
        std::env::set_var(ENV, &value);
        let err = hub.run_turn(chat("b")).unwrap_err();
        assert_eq!(err.code, tamma_core::ErrorCode::InvalidParams, "{err:?}");
        assert!(err.message.contains(&named), "{}", err.message);
        assert!(err.message.contains(ENV), "{}", err.message);
    }
    assert_eq!(
        account.counters().turns,
        1,
        "a refused turn never reaches a driver"
    );

    std::env::set_var(ENV, std::env::join_paths([out.as_path()]).unwrap());
    hub.run_turn(chat("c")).unwrap();
    std::env::remove_var(ENV);

    assert_eq!(account.write_roots_seen(), vec![Vec::new(), vec![out]]);
}
