#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]
mod common;
use common::{client, Home};
use serde_json::json;
use tamma_core::ErrorCode;

#[tokio::test]
async fn unavailable_services_return_their_errors_while_core_ipc_stays_usable() {
    let home = Home::new();
    let blocker = home.dir.path().join("regular-file");
    std::fs::write(&blocker, "fixture").unwrap();
    let mut cfg = home.config();
    cfg.workspace.root = blocker.join("worktrees");
    cfg.providers.providers_dir = blocker.join("accounts");
    cfg.workflows.dir = blocker.join("workflows");
    cfg.connectors.root = blocker.join("connectors");
    cfg.threads.root = blocker.join("threads");
    cfg.lawh.dir = blocker.join("lawh");
    cfg.brain.dir = blocker.join("brain");
    cfg.native.state_root = blocker.join("native");
    let daemon = tammad::start(cfg).await.unwrap();
    let mut c = client(&daemon).await;
    for (method, message) in [
        ("worktree.list", "Git workspaces are unavailable"),
        ("provider.account.list", "provider accounts are unavailable"),
        ("workflow.list", "workflows are unavailable"),
        ("connector.account.list", "connectors are unavailable"),
        ("thread.list", "threads are unavailable"),
        ("lawh.workspaces", "lawh is unavailable"),
        ("brain.status", "Tamma AI is unavailable"),
        ("browser.capabilities", "native runtime is not available"),
    ] {
        let error = c.call(method, json!({})).await.unwrap_err();
        let rpc = error.rpc().unwrap();
        assert_eq!(rpc.kind(), Some(ErrorCode::Internal), "{method}: {rpc}");
        assert!(rpc.message.contains(message), "{method}: {rpc}");
    }
    assert_eq!(
        c.call("daemon.ping", json!({})).await.unwrap()["pong"],
        true
    );
    daemon.shutdown().await;
    let restored = home.start().await;
    let mut c = client(&restored).await;
    assert!(c.call("workflow.list", json!({})).await.unwrap()["workflows"].is_array());
    restored.shutdown().await;
}

#[tokio::test]
async fn full_connection_pool_returns_a_framed_error_and_preserves_the_admitted_client() {
    let home = Home::new();
    let mut config = home.config();
    config.max_connections = 1;
    let daemon = tammad::start(config).await.unwrap();
    let mut current = client(&daemon).await;
    let mut extra = tammad::Client::connect(daemon.endpoint()).await.unwrap();
    let response = tokio::time::timeout(common::WAIT, extra.read_response())
        .await
        .unwrap()
        .unwrap();
    assert!(response.id.is_null());
    let error = response.error.unwrap();
    assert_eq!(error.kind(), Some(ErrorCode::Overloaded));
    assert_eq!(error.message, "connection limit reached");
    assert_eq!(
        current.call("daemon.ping", json!({})).await.unwrap()["pong"],
        true
    );
    daemon.shutdown().await;
}

#[tokio::test]
async fn failed_start_reports_the_failed_resource_and_allows_a_clean_retry() {
    use tammad::{StartError, UserSessionSecret};
    enum Resource {
        Lock,
        Store,
        Pid,
        Marker,
        #[cfg(unix)]
        Socket,
    }
    for resource in [
        Resource::Lock,
        Resource::Store,
        Resource::Pid,
        Resource::Marker,
        #[cfg(unix)]
        Resource::Socket,
    ] {
        let home = Home::new();
        let path = match resource {
            Resource::Lock => home.root.lock_path(),
            Resource::Store => home.root.db_path(),
            Resource::Pid => home.root.pid_path(),
            Resource::Marker => home.root.path().join(tamma_core::unattended::MARKER_FILE),
            #[cfg(unix)]
            Resource::Socket => home.root.socket_path(),
        };
        std::fs::create_dir(&path).unwrap();
        let config = home
            .config()
            .with_user_session_secret(Some(UserSessionSecret::generate()));
        let error = tammad::start(config).await.unwrap_err();
        match resource {
            Resource::Lock => assert!(matches!(error, StartError::Lock(_)), "{error}"),
            Resource::Store => assert!(matches!(error, StartError::Store(_)), "{error}"),
            Resource::Pid => assert!(matches!(error, StartError::Publish(_)), "{error}"),
            Resource::Marker => assert!(matches!(error, StartError::Unattended(_)), "{error}"),
            #[cfg(unix)]
            Resource::Socket => assert!(matches!(error, StartError::Bind(_)), "{error}"),
        }
        assert!(tammad::lock::read_pid_info(&home.root).is_none());
        std::fs::remove_dir(path).unwrap();
        let daemon = home.start().await;
        assert_eq!(
            tammad::lock::read_pid_info(&home.root).unwrap().store_id,
            daemon.info.store_id
        );
        daemon.shutdown().await;
    }
}

