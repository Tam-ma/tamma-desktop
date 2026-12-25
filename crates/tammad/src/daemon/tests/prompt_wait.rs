use super::*;

/// The bridge from the threads' resolver to the workflows keeps what a download wait needs: the
/// code and the store keys, so a stage waits for those and nothing else. Anything else goes
/// through as before.
#[tokio::test]
async fn the_prompt_bridge_carries_a_download_waits_keys() {
    use serde_json::json;
    let temp = tempfile::tempdir().unwrap();
    let root = StateRoot::open(temp.path()).unwrap();
    let mut cfg = DaemonConfig::new(root.clone());
    cfg.schedule_tick = None;
    cfg.workflow_ports_injected = true;
    let daemon = crate::start(cfg).await.unwrap();
    let threads = daemon.state.threads.as_ref().unwrap().clone();
    // The live index's shape: the architect's entries listed, their files still downloading.
    threads.set_store_prompts(tamma_workflows::flow_store::LoadedPrompts {
        downloading: [
            "architect/plan-work".to_owned(),
            "architect/_system".to_owned(),
        ]
        .into(),
        seq: Some(96),
        listed: 403,
        ..Default::default()
    });
    let prompts = role_prompts(threads.clone());
    let err = prompts(None, "architect", "plan-work").unwrap_err();
    assert_eq!(err.stable_code(), Some("PROMPT.DOWNLOADING"));
    assert_eq!(err.code, tamma_core::ErrorCode::Conflict);
    assert_eq!(
        err.data.as_ref().unwrap()["keys"],
        json!(["architect/plan-work", "architect/_system"])
    );
    // A role that does not exist waits for nothing: not found, with no keys.
    let err = prompts(None, "missing-role", "plan-work").unwrap_err();
    assert_eq!(
        err.stable_code(),
        Some(tamma_threads::error::codes::PROMPT_NOT_FOUND)
    );
    assert_eq!(err.code, tamma_core::ErrorCode::Internal);
    assert!(err.data.as_ref().unwrap().get("keys").is_none());
    // With no store answering, nothing waits: what is here answers, or nothing does.
    threads.set_store_prompts(tamma_workflows::flow_store::LoadedPrompts {
        store_off: true,
        ..Default::default()
    });
    let err = prompts(None, "architect", "plan-work").unwrap_err();
    assert_eq!(
        err.stable_code(),
        Some(tamma_threads::error::codes::PROMPT_NOT_FOUND)
    );
}

