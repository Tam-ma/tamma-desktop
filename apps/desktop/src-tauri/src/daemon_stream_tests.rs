//! The framed daemon protocol and the bridge channel are the two observable ends of this test.
use super::*;
use tauri::Listener;
use tokio::io::{AsyncWriteExt, DuplexStream};

async fn write_frame(stream: &mut DuplexStream, frame: Value) {
    stream
        .write_all(&daemon_client::encode_frame(&serde_json::to_vec(&frame).unwrap()).unwrap())
        .await
        .unwrap();
}

async fn reply(stream: &mut DuplexStream, method: &str, params: Value, response: Value) {
    let bytes = daemon_client::read_frame(stream).await.unwrap().unwrap();
    let request: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(request["method"], method);
    assert_eq!(request["params"], params, "{method}");
    let mut frame = response;
    frame["jsonrpc"] = json!("2.0");
    frame["id"] = request["id"].clone();
    write_frame(stream, frame).await;
}

async fn page(stream: &mut DuplexStream, after: u64, next: u64, events: Value, more: bool) {
    reply(stream,"events.replay",json!({"after_seq":after.to_string(),"limit":daemon_client::REPLAY_WINDOW}),
        json!({"result":{"events":events,"next_after_seq":next.to_string(),"has_more":more,"head":"5003"}})).await;
}

fn listen(app: &tauri::AppHandle<tauri::test::MockRuntime>) -> std::sync::mpsc::Receiver<Value> {
    let (tx, rx) = std::sync::mpsc::channel();
    app.listen(crate::ipc::EVENT_CHANNEL, move |event| {
        tx.send(serde_json::from_str(event.payload()).unwrap())
            .unwrap();
    });
    rx
}

/// `reset` clears the webview projection (first page of a full hydration);
/// `replay` marks every page of that historical hydration so the webview
/// suppresses live-only side effects for page 2+ as well.
fn batch(events: Value, water: u64, reset: bool, replay: bool) -> Value {
    json!({"kind":"tammad.events","highWater":water.to_string(),"events":events,"reset":reset,"replay":replay})
}

#[tokio::test]
async fn socket_replay_and_notifications_drive_the_webview_projection() {
    let app = tauri::test::mock_app();
    let events = listen(app.handle());
    let (wire, mut peer) = tokio::io::duplex(16384);
    let (client, notes) = DaemonClient::over(wire);
    let server = tokio::spawn(async move {
        // Initial hydration is capped and only the first page clears the webview.
        reply(
            &mut peer,
            "daemon.status",
            json!({}),
            json!({"result":{"head":"5003"}}),
        )
        .await;
        reply(
            &mut peer,
            "events.bootstrap",
            json!({}),
            json!({"result":{"head":"5003","projects":[],"workflows":[]}}),
        )
        .await;
        page(&mut peer, 3, 5, json!([{"seq":"5"}]), true).await;
        page(&mut peer, 5, 6, json!([{"seq":"6"}]), false).await;
        reply(
            &mut peer,
            "events.subscribe",
            json!({"after_seq":"6"}),
            json!({"result":{"sync":{"mode":"delta","high_water":"7","events":[{"seq":"7"}]}}}),
        )
        .await;
        for (method, params) in [
            ("unrelated", json!({})),
            ("events.delta", json!({"high_water":"8","events":[]})),
            (
                "events.delta",
                json!({"high_water":"9","events":[{"seq":"9"}]}),
            ),
            ("events.error", json!({"error":{"message":"stream paused"}})),
            ("events.error", json!({})),
            ("events.reset", json!({})),
        ] {
            write_frame(
                &mut peer,
                json!({"jsonrpc":"2.0","method":method,"params":params}),
            )
            .await;
        }
        // An absent reset sequence resumes at the current cursor; a stalled page ends replay.
        page(&mut peer, 9, 9, json!([]), true).await;
        write_frame(
            &mut peer,
            json!({"jsonrpc":"2.0","method":"events.reset","params":{"after_seq":"2"}}),
        )
        .await;
        page(&mut peer, 2, 4, json!([{"seq":"4"}]), false).await;
        write_frame(
            &mut peer,
            json!({"jsonrpc":"2.0","method":"events.snapshot","params":{}}),
        )
        .await;
        reply(
            &mut peer,
            "daemon.status",
            json!({}),
            json!({"result":{"head":"2"}}),
        )
        .await;
        page(&mut peer, 0, 2, json!([{"seq":"2"}]), false).await;
    });
    tokio::time::timeout(
        Duration::from_secs(5),
        forward(app.handle().clone(), client, notes),
    )
    .await
    .unwrap();
    server.await.unwrap();
    let lost = |reason| json!({"kind":"tammad.connection","state":"disconnected","code":start_code::CONNECTION_LOST,"reason":reason});
    assert_eq!(
        events.try_iter().collect::<Vec<_>>(),
        vec![
            batch(json!([{"seq":"5"}]), 5, true, true),
            batch(json!([{"seq":"6"}]), 6, false, true),
            batch(json!([{"seq":"7"}]), 7, false, false),
            batch(json!([{"seq":"9"}]), 9, false, false),
            lost("stream paused"),
            lost("subscription failed"),
            batch(json!([]), 9, false, false),
            batch(json!([{"seq":"4"}]), 4, false, false),
            batch(json!([{"seq":"2"}]), 2, true, true),
        ]
    );
}

