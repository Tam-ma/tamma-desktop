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
    // A child another test forks meanwhile holds an inherited copy of the lock's descriptor
    // until its own exec, so the released `flock` can read as held for a moment. A lock that
    // was never released still fails here, once the deadline passes.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let _next_start = loop {
        match InstanceLock::acquire(&root) {
            Err(crate::lock::LockError::Held { holder: None })
                if std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            other => break other.unwrap(),
        }
    };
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

// Unix-only: an empty PATH hides `ps`, but Windows' CreateProcess searches
// System32 before PATH, so `tasklist` still runs there.
#[cfg(all(unix, not(target_os = "linux")))]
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
        context: None,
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
        context: None,
    };
    let offline = dir.path().join("unmounted");
    std::fs::rename(root.path(), &offline).unwrap();
    assert!(engine.check(&inputs, true).is_err());
    std::fs::rename(&offline, root.path()).unwrap();
    assert!(engine.check(&inputs, true).unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn receiving_a_peer_wake_delivers_the_recorded_request_to_the_receiving_project() {
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let root = StateRoot::open(dir.path()).unwrap();
    let mut config = DaemonConfig::new(root);
    config.schedule_tick = None;
    config.workflow_ports_injected = true;
    config.workflows.requirements.gate_work = false;
    tamma_workflows::tutorial::testing::seed_finished(&config.workflows.dir).unwrap();
    let chat = tamma_workflows::ports::ScriptedChat::new();
    config.workflows.ports.chat = chat.clone();
    let daemon = crate::start(config).await.unwrap();
    let workflows = daemon.state.workflows.as_ref().unwrap();
    // The target's test-command card establishes the project before it receives mail.
    workflows.test_command_stage("billing", dir.path()).unwrap();
    let mut updates = daemon.state.store.subscribe();
    let delivery = json!({"message_id":"request-7","from_project_id":"invoices","from_computer":"Desk","to_project_id":"billing","text":"Which column holds the total?","wake":true});
    workflows
        .orc_peer_receive(delivery.clone(), "peer")
        .unwrap();
    let replies = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let page = workflows
                .orc_peer_messages(json!({"project_id":"billing"}))
                .unwrap();
            let messages = page["messages"].as_array().unwrap();
            if messages.iter().any(|m| m["state"] == "replied") {
                break messages.clone();
            }
            updates.recv().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["message_id"], "request-7");
    assert!(replies[0]["reply"]
        .as_str()
        .unwrap()
        .contains("Which column holds the total?"));
    assert_eq!(
        workflows.orc_peer_receive(delivery, "peer").unwrap()["duplicate"],
        true
    );
    let calls = chat.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].project_id, "billing");
    daemon.shutdown().await;
}