#[test]
fn watchdog_records_the_checkpoint_result_and_leaves_a_healthy_store_alone() {
    use tamma_store::{EventQuery, Store, StoreConfig};
    use tammad::telemetry::{HealthConfig, HealthEngine, HealthInputs};
    let root = tempfile::tempdir().unwrap();
    let store = Store::open_at(
        &root.path().join("audit.db"),
        &root.path().join("blobs"),
        StoreConfig::default(),
    )
    .unwrap();
    let inputs = HealthInputs {
        store: &store,
        native: None,
        context: None,
    };
    let start = store.head().unwrap();
    let mut engine = HealthEngine::new(HealthConfig {
        wal_passive_bytes: u64::MAX,
        wal_truncate_bytes: u64::MAX,
        watchdog_interval: None,
    });
    engine.watchdog_tick(&inputs);
    assert_eq!(engine.summary()["watchdog_runs"], 1);
    assert_eq!(engine.summary()["heals"], 0);
    assert_eq!(store.head().unwrap(), start);
    engine.config.wal_passive_bytes = 0;
    assert!(store.wal_bytes() > 0);
    engine.watchdog_tick(&inputs);
    let summary = engine.summary();
    assert_eq!(summary["watchdog_runs"], 2);
    assert_eq!(summary["heals"], 1);
    let events = store.read_page(&EventQuery::after(start)).unwrap();
    assert_eq!(events.events.len(), 1);
    let record = &events.events[0];
    assert_eq!(record.event_type.as_str(), "DAEMON.HEALTH.HEALED");
    assert_eq!(record.payload, summary["last_heal"]);
    assert_eq!(record.payload["trigger"], "watchdog");
    assert_eq!(record.payload["checkpoint"]["mode"], "passive");
}

#[tokio::test]
async fn invalid_health_requests_leave_the_previous_repair_summary_intact() {
    let home = Home::new();
    let mut cfg = home.config();
    cfg.health.watchdog_interval = None;
    let daemon = tammad::start(cfg).await.unwrap();
    let mut c = client(&daemon).await;
    let repair = c
        .call("daemon.heal", json!({"checkpoint":"passive"}))
        .await
        .unwrap();
    for (method, params) in [
        ("daemon.heal", json!({"checkpoint":"unknown"})),
        ("daemon.health.check", json!({"deep":"yes"})),
    ] {
        let failed = c.call(method, params).await.unwrap_err();
        assert_eq!(failed.rpc().unwrap().kind(), Some(ErrorCode::InvalidParams));
    }
    let health = c.call("daemon.telemetry", json!({})).await.unwrap();
    assert_eq!(health["health"]["heals"], 1);
    assert_eq!(health["health"]["last_heal"], repair);
    daemon.shutdown().await;
}