#[tokio::test]
async fn replay_or_subscription_failure_reaches_the_connection_indicator() {
    for fails_at_replay in [true, false] {
        let app = tauri::test::mock_app();
        let events = listen(app.handle());
        let (wire, mut peer) = tokio::io::duplex(8192);
        let (client, notes) = DaemonClient::over(wire);
        let server = tokio::spawn(async move {
            let failure = json!({"error":{"code":-32000,"message":"fixture refused"}});
            reply(&mut peer, "daemon.status", json!({}), failure.clone()).await;
            if fails_at_replay {
                reply(
                    &mut peer,
                    "events.replay",
                    json!({"after_seq":"0","limit":daemon_client::REPLAY_WINDOW}),
                    failure,
                )
                .await;
            } else {
                page(&mut peer, 0, 0, json!([]), false).await;
                reply(
                    &mut peer,
                    "events.subscribe",
                    json!({"after_seq":"0"}),
                    failure,
                )
                .await;
            }
        });
        forward(app.handle().clone(), client.clone(), notes).await;
        server.await.unwrap();
        // A failed hydrate/subscribe must close the client rather than leaving the socket open.
        tokio::time::timeout(Duration::from_secs(2), client.closed())
            .await
            .expect("client must close when forward fails");
        assert!(client.is_closed());
        if !fails_at_replay {
            assert_eq!(events.try_recv().unwrap(), batch(json!([]), 0, true, true));
        }
        let event = events.try_recv().unwrap();
        assert_eq!(event["state"], "disconnected");
        assert_eq!(event["code"], start_code::CONNECTION_LOST);
        assert!(event["reason"]
            .as_str()
            .unwrap()
            .contains("fixture refused"));
        assert!(events.try_recv().is_err());
    }
}

#[tokio::test]
async fn hydrate_past_5000_events_bootstraps_projects_and_open_workflows() {
    let app = tauri::test::mock_app();
    let events = listen(app.handle());
    let (wire, mut peer) = tokio::io::duplex(16_384);
    let (client, notes) = DaemonClient::over(wire);
    let head = HYDRATE_CAP + 500;
    let tail_start = head - HYDRATE_CAP;
    let server = tokio::spawn(async move {
        reply(
            &mut peer,
            "daemon.status",
            json!({}),
            json!({"result": {"head": head.to_string()}}),
        )
        .await;
        reply(
            &mut peer,
            "events.bootstrap",
            json!({}),
            json!({
                "result": {
                    "head": head.to_string(),
                    "projects": [
                        {
                            "id": "p-old",
                            "status": "registration_recorded",
                            "state": {
                                "projectId": "p-old",
                                "name": "Old Project",
                                "registered": true,
                                "repoPath": "/tmp/old-project",
                                "git": true
                            },
                            "updated_at": "2026-12-27T10:00:00Z"
                        },
                        {
                            "id": "p-removed",
                            "status": "registration_removed",
                            "state": { "projectId": "p-removed", "name": "Gone" },
                            "updated_at": "2026-12-27T10:05:00Z"
                        }
                    ],
                    "workflows": [
                        {
                            "id": "wf-waiting-old",
                            "status": "waiting",
                            "state": {
                                "project_id": "p-old",
                                "definition_id": "implement",
                                "title": "Waiting run"
                            },
                            "updated_at": "2026-12-27T10:10:00Z"
                        },
                        {
                            "id": "wf-status-ignore",
                            "status": "running",
                            "state": {
                                "project_id": "p-old",
                                "definition_id": "status-answer",
                                "title": "Status check"
                            },
                            "updated_at": "2026-12-27T10:11:00Z"
                        }
                    ]
                }
            }),
        )
        .await;
        page(
            &mut peer,
            tail_start,
            head,
            json!([{"seq": head.to_string(), "type": "DAEMON.HEALTH.HEALED", "payload": {}}]),
            false,
        )
        .await;
        reply(
            &mut peer,
            "events.subscribe",
            json!({"after_seq": head.to_string()}),
            json!({"result": {"sync": {"mode": "delta", "events": [], "head": head.to_string()}}}),
        )
        .await;
        drop(peer);
    });
    forward(app.handle().clone(), client, notes).await;
    server.await.unwrap();

    let first = events.try_recv().unwrap();
    assert_eq!(first["kind"], "tammad.events");
    assert_eq!(first["reset"], true);
    assert_eq!(first["replay"], true);
    let evs = first["events"].as_array().unwrap();
    assert!(evs
        .iter()
        .any(|e| e["type"] == "PROJECT.REGISTRATION.RECORDED"
            && e["payload"]["projectId"] == "p-old"
            && e["payload"]["name"] == "Old Project"));
    assert!(!evs.iter().any(|e| e["payload"]["projectId"] == "p-removed"));
    assert!(evs
        .iter()
        .any(|e| e["type"] == "WORKFLOW.RUN.STARTED"
            && e["payload"]["workflow_id"] == "wf-waiting-old"));
    assert!(evs
        .iter()
        .any(|e| e["type"] == "WORKFLOW.RUN.WAITING"
            && e["payload"]["workflow_id"] == "wf-waiting-old"));
    assert!(!evs
        .iter()
        .any(|e| e["payload"]["workflow_id"] == "wf-status-ignore"));
    assert!(evs.iter().any(|e| e["type"] == "DAEMON.HEALTH.HEALED"));
}