// Open the same stores without the startup recovery worker, which legitimately claims
// runnable rows and would race the fixture while it stages a persisted wait.
fn timer_state(root: &StateRoot, config: DaemonConfig) -> Arc<ServerState> {
    let store = Store::open(root, Default::default()).unwrap();
    let mut state = ServerState::new(
        store,
        root.clone(),
        Default::default(),
        Duration::from_secs(1),
    );
    state.providers = Some(Arc::new(
        tamma_providers::ProviderHub::open(
            config.providers,
            tamma_providers::events::null_sink(),
            state.agent_pids.clone(),
        )
        .unwrap(),
    ));
    state.workflows = Some(Arc::new(
        tamma_workflows::Workflows::open(config.workflows, tamma_workflows::null_sink()).unwrap(),
    ));
    Arc::new(state)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_periodic_limit_check_wakes_a_run_on_its_available_account() {
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let root = StateRoot::open(dir.path()).unwrap();
    let mut config = DaemonConfig::new(root.clone());
    config.schedule_tick = None;
    config.providers.factory = tamma_providers::drivers::ScriptedFactory::new();
    config.providers.sign_in_keychain = Arc::new(tamma_providers::sign_ins::NoKeychainItems);
    config.providers.env_secrets =
        Arc::new(tamma_providers::env_secrets::MemoryEnvSecrets::default());
    config.workflows.requirements.gate_work = false;
    config.workflow_ports_injected = true;
    tamma_workflows::tutorial::testing::seed_finished(&config.workflows.dir).unwrap();
    let state = timer_state(&root, config);
    let wf = state.workflows.as_ref().unwrap();
    let (wake, mut woken) = tokio::sync::mpsc::unbounded_channel();
    wf.set_kicker(Arc::new(move |id| {
        let _ = wake.send(id);
    }));
    let run = wf.workflow_start(json!({"definition_id":"adl.issue-to-pr","project_id":"project","brief":"Check invoice","dry_run":true,"wait":false}),"desktop").unwrap();
    let id = run["workflow_id"].as_str().unwrap();
    assert_eq!(woken.try_recv().unwrap(), id);
    let db = rusqlite::Connection::open(root.path().join("workflows/workflows.sqlite")).unwrap();
    db.execute("UPDATE workflows SET status='waiting',escalation=json_object('limits',json_object('accounts',json_array(json_object('id','fixture')),'generation',generation)) WHERE workflow_id=?1", [id]).unwrap();
    let hub = state.providers.as_ref().unwrap();
    hub.register(serde_json::from_value(json!({"instance_id":"fixture","driver":"claude","account_home":"isolated","models":["opus"]})).unwrap()).unwrap();
    let stop = CancellationToken::new();
    start_limits_background(state.clone(), Some(Duration::from_millis(10)), stop.clone());
    let resumed = tokio::time::timeout(Duration::from_secs(10), woken.recv())
        .await
        .unwrap()
        .unwrap();
    stop.cancel();
    assert_eq!(resumed, id);
    assert_eq!(
        wf.workflow_status(json!({"workflow_id":id})).unwrap()["status"],
        "running"
    );
    assert!(wf.limits_waits_on("fixture").unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_delayed_retry_wakes_the_saved_run_once_its_deadline_passes() {
    use serde_json::json;
    use tamma_providers::clock::{Clock, ManualClock};
    let dir = tempfile::tempdir().unwrap();
    let root = StateRoot::open(dir.path()).unwrap();
    let clock = Arc::new(ManualClock::new(100_000));
    let mut cfg = DaemonConfig::new(root.clone());
    cfg.workflows.clock = clock.clone();
    cfg.schedule_tick = None;
    cfg.workflow_ports_injected = true;
    cfg.workflows.requirements.gate_work = false;
    tamma_workflows::tutorial::testing::seed_finished(&cfg.workflows.dir).unwrap();
    let state = timer_state(&root, cfg);
    let wf = state.workflows.as_ref().unwrap();
    let (wake, mut woken) = tokio::sync::mpsc::unbounded_channel();
    wf.set_kicker(Arc::new(move |id| {
        let _ = wake.send(id);
    }));
    let run = wf
        .workflow_start(json!({"definition_id":"adl.plan","wait":false}), "desktop")
        .unwrap();
    let id = run["workflow_id"].as_str().unwrap();
    assert_eq!(woken.try_recv().unwrap(), id);
    let delay = 150;
    let db = rusqlite::Connection::open(root.path().join("workflows/workflows.sqlite")).unwrap();
    let saved = json!({"cloud_backoff":{"generation":run["generation"],"retry_after_ms":clock.now_ms()+delay}});
    db.execute(
        "UPDATE workflows SET status='waiting',escalation=?2 WHERE workflow_id=?1",
        rusqlite::params![id, saved.to_string()],
    )
    .unwrap();
    assert_eq!(
        wf.workflow_status(json!({"workflow_id":id})).unwrap()["status"],
        "waiting"
    );
    clock.advance(delay);
    delayed_kicker(wf)(id.to_owned(), u64::try_from(delay).unwrap());
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(10), woken.recv())
            .await
            .unwrap()
            .as_deref(),
        Some(id)
    );
    assert_eq!(
        wf.workflow_status(json!({"workflow_id":id})).unwrap()["status"],
        "running"
    );
    assert!(!wf.resume_cloud_backoff(id).unwrap());
}

#[tokio::test]
async fn a_catalog_outage_reaches_the_peer_and_repository_workflow_callers() {
    use serde_json::json;
    let temp = tempfile::tempdir().unwrap();
    let root = StateRoot::open(temp.path()).unwrap();
    // The developer's prompt, as a home that downloaded the prompt store has one.
    let developer = root.path().join("templates/prompts/roles/developer");
    std::fs::create_dir_all(&developer).unwrap();
    std::fs::write(developer.join("_system.md"), "You are the developer.\n").unwrap();
    let mut cfg = DaemonConfig::new(root.clone());
    cfg.schedule_tick = None;
    cfg.workflow_ports_injected = true;
    let daemon = crate::start(cfg).await.unwrap();
    let workflows = daemon.state.workflows.as_ref().unwrap();
    let db = rusqlite::Connection::open(root.path().join("threads/threads.sqlite")).unwrap();
    db.execute_batch("ALTER TABLE projects RENAME TO offline_projects")
        .unwrap();
    let message = json!({"message_id":"msg1","from_project_id":"shop","from_computer":"Desktop","to_project_id":"billing","text":"Check totals"});
    let prompts = role_prompts(daemon.state.threads.as_ref().unwrap().clone());
    assert!(!prompts(None, "developer", "implement-feature")
        .unwrap()
        .is_empty());
    let missing = prompts(None, "missing-role", "implement-feature").unwrap_err();
    assert_eq!(
        missing.stable_code(),
        Some(tamma_threads::error::codes::PROMPT_NOT_FOUND)
    );
    let check = json!({"project_id":"billing","trigger":"chat-request"});
    for error in [
        workflows
            .orc_peer_receive(message.clone(), "desktop")
            .unwrap_err(),
        workflows
            .repo_hygiene_run(check.clone(), "desktop")
            .unwrap_err(),
    ] {
        assert_eq!(error.message, "internal thread store error");
    }
    workflows.set_project_folder(Arc::new(|_| Ok(None)));
    let caller = tamma_workflows::tools::ToolCaller::Person {
        project_id: "billing".into(),
        principal: "desktop".into(),
        confirmed: true,
    };
    let failure = workflows
        .builtin_tool_call(&caller, "issue.read", json!({"issue":"#7"}))
        .unwrap_err();
    assert_eq!(failure.message, "internal thread store error");
    db.execute_batch("ALTER TABLE offline_projects RENAME TO projects")
        .unwrap();
    assert_eq!(
        workflows
            .orc_peer_receive(message, "desktop")
            .unwrap_err()
            .code,
        tamma_core::ErrorCode::NotFound
    );
    let recovered = workflows.repo_hygiene_run(check, "desktop").unwrap();
    assert_eq!(recovered["skipped"], true);
    assert!(recovered["workflow_id"].is_null());
    daemon.shutdown().await;
}

#[test]
fn setup_events_for_legacy_worktrees_without_a_dependency_record_have_closed_values() {
    let payload = setup_payload("old-tree", tamma_git::SetupStatus::NoScript, None);
    assert_eq!(
        payload,
        serde_json::json!({"worktree_id":"old-tree","status":"no-script","deps":"none","ecosystem":"none","outcome":"not_needed"})
    );

    // Optional blocked hosts report only a count in events, never hostnames.
    let mut rec = tamma_git::DepsRecord::not_needed(tamma_git::Ecosystem::Npm);
    rec.outcome = tamma_git::DepsOutcome::Ready;
    rec.blocked_hosts.push(tamma_git::install_proxy::BlockedInstallHost {
        host: "optional-secret.corp.internal".into(),
        port: 443,
        reason: tamma_git::install_proxy::BlockedReason::HostNotAllowed,
        requester: Some("npm".into()),
    });
    let with_blocked = setup_payload("wt-opt", tamma_git::SetupStatus::NoScript, Some(&rec));
    assert_eq!(with_blocked["blocked_hosts_count"], 1);
    assert!(!with_blocked.to_string().contains("optional-secret"));
}

#[tokio::test]
async fn resolve_install_project_id_uses_workflow_project_not_parent_folder() {
    use serde_json::json;

    let temp = tempfile::tempdir().unwrap();
    let root = StateRoot::open(temp.path()).unwrap();
    let mut cfg = DaemonConfig::new(root);
    cfg.schedule_tick = None;
    cfg.workflow_ports_injected = true;
    let daemon = crate::start(cfg).await.unwrap();
    let wf = daemon.state.workflows.as_ref().unwrap();
    let threads = daemon.state.threads.as_ref().unwrap();

    // Create nested plain folders in a neutral temp root so `project.add` accepts both.
    let neutral = tamma_core::tool_path::neutral_temp_root().unwrap();
    let nested_tmp = tempfile::Builder::new()
        .prefix("tamma-nested-")
        .tempdir_in(neutral)
        .unwrap();
    let parent_dir = nested_tmp.path().join("workspace-parent");
    let child_dir = parent_dir.join("service-child");
    std::fs::create_dir_all(&child_dir).unwrap();

    let parent_res = threads
        .call(
            "project.add",
            "local-uid:1",
            json!({"path": parent_dir.to_string_lossy()}),
        )
        .unwrap();
    let parent_id = parent_res["project_id"].as_str().unwrap().to_owned();

    let child_res = threads
        .call(
            "project.add",
            "local-uid:1",
            json!({"path": child_dir.to_string_lossy()}),
        )
        .unwrap();
    let child_id = child_res["project_id"].as_str().unwrap().to_owned();

    // Add distinct hosts to parent vs child projects.
    wf.governance_install_hosts_add(
        json!({"host": "parent-only.example", "project_id": parent_id}),
        "local-uid:1",
    )
    .unwrap();
    wf.governance_install_hosts_add(
        json!({"host": "child-only.example", "project_id": child_id}),
        "local-uid:1",
    )
    .unwrap();

    // Start a workflow explicitly owned by `child_id` even if its folder sits inside `parent_dir`.
    let started = wf
        .workflow_start(
            json!({
                "definition_id": "adl.plan",
                "issue_id": "ISS-NESTED",
                "project_id": child_id,
                "repo_path": parent_dir.to_string_lossy(),
                "dry_run": true,
            }),
            "local-uid:1",
        )
        .unwrap();
    let workflow_id = started["workflow_id"].as_str().unwrap();

    // 1. Workflow's own project_id wins over folder matching!
    let resolved = resolve_install_project_id(
        wf,
        Some(threads),
        "wt-nested",
        workflow_id,
        &parent_dir,
    );
    assert_eq!(resolved.as_deref(), Some(child_id.as_str()));
    let hosts = wf.install_hosts_for_project(resolved.as_deref());
    assert!(hosts.iter().any(|h| h.host == "child-only.example"));
    assert!(!hosts.iter().any(|h| h.host == "parent-only.example"));

    // 2. Even without a workflow id, nested folder fallback picks the longest match (`child_id`).
    let fallback = resolve_install_project_id(wf, Some(threads), "wt-none", "", &child_dir);
    assert_eq!(fallback.as_deref(), Some(child_id.as_str()));

    daemon.shutdown().await;
}

#[tokio::test]
async fn a_panic_while_opening_the_context_store_leaves_it_unavailable() {
    let handle = open_context(|| panic!("context open blew up")).await;
    let warning = handle.warning().unwrap();
    assert!(
        warning.contains("opening the context store failed"),
        "{warning}"
    );
    assert!(matches!(
        handle.store(),
        Err(tamma_context::ContextError::Unavailable(_))
    ));
    // Health reports it like any other failure to open.
    let dir = tempfile::tempdir().unwrap();
    let root = StateRoot::open(dir.path()).unwrap();
    let store = Store::open(&root, Default::default()).unwrap();
    let inputs = crate::telemetry::HealthInputs {
        store: &store,
        native: None,
        context: Some(&handle),
    };
    let findings = HealthEngine::new(HealthConfig::default())
        .check(&inputs, false)
        .unwrap();
    assert!(findings
        .iter()
        .any(|f| f.code == "CONTEXT_STORE_UNAVAILABLE"));
}