/// A daemon with no prompt store (none is set up here) says so to the workflows as it starts,
/// and the threads behind the real bridge then answer a missing prompt `PROMPT.NOT_FOUND`:
/// nothing waits for a download that never comes.
#[tokio::test]
async fn a_daemon_with_no_prompt_store_answers_a_missing_prompt_not_found() {
    let temp = tempfile::tempdir().unwrap();
    let root = StateRoot::open(temp.path()).unwrap();
    let mut cfg = DaemonConfig::new(root.clone());
    cfg.schedule_tick = None;
    cfg.workflow_ports_injected = true;
    assert!(cfg.flow_store.is_none());
    let daemon = crate::start(cfg).await.unwrap();
    let wf = daemon.state.workflows.as_ref().unwrap().clone();
    let threads = daemon.state.threads.as_ref().unwrap().clone();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !threads.store_prompts().store_off {
        assert!(
            std::time::Instant::now() < deadline,
            "the store was never said to be off"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(wf.store_prompts().store_off);
    let err = role_prompts(threads)(None, "architect", "plan-work").unwrap_err();
    assert_eq!(
        err.stable_code(),
        Some(tamma_threads::error::codes::PROMPT_NOT_FOUND)
    );
    assert_eq!(err.code, tamma_core::ErrorCode::Internal);
    assert!(!wf.waits_for_prompts());
    // Review of #1124 (M4): no flow may still come either, so a person's start of a flow that
    // is not here is not kept: it says why, as before.
    assert!(wf.shared_flows().store_off);
    let ask = serde_json::json!({"flow_id": "sample.not.here", "project_id": "p",
                                 "trigger": "person-request"});
    let answer = wf.shared_flow_start(ask, "local:test").unwrap();
    assert_eq!(answer["skipped"], true, "reason: {}", answer["reason"]);
    assert!(answer.get("held").is_none(), "held: {}", answer["held"]);
}

/// A made-up store flow a person starts (`person-request`), for the kept starts below.
const KEPT_FLOW: &str = "sample.kept";

fn kept_flow() -> tamma_workflows::shared_flows::Loaded {
    let doc = serde_json::json!({
        "id": KEPT_FLOW,
        "version": "1.0.0",
        "requires": {"engine": ">=1"},
        "title": "Sample",
        "description": "A made-up flow for a test.",
        "triggers": {"person-request": {}},
        "stages": [{
            "kind": "action",
            "stage_id": "find",
            "action": "repos.find",
            "params": {
                "roots": ["."],
                "max_depth": 1,
                "skip": [],
                "skip_case": "platform",
                "descend_into_repos": false,
                "max_entries": 10,
                "deadline_ms": 100
            }
        }],
    });
    let loaded = tamma_workflows::shared_flows::load(&[(KEPT_FLOW, &doc.to_string())]);
    assert!(loaded.broken.is_empty(), "{:?}", loaded.broken);
    loaded
}

/// No flow index here yet: every flow may still come.
fn not_fetched() -> tamma_workflows::shared_flows::Loaded {
    tamma_workflows::shared_flows::Loaded {
        no_index: true,
        ..Default::default()
    }
}

/// The workflows of `root`, whose every project is `folder`.
fn kept_workflows(
    root: &StateRoot,
    store: &Store,
    folder: &std::path::Path,
) -> Arc<tamma_workflows::Workflows> {
    let config = tamma_workflows::WorkflowsConfig::for_state_root(
        root,
        tamma_core::agent_pids::AgentPidRegistry::new(),
    );
    let wf = tamma_workflows::Workflows::open(config, tamma_workflows::store_sink(store.clone()))
        .unwrap();
    let folder = folder.to_owned();
    wf.set_registered_project_folder(Arc::new(move |_| Ok(Some(folder.clone()))));
    Arc::new(wf)
}

/// Keeps a start of the sample flow that `principal` asked for.
fn keep_start(wf: &tamma_workflows::Workflows, principal: &str) {
    let ask = serde_json::json!({"flow_id": KEPT_FLOW, "project_id": "p",
                                 "trigger": "person-request"});
    let answer = wf.shared_flow_start(ask, principal).unwrap();
    assert_eq!(answer["held"], true, "reason: {}", answer["reason"]);
}

/// How many runs of the sample flow there are, how many starts are kept, and how many lines
/// about kept starts were said.
fn runs_kept_and_lines(wf: &tamma_workflows::Workflows) -> (i64, i64, i64) {
    runs_kept_and_lines_in(&wf.config().dir)
}

/// [`runs_kept_and_lines`] of the workflows whose folder is `dir`.
fn runs_kept_and_lines_in(dir: &std::path::Path) -> (i64, i64, i64) {
    let db = rusqlite::Connection::open(dir.join("workflows.sqlite")).unwrap();
    let count = |sql: &str| db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    (
        count("SELECT COUNT(*) FROM workflows WHERE definition_id = 'sample.kept'"),
        count("SELECT COUNT(*) FROM held_flow_starts"),
        count("SELECT COUNT(*) FROM orc_messages WHERE kind LIKE 'flows.held%'"),
    )
}

/// A Saqr host for `root` whose state is here (remote access was used before) and that is not
/// open yet, as at a daemon's start: a paired device's kept start waits for it to open.
async fn provisioned_host(root: &StateRoot, store: &Store) -> Arc<crate::ipc::SaqrHost> {
    let cfg = DaemonConfig::new(root.clone()).saqr_config();
    let first = crate::ipc::SaqrHost::new(cfg.clone(), store.clone());
    tokio::task::spawn_blocking(move || first.runtime().map(|_| ()))
        .await
        .unwrap()
        .unwrap();
    let host = Arc::new(crate::ipc::SaqrHost::new(cfg, store.clone()));
    assert!(host.provisioned() && host.opened().is_none());
    host
}

/// Review of #1124 (round 6, 3): a paired device's kept start whose flow came ends, saying
/// why, once remote access is known to be off: never set up on this computer, or its open
/// failed. Nothing is kept for a check that cannot come.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_devices_kept_start_ends_when_remote_access_is_off() {
    let temp = tempfile::tempdir().unwrap();
    let root = StateRoot::open(temp.path()).unwrap();
    let store = Store::open(&root, Default::default()).unwrap();
    let folder = temp.path().join("project");
    std::fs::create_dir_all(&folder).unwrap();
    let lines = |wf: &tamma_workflows::Workflows| {
        let db = rusqlite::Connection::open(wf.config().dir.join("workflows.sqlite")).unwrap();
        let mut stmt = db
            .prepare("SELECT kind FROM orc_messages WHERE kind LIKE 'flows.held%' ORDER BY rowid")
            .unwrap();
        let kinds = stmt.query_map([], |r| r.get::<_, String>(0)).unwrap();
        kinds.collect::<rusqlite::Result<Vec<_>>>().unwrap()
    };
    let ended = tamma_workflows::prompt_wait::HeldStartEnd::AskerUnknown.kind();
    let wire = |wf: &Arc<tamma_workflows::Workflows>, host: &Arc<crate::ipc::SaqrHost>| {
        wire_kept_starts(
            wf,
            host,
            Arc::new(|_: &tamma_saqr::Saqr, _: &str| -> tamma_saqr::Result<bool> { Ok(true) }),
            CancellationToken::new(),
            TaskTracker::new(),
        );
    };

    // Never set up here.
    let wf = kept_workflows(&root, &store, &folder);
    let host = Arc::new(crate::ipc::SaqrHost::new(
        DaemonConfig::new(root.clone()).saqr_config(),
        store.clone(),
    ));
    assert!(!host.provisioned());
    wire(&wf, &host);
    wf.set_shared_flows(not_fetched());
    keep_start(&wf, "device:d-1");
    wf.set_shared_flows(kept_flow());
    assert_eq!(runs_kept_and_lines(&wf), (0, 0, 1));
    assert_eq!(lines(&wf), [ended]);
    assert!(!wf.kept_start_waits_on_its_asker());

    // Set up, and its open failed (its state cannot be read).
    let other = tempfile::tempdir().unwrap();
    let root = StateRoot::open(other.path()).unwrap();
    let store = Store::open(&root, Default::default()).unwrap();
    let wf = kept_workflows(&root, &store, &folder);
    let cfg = DaemonConfig::new(root.clone()).saqr_config();
    std::fs::create_dir_all(&cfg.dir).unwrap();
    std::fs::write(cfg.dir.join("saqr.sqlite"), b"not a database").unwrap();
    let host = Arc::new(crate::ipc::SaqrHost::new(cfg, store.clone()));
    wire(&wf, &host);
    wf.set_shared_flows(not_fetched());
    keep_start(&wf, "device:d-1");
    wf.set_shared_flows(kept_flow());
    // Still opening (not tried yet): kept.
    assert_eq!(runs_kept_and_lines(&wf), (0, 1, 0));
    let opener = host.clone();
    let opened = tokio::task::spawn_blocking(move || opener.runtime().map(|_| ()))
        .await
        .unwrap();
    assert!(opened.is_err());
    wf.make_kept_starts();
    assert_eq!(runs_kept_and_lines(&wf), (0, 0, 1));
    assert_eq!(lines(&wf), [ended]);
    store.shutdown();
}

/// Opens `host`'s Saqr runtime, as remote access does, and waits for what that started.
async fn open_remote_access(host: &Arc<crate::ipc::SaqrHost>, kept_starts: &TaskTracker) {
    let opener = host.clone();
    tokio::task::spawn_blocking(move || opener.runtime().map(|_| ()))
        .await
        .unwrap()
        .unwrap();
    kept_starts.close();
    kept_starts.wait().await;
    kept_starts.reopen();
}

/// Review of #1124 (round 4 H1): remote access that opens before any flows were provided makes
/// no kept start: with no flows yet each would read as not offered and end. The start stays
/// kept, nothing is said, and the first flows make it, once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_access_opening_before_the_flows_come_makes_no_kept_start() {
    let temp = tempfile::tempdir().unwrap();
    let root = StateRoot::open(temp.path()).unwrap();
    let store = Store::open(&root, Default::default()).unwrap();
    let folder = temp.path().join("project");
    std::fs::create_dir_all(&folder).unwrap();
    // Kept before a restart.
    let before = kept_workflows(&root, &store, &folder);
    before.set_shared_flows(not_fetched());
    keep_start(&before, "local:test");
    drop(before);

    let wf = kept_workflows(&root, &store, &folder);
    let host = Arc::new(crate::ipc::SaqrHost::new(
        DaemonConfig::new(root.clone()).saqr_config(),
        store.clone(),
    ));
    let kept_starts = TaskTracker::new();
    wire_kept_starts(
        &wf,
        &host,
        Arc::new(|_: &tamma_saqr::Saqr, _: &str| -> tamma_saqr::Result<bool> { Ok(true) }),
        CancellationToken::new(),
        kept_starts.clone(),
    );
    open_remote_access(&host, &kept_starts).await;
    assert_eq!(runs_kept_and_lines(&wf), (0, 1, 0));

    wf.set_shared_flows(kept_flow());
    assert_eq!(runs_kept_and_lines(&wf), (1, 0, 0));
    store.shutdown();
}