#[tokio::test]
async fn sync_modes_preserve_cursor_or_rebuild_from_replay() {
    let app = tauri::test::mock_app();
    let events = listen(app.handle());
    let (wire, mut peer) = tokio::io::duplex(8192);
    let (client, _) = DaemonClient::over(wire);
    for sync in [
        json!({"mode":"unknown"}),
        Value::Null,
        json!({"mode":"delta","high_water":"1"}),
    ] {
        assert_eq!(apply_sync(app.handle(), &client, &sync, 17).await, 17);
    }
    assert!(events.try_recv().is_err());
    let server = tokio::spawn(async move {
        reply(
            &mut peer,
            "daemon.status",
            json!({}),
            json!({"result":{"head":"1"}}),
        )
        .await;
        page(&mut peer, 0, 1, json!([{"seq":"1"}]), false).await;
    });
    assert_eq!(
        apply_sync(app.handle(), &client, &json!({"mode":"snapshot"}), 17).await,
        1
    );
    server.await.unwrap();
    assert_eq!(
        events.try_recv().unwrap(),
        batch(json!([{"seq":"1"}]), 1, true, true)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn attaching_and_reloading_replay_the_store_then_service_loss_updates_status() {
    let daemon = daemon_client::tests::mock::spawn("attach").await;
    std::fs::write(daemon.root.join("desktop-service"), "current").unwrap();
    let link = Arc::new(DaemonLink {
        seam: TestSeam {
            root: Some(daemon.root.clone()),
            ..Default::default()
        },
        ..Default::default()
    });
    let app = tauri::test::mock_app();
    let rx = listen(app.handle());
    let status = link.ensure_connected(app.handle()).await;
    assert_eq!(status.phase, LinkPhase::Connected);
    let expected = serde_json::to_value(status.daemon.unwrap()).unwrap();
    assert_eq!(expected["storeId"], "store-mock");
    assert_eq!(
        rx.try_recv().unwrap(),
        json!({"kind":"tammad.connection","state":"connected","daemon":expected})
    );
    for _ in 0..2 {
        assert_eq!(
            serde_json::to_value(link.attach(app.handle().clone()).await.unwrap()).unwrap(),
            expected
        );
        let snapshot = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(snapshot["kind"], "tammad.events");
        assert_eq!(snapshot["reset"], true);
        assert_eq!(snapshot["highWater"], "1");
        assert_eq!(snapshot["events"][0]["type"], "PROVIDER.QUOTA.RECOVERED");
    }
    let info = link.service_info().await;
    assert!(info.connected);
    let client = link.client().await.unwrap();
    client.shutdown().await.unwrap();
    let loss = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(loss["kind"], "tammad.connection");
    assert_eq!(loss["state"], "disconnected");
    assert_eq!(loss["code"], start_code::CONNECTION_LOST);
    let status = link.current().await;
    assert_eq!(status.phase, LinkPhase::Disconnected);
    assert_eq!(status.error_code, Some(start_code::CONNECTION_LOST));
    assert!(link.client().await.is_none());
    std::fs::remove_dir_all(daemon.root).unwrap();
}

#[tokio::test]
async fn a_replaced_connections_watchdog_keeps_the_new_connection_visible() {
    let app = tauri::test::mock_app();
    let events = listen(app.handle());
    let link = Arc::new(DaemonLink::default());
    let (old, old_server) = tokio::io::duplex(1024);
    let (new, _new_server) = tokio::io::duplex(1024);
    let old = DaemonClient::over(old).0;
    link.inner.lock().await.client = Some(old.clone());
    let watcher = link.spawn_watchdog(app.handle().clone(), old);
    link.inner.lock().await.client = Some(DaemonClient::over(new).0);
    drop(old_server);
    tokio::time::timeout(Duration::from_secs(5), watcher)
        .await
        .unwrap()
        .unwrap();
    assert!(link.current().await.connected);
    assert_eq!(events.try_iter().collect::<Vec<_>>(), Vec::<Value>::new());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_replaces_the_owned_process_and_keeps_its_committed_events() {
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;
    const SERVE: &str = "TAMMA_TEST_RESTART_CHILD";
    if std::env::var_os(SERVE).is_some() {
        // The launcher supplies the ordinary sidecar arguments and a new session on stdin.
        let home = PathBuf::from(std::env::var_os("TAMMA_HOME").unwrap());
        let mut raw = String::new();
        std::io::stdin().take(512).read_to_string(&mut raw).unwrap();
        let secret = tammad::UserSessionSecret::from_raw(&raw).unwrap();
        // Serve the real store and protocol as soon as the endpoint is published.
        // Full daemon startup also initializes provider discovery and OS integrations.
        use tammad::ipc::router::{serve_connection, ServerState};
        use tammad::ipc::transport::Listener;
        use tammad::lock::{InstanceLock, PidInfo};
        let root = tamma_core::StateRoot::open(&home).unwrap();
        let mut lock = InstanceLock::acquire(&root).unwrap();
        let store = tamma_store::Store::open(&root, Default::default()).unwrap();
        let mut listener = Listener::bind(&root).unwrap();
        let mut state = ServerState::new(store, root, Default::default(), Duration::from_secs(5));
        state.user_session_secret = secret;
        state.desktop_child = true;
        let state = Arc::new(state);
        let info = PidInfo {
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").into(),
            protocol: tamma_core::PROTOCOL_VERSION,
            endpoint: listener.endpoint().to_owned(),
            store_id: state.store.store_id().to_owned(),
            started_at: tamma_core::now_rfc3339(),
        };
        lock.publish(&info).unwrap();
        let mut connections = tokio::task::JoinSet::new();
        let deadline = tokio::time::sleep(Duration::from_secs(60));
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                _ = &mut deadline => panic!("test sidecar was not drained"),
                _ = state.shutdown.cancelled() => break,
                accepted = listener.accept() => {
                    let (stream, peer) = accepted.unwrap();
                    connections.spawn(serve_connection(state.clone(), stream, peer));
                }
            }
        }
        while let Some(done) = connections.join_next().await {
            done.unwrap();
        }
        state.store.shutdown();
        listener.cleanup();
        lock.release();
        return;
    }
    let temp = tempfile::tempdir_in("/tmp").unwrap();
    let sidecar = temp.path().join("tammad");
    std::fs::write(&sidecar,r#"#!/bin/sh
[ "$#" = 7 ] && [ "$1" = run ] && [ "$2" = --desktop-child ] &&
[ "$3" = --user-session-stdin ] && [ "$4" = --home ] && [ "$6" = --consent-executable ] || exit 64
export HOME="$5" TAMMA_HOME="$5" TAMMA_TEST_RESTART_CHILD=1 TAMMA_TEST_NO_OS_KEYCHAIN=1 TAMMA_CONNECTORS_OFFLINE=1
exec "$7" --exact daemon_link::stream_tests::restart_replaces_the_owned_process_and_keeps_its_committed_events --nocapture
"#).unwrap();
    std::fs::set_permissions(&sidecar, std::fs::Permissions::from_mode(0o700)).unwrap();
    let root = temp.path().join("state");
    let link = Arc::new(DaemonLink {
        seam: TestSeam {
            root: Some(root.clone()),
            tammad: Some(sidecar),
            startup_wait: Some(Duration::from_secs(30)),
            ..Default::default()
        },
        ..Default::default()
    });
    let app = tauri::test::mock_app();
    let first = link.ensure_connected(app.handle()).await;
    let first = first
        .daemon
        .unwrap_or_else(|| panic!("startup: {:?}", first.reason));
    assert!(first.user_session_verified);
    let before = link
        .submit(completed_event("desk", true).unwrap())
        .await
        .unwrap();
    assert_eq!(before.state, ReceiptState::Committed);
    // The first dial can land between the sidecar binding its socket and publishing
    // `daemon.pid`, so its `DaemonInfo.pid` may be empty. Read the published pid instead:
    // the event above committed, so the sidecar is past `publish`.
    let first_pid = tammad::lock::read_pid_info(&tamma_core::StateRoot::open(&root).unwrap())
        .expect("the first daemon published its pid")
        .pid;
    let restarted = link.restart_owned(app.handle(), true).await.unwrap();
    let RestartOutcome::Restarted { daemon: second } = restarted else {
        panic!("confirmed restart asked again")
    };
    assert!(second.user_session_verified);
    assert_ne!(Some(first_pid), second.pid);
    assert_eq!(first.store_id, second.store_id);
    let client = link.client().await.unwrap();
    let events = client
        .replay(0, daemon_client::REPLAY_WINDOW)
        .await
        .unwrap()
        .events;
    let saved = events
        .iter()
        .find(|e| e["command_id"] == before.command_id)
        .expect("event from first daemon");
    assert_eq!(saved["payload"]["projectId"], "desk");
    assert_eq!(saved["payload"]["completed"], true);
    assert_eq!(link.quit(true).await, None);
    assert!(client.is_closed());
}

#[test]
fn sidecar_discovery_and_launch_errors_select_the_settings_repair_message() {
    let test = "daemon_link::stream_tests::sidecar_discovery_and_launch_errors_select_the_settings_repair_message";
    if crate::daemon_ops::daemon_op_cases::run_beside_sidecar(test) {
        return;
    }
    let bundle = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .to_owned();
    let root = PathBuf::from(std::env::var_os("TAMMA_HOME").unwrap());
    let secret = UserSessionSecret::generate();
    assert!(!format!("{secret:?}").contains(secret.as_str()));
    assert!(find_tammad_binary().is_none());
    let missing = spawn_tammad(&root, &secret).unwrap_err();
    assert_eq!(missing.code, start_code::MISSING_PART);
    let path = PathBuf::from(std::env::var_os("PATH").unwrap()).join("tammad");
    let triple = bundle.join("tammad-fixture-target");
    let direct = bundle.join("tammad");
    for candidate in [&path, &triple, &direct] {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(
            candidate,
            format!("#!{}\n", bundle.join("missing-interpreter").display()),
        )
        .unwrap();
        std::fs::set_permissions(candidate, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(find_tammad_binary().as_ref(), Some(candidate));
    }
    let failed = spawn_tammad(&root, &secret).unwrap_err();
    assert_eq!(failed.code, start_code::LAUNCH_FAILED);
    assert!(!failed.to_string().contains(bundle.to_str().unwrap()));
}

#[test]
fn discovery_falls_back_to_the_executable_daemon_if_the_bundle_contains_only_debug_metadata() {
    use std::os::unix::fs::PermissionsExt;
    let test = "daemon_link::stream_tests::discovery_falls_back_to_the_executable_daemon_if_the_bundle_contains_only_debug_metadata";
    if crate::daemon_ops::daemon_op_cases::run_beside_sidecar(test) {
        return;
    }
    let exe = std::env::current_exe().unwrap();
    let metadata = exe.parent().unwrap().join("tammad-fixture-target.d");
    std::fs::write(&metadata, "build dependency metadata").unwrap();
    let daemon = PathBuf::from(std::env::var_os("PATH").unwrap()).join("tammad");
    std::fs::write(&daemon, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&daemon, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(find_tammad_binary(), Some(daemon));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn automatic_recovery_rebuilds_the_projection_and_the_ready_lifecycle() {
    use crate::lifecycle::LifecycleState;
    use tauri::Manager;
    let daemon = daemon_client::tests::mock::spawn("recover").await;
    let link = Arc::new(DaemonLink {
        seam: TestSeam {
            root: Some(daemon.root.clone()),
            ..Default::default()
        },
        ..Default::default()
    });
    let app = tauri::test::mock_app();
    app.manage(BridgeState::default());
    let rx = listen(app.handle());
    assert!(
        !link
            .restart_after_loss(app.handle(), link.recovery().generation)
            .await
    );
    assert_eq!(
        app.state::<BridgeState>().lifecycle(),
        LifecycleState::Ready
    );
    let mut snapshots = Vec::new();
    while snapshots.len() < 4 {
        snapshots.push(rx.recv_timeout(Duration::from_secs(5)).unwrap());
    }
    assert_eq!(
        snapshots[0],
        json!({"kind":"shell.lifecycle","state":"connecting"})
    );
    assert_eq!(snapshots[1]["state"], "connected");
    assert_eq!(
        snapshots[2],
        json!({"kind":"shell.lifecycle","state":"ready"})
    );
    assert_eq!(snapshots[3]["reset"], true);
    assert_eq!(snapshots[3]["events"][0]["seq"], "1");
    link.client().await.unwrap().shutdown().await.unwrap();
    std::fs::remove_dir_all(daemon.root).unwrap();
}

#[tokio::test]
async fn exhausted_recovery_exposes_stopped_as_both_an_event_and_a_status() {
    let link = Arc::new(DaemonLink::default());
    let app = tauri::test::mock_app();
    let rx = listen(app.handle());
    {
        let mut state = link.inner.lock().await;
        for _ in 0..RESTART_LIMIT {
            assert!(state
                .restart_policy
                .next(std::time::Instant::now())
                .is_some());
        }
    }
    link.recover(app.handle().clone(), link.recovery().generation)
        .await;
    assert_eq!(
        rx.try_recv().unwrap(),
        json!({"kind":"tammad.connection","state":"disconnected","reason":"Tamma stopped","code":start_code::STOPPED})
    );
    let status = link.current().await;
    assert_eq!(status.phase, LinkPhase::Stopped);
    assert_eq!(status.error_code, Some(start_code::STOPPED));
}

#[tokio::test]
async fn an_unacknowledged_shutdown_keeps_the_update_pending_for_retry() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let link = DaemonLink::default();
    let (wire, mut peer) = tokio::io::duplex(4096);
    {
        let mut state = link.inner.lock().await;
        state.client = Some(DaemonClient::over(wire).0);
        state.owned_instance = Some("fixture".into());
    }
    let server = tokio::spawn(async move {
        reply(
            &mut peer,
            "daemon.shutdown",
            json!({}),
            json!({"result":{"draining":false}}),
        )
        .await;
    });
    let installed = AtomicBool::new(false);
    assert!(link
        .install_when_ready(true, || {
            installed.store(true, Ordering::SeqCst);
            Ok(())
        })
        .await
        .is_err());
    server.await.unwrap();
    assert!(!installed.load(Ordering::SeqCst));
    assert!(!link.installing());
    assert!(!link.inner.lock().await.exiting);
}

#[tokio::test]
async fn external_links_use_the_pending_sign_in_origin_from_the_connected_daemon() {
    use crate::external::{open_with, ExternalError, ExternalTarget};
    let link = DaemonLink::default();
    let (wire, mut peer) = tokio::io::duplex(4096);
    link.inner.lock().await.client = Some(DaemonClient::over(wire).0);
    let server = tokio::spawn(async move {
        for status in ["pending", "complete"] {
            reply(&mut peer,"brain.status",json!({}),json!({"result":{"active_login":{"status":status,"verification_uri":"https://identity.example.invalid/device"}}})).await;
        }
        reply(
            &mut peer,
            "brain.status",
            json!({}),
            json!({"error":{"code":-32000,"message":"not available"}}),
        )
        .await;
    });
    let target = ExternalTarget::Url {
        url: "https://identity.example.invalid/device?a=1,2".into(),
    };
    let (tx, rx) = std::sync::mpsc::channel();
    for expected in [
        Ok(()),
        Err(ExternalError::OriginNotAllowed),
        Err(ExternalError::OriginNotAllowed),
    ] {
        assert_eq!(
            open_with(
                &target,
                &link,
                |arg| {
                    tx.send(arg).unwrap();
                    Ok(())
                },
                || panic!("browser link sent to simulator")
            )
            .await,
            expected
        );
    }
    server.await.unwrap();
    assert_eq!(
        rx.try_iter().collect::<Vec<_>>(),
        vec!["https://identity.example.invalid/device?a=1%2C2"]
    );
    let known = ExternalTarget::Url {
        url: "https://github.com/example".into(),
    };
    assert_eq!(
        open_with(
            &known,
            &link,
            |_| Err(std::io::Error::other("fixture")),
            || panic!("not a simulator")
        )
        .await,
        Err(ExternalError::LaunchFailed)
    );
    let result = open_with(
        &ExternalTarget::Simulator,
        &link,
        |_| panic!("simulator sent to browser"),
        || Ok(()),
    )
    .await;
    assert_eq!(
        result,
        if cfg!(target_os = "macos") {
            Ok(())
        } else {
            Err(ExternalError::Unsupported)
        }
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn background_notifications_send_event_identity_and_respect_quiet_decisions() {
    use tauri::Manager;
    struct Notices(std::sync::mpsc::Sender<(String, String)>);
    fn collect(app: tauri::AppHandle<tauri::test::MockRuntime>, id: String, body: String) {
        app.state::<Notices>().0.send((id, body)).unwrap();
    }
    let link = Arc::new(DaemonLink::default());
    let (wire, mut peer) = tokio::io::duplex(4096);
    link.inner.lock().await.client = Some(DaemonClient::over(wire).0);
    let app = tauri::test::mock_app();
    app.manage(link);
    let (tx, rx) = std::sync::mpsc::channel();
    app.manage(Notices(tx));
    let done = json!({"type":"THREAD.TURN.COMPLETED","event_id":"e12","seq":"12","payload":{"threadId":"done"}});
    let approval = json!({"type":"THREAD.STATE.CHANGED","event_id":"e13","seq":"13","payload":{"threadId":"waiting","to":"waiting_for_approval"}});
    // Process each decision before enqueuing the next notice, so the test is independent of scheduling.
    for (event, id, seq) in [(done, "e12", "12"), (approval, "e13", "13")] {
        crate::notifications::background_events_with(app.handle(), &[event], 11, |_| true, collect);
        reply(
            &mut peer,
            "notification.decide",
            json!({"event_id":id,"seq":seq}),
            json!({"result":{"action":"quiet"}}),
        )
        .await;
    }
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        ("waiting".into(), "An agent needs your decision".into())
    );
    let failed = json!({"type":"WORKFLOW.STAGE.FAILED","event_id":"e14","seq":"14","payload":{"workflow_id":"wf","stage_id":"build"}});
    crate::notifications::background_events_with(app.handle(), &[failed], 13, |_| true, collect);
    reply(
        &mut peer,
        "notification.decide",
        json!({"event_id":"e14","seq":"14"}),
        json!({"error":{"code":-32000,"message":"unavailable"}}),
    )
    .await;
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        (
            "wf:build".into(),
            "A workflow stage failed. (WORKFLOW.STAGE.FAILED)".into()
        )
    );
    assert!(rx.try_recv().is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn autostart_keeps_an_unrecorded_service_and_leaves_it_running_on_quit() {
    use std::sync::atomic::Ordering;
    let daemon = daemon_client::tests::mock::spawn("unrecorded").await;
    let link = Arc::new(DaemonLink {
        seam: TestSeam {
            root: Some(daemon.root.clone()),
            tammad: Some(daemon.root.join("missing-sidecar")),
            ..Default::default()
        },
        ..Default::default()
    });
    let app = tauri::test::mock_app();
    let status = link.ensure_connected(app.handle()).await;
    assert!(status.connected);
    assert!(!status.daemon.unwrap().user_session_verified);
    assert_eq!(link.quit(true).await, None);
    assert!(!daemon.shutdown_seen.load(Ordering::SeqCst));
    let (_, client, _) = DaemonLink::try_dial_once(&daemon.root, CONNECT_TIMEOUT, None)
        .await
        .unwrap();
    assert_eq!(client.status().await.unwrap()["instance_id"], "current");
    client.shutdown().await.unwrap();
    std::fs::remove_dir_all(daemon.root).unwrap();
}

#[test]
fn legacy_service_needs_a_known_pid_before_treating_its_launcher_as_gone() {
    let temp = tempfile::tempdir().unwrap();
    for status in [
        json!({}),
        json!({"pid":"none"}),
        json!({"pid":u64::MAX}),
        json!({"pid":u32::MAX}),
    ] {
        assert!(!daemon_service::legacy_app_gone(temp.path(), &status));
    }
    // A normal test subprocess, launched by this test runner, has no Tamma GUI parent.
    const CHILD: &str = "TAMMA_TEST_LEGACY_PARENT";
    if std::env::var_os(CHILD).is_some() {
        assert!(daemon_service::legacy_app_gone(
            temp.path(),
            &json!({"pid":std::process::id()})
        ));
        return;
    }
    let out=std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact","daemon_link::stream_tests::legacy_service_needs_a_known_pid_before_treating_its_launcher_as_gone"])
        .env(CHILD,"1").output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"));
}

#[tokio::test]
async fn anonymous_handshake_caches_only_an_ack_with_a_valid_replay_cursor() {
    let (wire, mut peer) = tokio::io::duplex(4096);
    let (client, _notes) = DaemonClient::over(wire);
    let server = tokio::spawn(async move {
        for head in [json!(false), json!("9007199254741001")] {
            reply(&mut peer, "daemon.hello", json!({"protocol":{"major":1,"minor":0},
                "client":{"name":"tamma-desktop","version":"fixture"},"encodings":["json"],"features":[]}),
                json!({"result":{"protocol":{"major":1,"minor":0},"server":{"name":"tammad","version":"fixture"},"encoding":"json","store_id":"test-store","head":head}})).await;
        }
    });
    let bad = client.hello("fixture").await.unwrap_err();
    assert!(matches!(bad, ClientError::Json(_)));
    assert!(client.ack().is_none());
    let ack = client.hello("fixture").await.unwrap();
    assert_eq!(ack.head, 9_007_199_254_741_001);
    assert!(!ack.user_session_verified);
    assert_eq!(client.ack().as_ref(), Some(&ack));
    server.await.unwrap();
}

#[tokio::test]
async fn a_live_transport_blocks_recovery_and_attach_waits_for_hello() {
    let app = tauri::test::mock_app();
    let events = listen(app.handle());
    let link = Arc::new(DaemonLink::default());
    let (wire, _peer) = tokio::io::duplex(1024);
    link.inner.lock().await.client = Some(DaemonClient::over(wire).0);
    let generation = link.recovery().generation;
    let plan = link.plan_restart(
        &mut *link.inner.lock().await,
        generation,
        std::time::Instant::now(),
    );
    assert!(matches!(plan, RestartPlan::Skip));
    assert!(!link.restart_after_loss(app.handle(), generation).await);
    let error = link.attach(app.handle().clone()).await.unwrap_err();
    assert_eq!(
        (error.code.as_str(), error.message.as_str()),
        ("DAEMON.NOT_CONNECTED", "Tamma is still connecting")
    );
    assert!(events.try_recv().is_err());
}

#[tokio::test]
async fn startup_and_restart_report_the_refused_data_directory() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir_in("/tmp").unwrap();
    let root = temp.path().join("state");
    let bin = temp.path().join("refusing-service");
    std::fs::write(
        &bin,
        "#!/bin/sh\nprintf 'permission denied: %s\\n' \"$5\" >&2\nexit 13\n",
    )
    .unwrap();
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
    let link = Arc::new(DaemonLink {
        seam: TestSeam {
            root: Some(root.clone()),
            tammad: Some(bin),
            ..Default::default()
        },
        ..Default::default()
    });
    let app = tauri::test::mock_app();
    let initial = link.ensure_connected(app.handle()).await;
    assert_eq!(
        initial.error_code,
        Some(start_code::FOLDER_ACCESS),
        "{initial:?}"
    );
    assert_eq!(initial.error_folder.as_deref(), root.to_str());
    let restart = link.restart_owned(app.handle(), true).await.unwrap_err();
    assert_eq!(restart.code, "DAEMON.RESTART_FAILED");
    let after = link.current().await;
    assert_eq!(after.error_code, initial.error_code);
    assert_eq!(after.error_folder, initial.error_folder);
}

#[test]
fn invalid_state_home_is_reported_before_dialing_or_restarting() {
    let test =
        "daemon_link::stream_tests::invalid_state_home_is_reported_before_dialing_or_restarting";
    if crate::daemon_ops::daemon_op_cases::run_in_fixture(test) {
        return;
    }
    std::env::set_var("TAMMA_HOME", "relative-state");
    let link = Arc::new(DaemonLink::default());
    let app = tauri::test::mock_app();
    tauri::async_runtime::block_on(async {
        let status = link.ensure_connected(app.handle()).await;
        assert_eq!(status.error_code, Some(start_code::BAD_HOME));
        let restart = link.restart_owned(app.handle(), true).await.unwrap_err();
        assert_eq!(restart.code, "DAEMON.BAD_HOME");
        assert!(!status.connected);
    });
}

#[tokio::test]
async fn a_recorded_legacy_service_is_retired_before_attempting_its_replacement() {
    let daemon = daemon_client::tests::mock::spawn("legacy-retire").await;
    // This fixture's status identifies an older daemon whose parent is gone. Its shutdown
    // releases the connection and there is no state lock or real process to terminate.
    std::fs::write(daemon.root.join("desktop-service"), "current").unwrap();
    let link = Arc::new(DaemonLink {
        seam: TestSeam {
            root: Some(daemon.root.clone()),
            tammad: Some(daemon.root.join("absent")),
            ..Default::default()
        },
        ..Default::default()
    });
    let app = tauri::test::mock_app();
    let status = link.ensure_connected(app.handle()).await;
    assert!(daemon
        .shutdown_seen
        .load(std::sync::atomic::Ordering::SeqCst));
    assert!(!status.connected);
    assert_eq!(status.error_code, Some(start_code::LAUNCH_FAILED));
    std::fs::remove_dir_all(daemon.root).unwrap();
}

#[tokio::test]
async fn a_refused_local_operation_returns_before_a_daemon_frame_is_sent() {
    let (wire, mut peer) = tokio::io::duplex(1024);
    let (client, _notes) = DaemonClient::over(wire);
    let op = serde_json::from_value(json!({"op":"provider_detect"})).unwrap();
    let error = crate::daemon_ops::execute_with_client(&client, &op)
        .await
        .unwrap_err();
    assert_eq!(error.code, "DAEMON_OP.INVALID");
    assert!(error.message.contains("pass instance_id or driver"));
    use std::task::{Context, Poll, Waker};
    use tokio::io::AsyncReadExt;
    let mut byte = [0u8];
    let mut read = std::pin::pin!(peer.read(&mut byte));
    assert!(matches!(
        std::future::Future::poll(read.as_mut(), &mut Context::from_waker(Waker::noop())),
        Poll::Pending
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn different_version_idle_service_is_shut_down_cleanly_instead_of_attaching() {
    use std::sync::atomic::Ordering;
    let daemon = daemon_client::tests::mock::spawn_version("old-idle", "0.1.26").await;
    let link = Arc::new(DaemonLink {
        seam: TestSeam {
            root: Some(daemon.root.clone()),
            tammad: Some(daemon.root.join("missing-sidecar")),
            ..Default::default()
        },
        ..Default::default()
    });
    let app = tauri::test::mock_app();
    let status = link.ensure_connected(app.handle()).await;
    // Idle older service was asked to shut down cleanly and we did not attach to it.
    assert!(daemon.shutdown_seen.load(Ordering::SeqCst));
    assert!(!status.connected);
    // Tried to launch its own replacement (missing-sidecar fails with LAUNCH_FAILED).
    assert_eq!(status.error_code, Some(start_code::LAUNCH_FAILED));
    std::fs::remove_dir_all(daemon.root).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn different_version_busy_service_is_never_shut_down_or_silently_attached() {
    use std::sync::atomic::Ordering;
    let daemon = daemon_client::tests::mock::spawn_version("old-busy", "0.1.26").await;
    daemon.activity.store(1, Ordering::SeqCst);
    let link = Arc::new(DaemonLink {
        seam: TestSeam {
            root: Some(daemon.root.clone()),
            tammad: Some(daemon.root.join("missing-sidecar")),
            ..Default::default()
        },
        ..Default::default()
    });
    let app = tauri::test::mock_app();
    let status = link.ensure_connected(app.handle()).await;
    assert!(!daemon.shutdown_seen.load(Ordering::SeqCst));
    assert!(!status.connected);
    assert_eq!(status.error_code, Some(start_code::OLD_SERVICE_BUSY));
    std::fs::remove_dir_all(daemon.root).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn different_version_service_without_activity_call_reports_manual_steps() {
    use std::sync::atomic::Ordering;
    let daemon =
        daemon_client::tests::mock::spawn_version_without_activity("old-no-act", "0.1.26").await;
    let link = Arc::new(DaemonLink {
        seam: TestSeam {
            root: Some(daemon.root.clone()),
            tammad: Some(daemon.root.join("missing-sidecar")),
            ..Default::default()
        },
        ..Default::default()
    });
    let app = tauri::test::mock_app();
    let status = link.ensure_connected(app.handle()).await;
    assert!(!daemon.shutdown_seen.load(Ordering::SeqCst));
    assert!(!status.connected);
    assert_eq!(status.error_code, Some(start_code::OLD_SERVICE_MANUAL));
    std::fs::remove_dir_all(daemon.root).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn different_version_idle_service_is_not_stopped_when_autospawn_is_disabled() {
    use std::sync::atomic::Ordering;
    let daemon = daemon_client::tests::mock::spawn_version("old-no-autospawn", "0.1.26").await;
    let link = Arc::new(DaemonLink {
        seam: TestSeam {
            root: Some(daemon.root.clone()),
            tammad: None,
            ..Default::default()
        },
        ..Default::default()
    });
    let app = tauri::test::mock_app();
    let status = link.ensure_connected(app.handle()).await;
    assert!(!daemon.shutdown_seen.load(Ordering::SeqCst));
    assert!(!status.connected);
    assert_eq!(status.error_code, Some(start_code::OLD_SERVICE_MANUAL));
    std::fs::remove_dir_all(daemon.root).unwrap();
}
