//! Account catalogs and the model passed to a real driver process.
#![allow(clippy::disallowed_types)]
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
        Arc::new(
            ProviderHub::open(
                cfg,
                Arc::new(|_| {}),
                tamma_core::agent_pids::AgentPidRegistry::new(),
            )
            .unwrap(),
        )
    };
    let hub = open();
    let shim = factory.account("work");
    shim.set_models(Err(ProviderError::new(
        ErrorKind::AuthExpired,
        "private diagnostic",
    )));
    hub.register(spec(json!({"driver":"codex","instance_id":"work"})))
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let account = loop {
        let row = hub.list(false)["accounts"][0].clone();
        if !row["discovered_at_ms"].is_null() {
            break row;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    };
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
    let home = dir.path().canonicalize().unwrap();
    let account_folder = home.join("work-account");
    fs::write(&script, format!(r#"#!/bin/sh
if [ "$1" = auth ]; then echo '{{"loggedIn":true}}'; exit 0; fi
[ "$HOME" = '{}' ] && [ "$CLAUDE_CONFIG_DIR" = '{}' ] || exit 1
printf '%s\n' "$@" > '{}'
IFS= read -r input
echo '{{"type":"result","subtype":"success","is_error":false,"result":"pong","session_id":"test-session"}}'
"#,home.display(), account_folder.display(), argv.display())).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let mut cfg = HubConfig::new(home.join(".tamma/providers"));
    cfg.ambient =
        tamma_providers::AmbientEnv::Fixed(vec![("HOME".into(), home.display().to_string())]);
    let hub = Arc::new(
        ProviderHub::open(
            cfg,
            Arc::new(|_| {}),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    hub.register(spec(json!({"driver":"claude","account_home":{"custom":account_folder},"instance_id":"work","config":{"binary":script}}))).unwrap();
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
    // A planner ranked with "the account's default" runs on the account default model.
    hub.set_chain(spec(json!({"chain":{"id":"planning","scope":{"role":"planner"},"entries":[{"instance_id":"work","model":""}]}}))).unwrap();
    run("first", "planner", "haiku");
    hub.set_chain(spec(json!({"chain":{"id":"reviews","scope":{"role":"reviewer"},"entries":[{"instance_id":"work","model":"opus"}]}}))).unwrap();
    run("second", "reviewer", "opus");
}

#[test]
fn model_id_limit_is_identical_for_defaults_and_routes() {
    let dir = tempfile::tempdir().unwrap();
    let hub = Arc::new(
        ProviderHub::open(
            HubConfig::new(dir.path().into()),
            Arc::new(|_| {}),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    hub.register(spec(json!({"driver":"claude","instance_id":"work"})))
        .unwrap();
    for length in [128, 129] {
        let id = "m".repeat(length);
        let default = hub.update(spec(json!({"instance_id":"work","default_model":id})));
        let route = hub.set_chain(spec(
            json!({"chain":{"id":"reviews","entries":[{"instance_id":"work","model":id}]}}),
        ));
        assert_eq!(default.is_ok(), length == 128);
        assert_eq!(route.is_ok(), length == 128);
    }
}

#[test]
fn restrictive_role_checks_the_current_account_default_before_launch() {
    let dir = tempfile::tempdir().unwrap();
    let factory = ScriptedFactory::new();
    let mut cfg = HubConfig::new(dir.path().into());
    cfg.factory = factory.clone();
    let hub = Arc::new(
        ProviderHub::open(
            cfg,
            Arc::new(|_| {}),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    hub.register(spec(json!({"driver":"claude","instance_id":"work"})))
        .unwrap();
    for rules in [
        json!({"allow":["claude/haiku"]}),
        json!({"deny":["claude/opus"]}),
    ] {
        hub.update(spec(json!({"instance_id":"work","default_model":"haiku"})))
            .unwrap();
        hub.set_chain(spec(json!({"chain":{"id":"desktop-reviewer","scope":{"role":"reviewer"},"policy":{"role_models":rules},"entries":[{"instance_id":"work","model":""}]}}))).unwrap();
        hub.update(spec(json!({"instance_id":"work","default_model":"opus"})))
            .unwrap();
        let result = hub
            .run_turn(spec(
                json!({"workflow_id":"review","role":"reviewer","input":"review"}),
            ))
            .unwrap();
        assert_eq!(result["status"], "suspended");
        assert_eq!(factory.account("work").counters().turns, 0);
    }
}

#[test]
fn registration_returns_while_catalog_driver_is_blocked() {
    use std::sync::{mpsc, Mutex};
    use std::time::Duration;
    use tamma_providers::driver::{DriverFactory, ProviderDriver};
    use tamma_providers::registry::ProviderInstance;
    #[derive(Debug)]
    struct Gate(Arc<ScriptedFactory>, Mutex<mpsc::Receiver<()>>);
    impl DriverFactory for Gate {
        fn driver(&self, account: &ProviderInstance) -> Arc<dyn ProviderDriver> {
            self.1
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
            self.0.driver(account)
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let factory = ScriptedFactory::new();
    factory.account("work").set_models(Ok(vec!["ready".into()]));
    let (release, gate) = mpsc::channel();
    let mut cfg = HubConfig::new(dir.path().into());
    cfg.factory = Arc::new(Gate(factory, Mutex::new(gate)));
    let (done, completed) = mpsc::channel();
    let hub = Arc::new(
        ProviderHub::open(
            cfg,
            Arc::new(move |e| {
                if e.event_type == tamma_providers::events::ACCOUNT_MODELS_REFRESHED {
                    done.send(()).unwrap();
                }
            }),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    let (send, registered) = mpsc::channel();
    let worker = hub.clone();
    let registration = std::thread::spawn(move || {
        send.send(worker.register(spec(json!({"driver":"codex","instance_id":"work"}))))
            .unwrap()
    });
    let response = registered.recv_timeout(Duration::from_secs(2));
    release.send(()).unwrap();
    registration.join().unwrap();
    let account = response.unwrap().unwrap();
    assert!(account["discovered_at_ms"].is_null());
    completed.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(hub.list(false)["accounts"][0]["models"], json!(["ready"]));
}

#[test]
fn saving_an_automatic_task_preserves_the_account_default_reference() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = HubConfig::new(dir.path().into());
    cfg.factory = ScriptedFactory::new();
    let hub = Arc::new(
        ProviderHub::open(
            cfg,
            Arc::new(|_| {}),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    hub.register(spec(json!({"driver":"claude","instance_id":"work"})))
        .unwrap();
    hub.update(spec(json!({"instance_id":"work","default_model":"haiku"})))
        .unwrap();
    let automatic = hub.effective_chain(spec(json!({"role":"planner"})));
    let entries = &automatic["chain"]["entries"];
    assert_eq!(entries[0]["model"], "");
    hub.set_chain(spec(json!({"chain":{"id":"planning","scope":{"role":"planner"},"entries":entries},
        "additional_chains":[{"id":"review","scope":{"role":"reviewer"},"entries":[{"instance_id":"work","model":"haiku"}]}]}))).unwrap();
    hub.update(spec(json!({"instance_id":"work","default_model":"opus"})))
        .unwrap();
    for (role, expected) in [("planner", "opus"), ("reviewer", "haiku")] {
        let route = hub.simulate(spec(json!({"role":role}))).unwrap();
        assert_eq!(route["selected"]["model"], expected);
    }
}

#[cfg(unix)]
#[test]
fn authentication_transition_refreshes_without_terminal_exit() {
    use std::{fs, os::unix::fs::PermissionsExt, sync::mpsc, time::Duration};
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("claude");
    let signed_in = dir.path().join("signed_in");
    fs::write(
        &script,
        format!(
            r#"#!/bin/sh
if [ "$1" = --version ]; then echo '1.0'; exit 0; fi
if [ -f '{}' ]; then echo '{{"loggedIn":true}}'; else echo '{{"loggedIn":false}}'; fi
"#,
            signed_in.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let factory = ScriptedFactory::new();
    let shim = factory.account("work");
    shim.set_models(Err(ProviderError::new(
        ErrorKind::AuthExpired,
        "signed out",
    )));
    // Tamma's folder beside the program, not around it: a program in it is never run.
    let mut cfg = HubConfig::new(dir.path().join("tamma").join("providers"));
    cfg.factory = factory;
    let (tx, rx) = mpsc::channel();
    let hub = Arc::new(
        ProviderHub::open(
            cfg,
            Arc::new(move |event| {
                if event.event_type == tamma_providers::events::ACCOUNT_MODELS_REFRESHED {
                    tx.send(()).unwrap();
                }
            }),
            tamma_core::agent_pids::AgentPidRegistry::new(),
        )
        .unwrap(),
    );
    hub.register(spec(
        json!({"driver":"claude","instance_id":"work","config":{"binary":script}}),
    ))
    .unwrap();
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let detect = || hub.detect(spec(json!({"instance_id":"work"}))).unwrap()["auth_state"].clone();
    assert_eq!(detect(), "required");
    shim.set_models(Ok(vec!["after-login".into()]));
    fs::write(signed_in, "").unwrap();
    assert_eq!(detect(), "authenticated");
    rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(hub.list(false)["accounts"][0]["models"][0], "after-login");
    assert_eq!(detect(), "authenticated");
    assert_eq!(shim.counters().discoveries, 2);
}