/// Review of #1124 (round 4 M1): the daemon's wiring. A paired device's start is kept while
/// remote access is closed, also once its flow came (that cannot be told yet); remote access
/// opening makes it, once. Without the principal check it would run with remote access closed;
/// without the hook it would never run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_devices_kept_start_runs_once_remote_access_opens() {
    let temp = tempfile::tempdir().unwrap();
    let root = StateRoot::open(temp.path()).unwrap();
    let store = Store::open(&root, Default::default()).unwrap();
    let folder = temp.path().join("project");
    std::fs::create_dir_all(&folder).unwrap();
    let wf = kept_workflows(&root, &store, &folder);
    let host = provisioned_host(&root, &store).await;
    let kept_starts = TaskTracker::new();
    let asked: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    let seen = asked.clone();
    wire_kept_starts(
        &wf,
        &host,
        Arc::new(
            move |_: &tamma_saqr::Saqr, device: &str| -> tamma_saqr::Result<bool> {
                seen.lock().unwrap().push(device.to_owned());
                Ok(true)
            },
        ),
        CancellationToken::new(),
        kept_starts.clone(),
    );
    wf.set_shared_flows(not_fetched());
    keep_start(&wf, "device:d-1");
    wf.set_shared_flows(kept_flow());
    assert!(host.opened().is_none());
    assert_eq!(runs_kept_and_lines(&wf), (0, 1, 0));

    open_remote_access(&host, &kept_starts).await;
    assert_eq!(*asked.lock().unwrap(), ["d-1"]);
    assert_eq!(runs_kept_and_lines(&wf), (1, 0, 0));
    // Opened again, with a second hook (remote access being open, it runs as it is put in
    // place), and the flows again: nothing more.
    let again = asked.clone();
    wire_kept_starts(
        &wf,
        &host,
        Arc::new(
            move |_: &tamma_saqr::Saqr, device: &str| -> tamma_saqr::Result<bool> {
                again.lock().unwrap().push(device.to_owned());
                Ok(true)
            },
        ),
        CancellationToken::new(),
        kept_starts.clone(),
    );
    let ran = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = ran.clone();
    host.on_opened(Arc::new(move || {
        counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }));
    assert_eq!(ran.load(std::sync::atomic::Ordering::SeqCst), 1);
    open_remote_access(&host, &kept_starts).await;
    wf.set_shared_flows(kept_flow());
    assert_eq!(*asked.lock().unwrap(), ["d-1"]);
    assert_eq!(runs_kept_and_lines(&wf), (1, 0, 0));
    store.shutdown();
}