#[tokio::test]
async fn failed_decision_key_changes_leave_the_original_key_available_after_unlock() {
    let home = Home::new();
    let vault = std::sync::Arc::new(tamma_connectors::vault::MemoryVault::new());
    let mut config = home.config();
    config.decision_vault = Some(vault.clone());
    let daemon = tammad::start(config).await.unwrap();
    let mut c = client(&daemon).await;
    let set = c
        .call("decision.key.set", json!({"key":"fixture-initial"}))
        .await
        .unwrap();
    assert_eq!(set, json!({"present":true,"last4":"tial"}));
    vault.set_locked(true);
    for (method, params) in [
        ("decision.key.check", json!({})),
        ("decision.key.verify", json!({})),
        ("decision.key.set", json!({"key":"fixture-replacement"})),
        ("decision.key.clear", json!({})),
    ] {
        let err = c.call(method, params).await.unwrap_err();
        let rpc = err.rpc().unwrap();
        assert_eq!(rpc.kind(), Some(ErrorCode::Internal));
        assert_eq!(
            rpc.data.as_ref().unwrap()["code"],
            "DECISION.KEYCHAIN_UNAVAILABLE"
        );
    }
    vault.set_locked(false);
    for (method, params) in [
        ("decision.key.set", json!({"key":7})),
        ("decision.jev_calls", json!({"run_id":"  "})),
        ("decision.jev_calls", json!({"run_id":"x".repeat(257)})),
        ("decision.jev_calls", json!({"run_id":false})),
    ] {
        let err = c.call(method, params).await.unwrap_err();
        assert_eq!(err.rpc().unwrap().kind(), Some(ErrorCode::InvalidParams));
    }
    assert_eq!(c.call("decision.key.check", json!({})).await.unwrap(), set);
    assert_eq!(vault.generations("jev"), vec![1]);
    daemon.shutdown().await;
}

#[tokio::test]
async fn invalid_hook_settings_preserve_the_previous_setting_and_report_unreadable_state() {
    let home = Home::new();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    let saved = c
        .call("secret_hook.set", json!({"enabled":false}))
        .await
        .unwrap();
    for (method, params) in [
        ("secret_hook.set", json!({"enabled":"false"})),
        (
            "project.secret_hook.set",
            json!({"enabled":false,"project_id":" "}),
        ),
        (
            "project.secret_hook.set",
            json!({"enabled":"false","project_id":"fixture"}),
        ),
    ] {
        let err = c.call(method, params).await.unwrap_err();
        assert_eq!(err.rpc().unwrap().kind(), Some(ErrorCode::InvalidParams));
    }
    assert_eq!(
        c.call("secret_hook.status", json!({})).await.unwrap(),
        saved
    );
    let file = tamma_git::secret_hook::Store::path(home.root.path());
    std::fs::write(&file, "broken settings").unwrap();
    let err = c.call("secret_hook.status", json!({})).await.unwrap_err();
    let rpc = err.rpc().unwrap();
    assert_eq!(rpc.kind(), Some(ErrorCode::Internal));
    assert_eq!(
        rpc.message,
        "Tamma couldn't update its pre-commit check settings"
    );
    assert_eq!(std::fs::read_to_string(file).unwrap(), "broken settings");
    daemon.shutdown().await;
}

/// Regression: `daemon.pid` is only published once subsystems are initialized and the accept loop
/// is starting, so the first client that observes `daemon.pid` can complete `daemon.hello` and
/// `daemon.ping` right away.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn published_pid_is_immediately_ready_for_hello_and_ping() {
    let home = Home::new();
    let root = home.root.clone();
    let probe = tokio::spawn(async move {
        let info = tokio::time::timeout(std::time::Duration::from_secs(15), async {
            loop {
                if let Some(info) = tammad::lock::read_pid_info(&root) {
                    return info;
                }
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }
        })
        .await
        .expect("daemon.pid should be published during startup");
        let started = std::time::Instant::now();
        let mut client = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            tammad::Client::connect_and_hello(&info.endpoint, "startup-probe"),
        )
        .await
        .expect("daemon.hello should not stall once daemon.pid is published")
        .unwrap();
        let pong = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            client.call("daemon.ping", json!({})),
        )
        .await
        .expect("daemon.ping should not stall once daemon.pid is published")
        .unwrap();
        assert_eq!(pong["pong"], true);
        started.elapsed()
    });

    let daemon = home.start().await;
    let attach_latency = probe.await.unwrap();
    assert!(
        attach_latency < std::time::Duration::from_secs(2),
        "attach after daemon.pid appeared took unexpectedly long: {attach_latency:?}"
    );
    daemon.shutdown().await;
}
