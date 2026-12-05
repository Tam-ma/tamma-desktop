use super::*;
use crate::telemetry::{HealthConfig, HealthEngine};
use tamma_store::EventQuery;

#[tokio::test]
async fn background_watchdog_publishes_the_repair_on_the_store_subscription() {
    let dir = tempfile::tempdir().unwrap();
    let root = StateRoot::open(dir.path()).unwrap();
    let store = Store::open(&root, Default::default()).unwrap();
    let shutdown = CancellationToken::new();
    let mut state = ServerState::new(
        store.clone(),
        root,
        shutdown.clone(),
        Duration::from_secs(1),
    );
    state.health = Arc::new(HealthEngine::new(HealthConfig {
        wal_passive_bytes: 0,
        wal_truncate_bytes: u64::MAX,
        ..Default::default()
    }));
    let head = store.head().unwrap();
    let mut subscription = store.subscribe();
    let state = Arc::new(state);
    start_watchdog(
        state.clone(),
        Some(Duration::from_millis(10)),
        shutdown.clone(),
    );
    let committed = tokio::time::timeout(Duration::from_secs(10), subscription.recv())
        .await
        .unwrap()
        .unwrap();
    shutdown.cancel();
    let page = store.read_page(&EventQuery::after(head)).unwrap();
    let record = page.events.iter().find(|e| e.seq == committed).unwrap();
    assert_eq!(record.event_type.as_str(), "DAEMON.HEALTH.HEALED");
    assert_eq!(record.payload["trigger"], "watchdog");
    assert_eq!(record.payload["checkpoint"]["mode"], "passive");
    assert!(state.health.summary()["watchdog_runs"].as_u64().unwrap() >= 1);
}

#[cfg(unix)]
#[test]
fn an_empty_home_uses_the_os_account_home_for_sandbox_rules() {
    if !crate::test_support::isolated(|child| {
        child.env_remove("HOME");
    }) {
        return;
    }
    let expected =
        tamma_providers::launch_env::current_account().map(|(_, home)| PathBuf::from(home));
    assert!(expected.as_ref().is_some_and(|p| p.is_absolute()));
    assert_eq!(default_sandbox_home(), expected);
}

#[test]
fn a_cancelled_store_open_releases_the_startup_lock_before_publishing_the_pid() {
    use futures_util::FutureExt;
    let dir = tempfile::tempdir().unwrap();
    let root = StateRoot::open(dir.path()).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let retired = runtime.handle().clone();
    drop(runtime);
    let _entered = retired.enter();
    let result = start(DaemonConfig::new(root.clone()))
        .now_or_never()
        .unwrap();
    assert!(matches!(result, Err(StartError::Lock(_))));
    assert!(crate::lock::read_pid_info(&root).is_none());
    let _next_start = InstanceLock::acquire(&root).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unattended_launch_can_retry_after_a_seal_write_failure() {
    use tamma_core::unattended;
    let dir = tempfile::tempdir().unwrap();
    let folder = unattended::init(Some(&dir.path().join("h"))).unwrap();
    let root = StateRoot::open(&folder).unwrap();
    let daemon = start(DaemonConfig::new(root)).await.unwrap();
    let seal = folder.join(unattended::SEALED_FILE);
    std::fs::create_dir(&seal).unwrap();
    assert!(daemon.agent_pids().ensure_sealed().is_err());
    assert!(folder.join(unattended::MARKER_FILE).is_file());
    std::fs::remove_dir(&seal).unwrap();
    daemon.agent_pids().ensure_sealed().unwrap();
    assert!(seal.is_file());
    assert!(!folder.join(unattended::MARKER_FILE).exists());
    daemon.shutdown().await;
}

#[cfg(any(windows, all(unix, not(target_os = "linux"))))]
#[test]
fn memory_sampling_reports_an_unavailable_os_collector() {
    if !crate::test_support::isolated(|child| {
        child.env("PATH", "");
    }) {
        return;
    }
    let memory = crate::telemetry::process_memory();
    assert_eq!(memory.pid, std::process::id());
    assert_eq!(memory.rss_bytes, None);
    assert!(memory.reason.as_deref().unwrap().contains("could not run"));
}

#[test]
fn a_stopped_store_writer_does_not_record_a_successful_repair() {
    use crate::telemetry::{HealRequest, HealthInputs};
    let dir = tempfile::tempdir().unwrap();
    let root = StateRoot::open(dir.path()).unwrap();
    let store = Store::open(&root, Default::default()).unwrap();
    let engine = HealthEngine::new(HealthConfig::default());
    let inputs = HealthInputs {
        store: &store,
        native: None,
    };
    store.shutdown();
    let request = HealRequest {
        checkpoint: Some(tamma_store::CheckpointMode::Passive),
        force_outbox: false,
    };
    assert!(engine.heal(&inputs, &request, "rpc").is_err());
    let summary = engine.summary();
    assert_eq!(summary["heals"], 0);
    assert!(summary["last_heal"].is_null());
}

#[cfg(unix)]
#[test]
fn a_deep_health_check_reports_a_read_failure_and_can_retry_the_same_store() {
    use crate::telemetry::HealthInputs;
    let dir = tempfile::tempdir().unwrap();
    let root = StateRoot::open(&dir.path().join("state")).unwrap();
    let store = Store::open(
        &root,
        tamma_store::StoreConfig {
            read_pool: 0,
            ..Default::default()
        },
    )
    .unwrap();
    let engine = HealthEngine::new(HealthConfig {
        wal_truncate_bytes: u64::MAX,
        wal_passive_bytes: u64::MAX,
        ..Default::default()
    });
    let inputs = HealthInputs {
        store: &store,
        native: None,
    };
    let offline = dir.path().join("unmounted");
    std::fs::rename(root.path(), &offline).unwrap();
    assert!(engine.check(&inputs, true).is_err());
    std::fs::rename(&offline, root.path()).unwrap();
    assert!(engine.check(&inputs, true).unwrap().is_empty());
}