/// Review of #1124 (round 4 L1): once the daemon stops, remote access opening makes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_access_opening_after_shutdown_makes_no_kept_start() {
    let temp = tempfile::tempdir().unwrap();
    let root = StateRoot::open(temp.path()).unwrap();
    let store = Store::open(&root, Default::default()).unwrap();
    let folder = temp.path().join("project");
    std::fs::create_dir_all(&folder).unwrap();
    let wf = kept_workflows(&root, &store, &folder);
    let host = provisioned_host(&root, &store).await;
    let kept_starts = TaskTracker::new();
    let stop = CancellationToken::new();
    wire_kept_starts(
        &wf,
        &host,
        Arc::new(|_: &tamma_saqr::Saqr, _: &str| -> tamma_saqr::Result<bool> { Ok(true) }),
        stop.clone(),
        kept_starts.clone(),
    );
    wf.set_shared_flows(not_fetched());
    keep_start(&wf, "device:d-1");
    wf.set_shared_flows(kept_flow());
    stop.cancel();
    open_remote_access(&host, &kept_starts).await;
    assert_eq!(runs_kept_and_lines(&wf), (0, 1, 0));
    store.shutdown();
}

/// Review of #1124 (round 5 L1): remote access that opens once the workflows are gone (the
/// daemon stopping) makes nothing, and nothing panics.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_access_opening_after_the_workflows_are_gone_makes_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let root = StateRoot::open(temp.path()).unwrap();
    let store = Store::open(&root, Default::default()).unwrap();
    let folder = temp.path().join("project");
    std::fs::create_dir_all(&folder).unwrap();
    let wf = kept_workflows(&root, &store, &folder);
    let host = provisioned_host(&root, &store).await;
    let kept_starts = TaskTracker::new();
    wire_kept_starts(
        &wf,
        &host,
        Arc::new(|_: &tamma_saqr::Saqr, _: &str| -> tamma_saqr::Result<bool> { Ok(true) }),
        CancellationToken::new(),
        kept_starts.clone(),
    );
    wf.set_shared_flows(not_fetched());
    keep_start(&wf, "device:d-1");
    wf.set_shared_flows(kept_flow());
    let dir = wf.config().dir.clone();
    assert_eq!(runs_kept_and_lines_in(&dir), (0, 1, 0));
    drop(wf);
    open_remote_access(&host, &kept_starts).await;
    assert_eq!(runs_kept_and_lines_in(&dir), (0, 1, 0));
    store.shutdown();
}

