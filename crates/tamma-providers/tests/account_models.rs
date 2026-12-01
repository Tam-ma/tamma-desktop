//! Account catalogs and the model passed to a real driver process.
#![allow(clippy::unwrap_used)]
use serde_json::{json, Value};
use std::sync::Arc;
use tamma_providers::clock::ManualClock;
use tamma_providers::driver::{ErrorKind, ProviderError};
use tamma_providers::drivers::ScriptedFactory;
use tamma_providers::{HubConfig, ProviderHub};

fn spec<T: serde::de::DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).unwrap()
}

#[test]
fn add_discovers_and_startup_refreshes_only_empty_or_stale_catalogs() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(100));
    let factory = ScriptedFactory::new();
    let open = || {
        let mut cfg = HubConfig::new(dir.path().into());
        cfg.clock = clock.clone();
        cfg.factory = factory.clone();
        ProviderHub::open(cfg, Arc::new(|_| {})).unwrap()
    };
    let hub = open();
    let shim = factory.account("work");
    shim.set_models(Err(ProviderError::new(
        ErrorKind::AuthExpired,
        "private diagnostic",
    )));
    let account = hub
        .register(spec(json!({"driver":"codex","instance_id":"work"})))
        .unwrap();
    assert_eq!(shim.counters().discoveries, 1);
    assert_eq!(account["discovery_error"], "not signed in");
    assert_eq!(account["catalog_builtin"], true);
    assert!(account["models"].as_array().is_some_and(|m| !m.is_empty()));
    drop(hub);
    let hub = open();
    clock.advance(86_399_999);
    hub.refresh_stale_catalogs();
    assert_eq!(shim.counters().discoveries, 1);
    shim.set_models(Ok(vec!["account-model".into()]));
    clock.advance(2);
    hub.refresh_stale_catalogs();
    let accounts = hub.list(false);
    assert_eq!(accounts["accounts"][0]["models"], json!(["account-model"]));
    assert_eq!(accounts["accounts"][0]["catalog_builtin"], false);
    assert!(accounts["accounts"][0]["discovery_error"].is_null());
    hub.update(spec(json!({"instance_id":"work","models":[]})))
        .unwrap();
    hub.refresh_stale_catalogs();
    assert_eq!(shim.counters().discoveries, 3);
    let updated = hub
        .update(spec(
            json!({"instance_id":"work","default_model":"new-model"}),
        ))
        .unwrap();
    assert_eq!(updated["custom_models"], json!(["new-model"]));
    drop(hub);
    assert_eq!(
        open().list(false)["accounts"][0]["default_model"],
        "new-model"
    );
}

#[cfg(unix)]
#[test]
fn account_default_and_task_override_reach_claude_argv() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("claude");
    let argv = dir.path().join("argv");
    fs::write(&script, format!(r#"#!/bin/sh
if [ "$1" = auth ]; then echo '{{"loggedIn":true}}'; exit 0; fi
printf '%s\n' "$@" > '{}'
IFS= read -r input
echo '{{"type":"result","subtype":"success","is_error":false,"result":"pong","session_id":"test-session"}}'
"#,argv.display())).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let hub = ProviderHub::open(
        HubConfig::new(dir.path().join("providers")),
        Arc::new(|_| {}),
    )
    .unwrap();
    hub.register(spec(json!({"driver":"claude","account_home":"isolated","instance_id":"work","config":{"binary":script}}))).unwrap();
    hub.update(spec(json!({"instance_id":"work","default_model":"haiku"})))
        .unwrap();
    let run = |workflow, role, model| {
        let result = hub
            .run_turn(spec(
                json!({"workflow_id":workflow,"role":role,"input":"ping"}),
            ))
            .unwrap();
        assert_eq!(result["status"], "completed", "{result}");
        assert!(fs::read_to_string(&argv)
            .unwrap()
            .lines()
            .any(|arg| arg == format!("--model={model}")));
    };
    run("first", "planner", "haiku");
    hub.set_chain(spec(json!({"chain":{"id":"reviews","scope":{"role":"reviewer"},"entries":[{"instance_id":"work","model":"opus"}]}}))).unwrap();
    run("second", "reviewer", "opus");
}