/// A signed store folder (channel `production`) listing `prompts` (`(key, text)`) and no flow,
/// every file in place, and the key that trusts it.
fn signed_prompt_store(
    dir: &std::path::Path,
    prompts: &[(&str, &str)],
) -> (std::path::PathBuf, crate::flow_store::FlowStoreConfig) {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine as _;
    use ed25519_dalek::Signer as _;
    use sha2::Digest as _;
    let sha = |b: &[u8]| hex::encode(sha2::Sha256::digest(b));
    let root = dir.join("production");
    let seed = sha2::Sha256::digest(uuid::Uuid::new_v4().as_bytes());
    let key = ed25519_dalek::SigningKey::from_bytes(&seed.into());
    let mut listed = serde_json::json!({});
    for (k, text) in prompts {
        let path = format!("prompts/{k}/{}.md", sha(text.as_bytes()));
        listed[*k] = serde_json::json!({"path": path, "sha256": sha(text.as_bytes()),
                                        "size": text.len(), "version": 1});
        let file = root.join(&path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }
    let payload = serde_json::to_vec(&serde_json::json!({
        "schema": "tamma.flow-index.v1", "target": "desktop", "channel": "production",
        "seq": 1, "commit": "0", "flows": {}, "prompts": listed,
    }))
    .unwrap();
    let covered = [b"tamma-flow-index.v1\n".as_slice(), &payload].concat();
    let sig = URL_SAFE_NO_PAD.encode(key.sign(&covered).to_bytes());
    let index = serde_json::json!({
        "schema": "tamma.signed-flow-index.v1",
        "payload": URL_SAFE_NO_PAD.encode(payload),
        "signatures": [{"key_id": "test-a", "sig": sig}],
    });
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("index.json"), serde_json::to_vec(&index).unwrap()).unwrap();
    let config = crate::flow_store::FlowStoreConfig {
        address: root.to_string_lossy().into_owned(),
        keys: vec![tamma_workflows::flow_store::TrustedKey {
            key_id: "test-a".into(),
            public_key: key.verifying_key().to_bytes(),
        }],
        request_timeout: std::time::Duration::from_secs(10),
    };
    (root, config)
}

/// Waits (bounded) until `cond` holds.
async fn until(what: &str, cond: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !cond() {
        assert!(std::time::Instant::now() < deadline, "never: {what}");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// Review of #1124 (6): the whole path, real parts only: the daemon's flow store checks, the
/// threads' resolver behind the daemon's bridge, and the engine. A planning run whose prompt
/// file is not saved yet waits in the real threads; the check its wait starts brings the file,
/// the daemon publishes it (to the threads first, then the workflows, which release the run),
/// and the run goes on, on the store's text.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_planning_run_waits_in_the_real_threads_and_goes_on_when_the_daemon_publishes() {
    use serde_json::json;
    let temp = tempfile::tempdir().unwrap();
    let stage = tamma_workflows::role_prompts::stage_prompt("plan", false).unwrap();
    let (own, system) = (
        format!("{}/{}", stage.role, stage.action),
        format!("{}/_system", stage.role),
    );
    let own_text = "Plan the design, from the store.\n";
    let (store_root, store) = signed_prompt_store(
        &temp.path().join("store"),
        &[(&own, own_text), (&system, "You design systems.\n")],
    );
    // The own prompt's file is not there yet: the first check takes the index, not the file.
    let own_file = store_root.join(format!(
        "prompts/{own}/{}.md",
        hex::encode(<sha2::Sha256 as sha2::Digest>::digest(own_text.as_bytes()))
    ));
    std::fs::remove_file(&own_file).unwrap();

    let root = StateRoot::open(&temp.path().join("home")).unwrap();
    let agent = Arc::new(crate::store_smoke::Recorded::new(
        tamma_workflows::ports::ScriptedAgent::new(),
    ));
    let mut config = DaemonConfig::hermetic(root);
    config.flow_store = Some(store);
    config.schedule_tick = Some(std::time::Duration::from_secs(3600));
    config.inject_tamma_mcp = false;
    config.workflows.ports = tamma_workflows::Ports {
        agent: agent.clone(),
        ..tamma_workflows::Ports::with_agent_pids(tamma_core::agent_pids::AgentPidRegistry::new())
    };
    config.workflow_ports_injected = true;
    config.workflows.requirements.gate_work = false;
    config.workflows.fast_path = false;
    let daemon = crate::start(config).await.unwrap();
    let wf = daemon.state.workflows.as_ref().unwrap().clone();
    let threads = daemon.state.threads.as_ref().unwrap().clone();
    // The index is published in the middle of the first check, which then tries the prompt
    // files: the link is said only at its end, so the file is put in the store after that.
    until(
        "the first check ended, its prompt still downloading",
        || {
            let p = threads.store_prompts();
            p.seq.is_some() && p.downloading.contains(&own) && wf.prompt_store_link().is_some()
        },
    )
    .await;
    // The file is in the store now: only a check started by the run's wait brings it (the
    // next one by the clock is a minute or more away).
    std::fs::write(&own_file, own_text).unwrap();
    let put = std::time::Instant::now();

    let mut c = crate::Client::connect_with_user_session(
        daemon.endpoint(),
        "test",
        tamma_core::UserSessionAuth::Capability {
            secret: daemon.user_session_secret().to_owned(),
        },
    )
    .await
    .unwrap();
    let now = time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let ticks: Vec<serde_json::Value> = tamma_workflows::tutorial::STATEMENTS
        .iter()
        .map(|(screen, statement)| json!({"screen": screen, "statement": statement, "at": now}))
        .collect();
    c.call(
        "governance.tutorial.complete",
        json!({"version": tamma_workflows::tutorial::TUTORIAL_VERSION,
               "level": tamma_workflows::tutorial::levels_json()["dial"]["default"],
               "ticks": ticks}),
    )
    .await
    .unwrap();
    let repo = crate::store_smoke::make_repo(&temp.path().join("repo")).unwrap();
    let added = c.call("project.add", json!({"path": repo})).await.unwrap();
    // Still not saved when the run starts: its stage must wait for it.
    assert!(threads.store_prompts().downloading.contains(&own));
    let started = c
        .call(
            "workflow.start",
            json!({"definition_id": crate::store_smoke::DEFAULT_FLOW,
                   "project_id": added["project_id"], "repo_path": repo,
                   "issue_id": "WAIT-1", "title": "Add a greeting to the README",
                   "brief": "Add one line that greets the reader to README.md.",
                   "wait": false}),
        )
        .await
        .unwrap();
    let id = started["workflow_id"].as_str().unwrap().to_owned();
    until("the plan turn came, on the store's prompt", || {
        agent.calls().iter().any(|r| {
            r.role_prompt
                .as_deref()
                .is_some_and(|p| p.contains("Plan the design, from the store."))
        })
    })
    .await;
    assert!(
        put.elapsed() < std::time::Duration::from_secs(45),
        "the run's own wait started the check that brought the file"
    );
    // Published to the threads, then the workflows: neither waits for it any more.
    assert!(!threads.store_prompts().downloading.contains(&own));
    assert!(!wf.store_prompts().downloading.contains(&own));
    assert!(!wf.waits_for_prompts());
    let status = c
        .call("workflow.status", json!({"workflow_id": id}))
        .await
        .unwrap();
    assert_ne!(status["status"], "failed", "{status}");
    let _ = c
        .call(
            "workflow.cancel",
            json!({"workflow_id": id, "reason": "test done"}),
        )
        .await;
    daemon.shutdown().await;
}
