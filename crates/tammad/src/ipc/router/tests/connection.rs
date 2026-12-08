use super::*;
use crate::ipc::UserSessionKind;
use tamma_core::PrincipalId;

#[tokio::test]
async fn subscription_limits_and_invalid_attachments_return_errors_on_the_requesting_connection() {
    let dir = tempfile::tempdir().unwrap();
    let root = StateRoot::open(dir.path()).unwrap();
    let store = Store::open(&root, Default::default()).unwrap();
    let state = Arc::new(ServerState::new(
        store,
        root,
        Default::default(),
        Duration::from_secs(1),
    ));
    state.extra_agent_pids.lock().unwrap().insert(42);
    crate::test_support::poison(&state.extra_agent_pids);
    assert!(state.extra_agent_pids_snapshot().contains(&42));

    let (send, mut frames) = mpsc::channel(8);
    let mut c = Conn {
        state,
        peer: Peer {
            principal: PrincipalId::local_user("fixture"),
            pid: None,
            consent_surface: false,
            user_session: UserSessionKind::DesktopCapability,
        },
        out: Outbox(send),
        cancel: Default::default(),
        inflight: Arc::new(Semaphore::new(MAX_INFLIGHT)),
        subscriptions: Default::default(),
        attachments: Default::default(),
        conn_id: 1,
        negotiated: true,
    };
    c.attach(json!(1), None);
    c.subscribe(
        json!(2),
        Some(json!({"types":vec!["THREAD.STATE.CHANGED";65]})),
    );
    {
        let mut subscriptions = c.subscriptions.lock().unwrap();
        for id in 1..=MAX_SUBSCRIPTIONS {
            subscriptions.insert(id as u64, c.cancel.child_token());
        }
    }
    crate::test_support::poison(&c.subscriptions);
    c.subscribe(json!(3), None);
    // A full registry refuses a new attachment even after the previous holder failed.
    let terminal = c
        .state
        .pty
        .spawn(
            dir.path().to_owned(),
            tamma_pty::SpawnRequest {
                #[cfg(unix)]
                argv: Some(vec!["/bin/cat".into()]),
                #[cfg(windows)]
                argv: Some(vec!["cmd.exe".into(), "/d".into(), "/q".into()]),
                ..Default::default()
            },
        )
        .unwrap();
    {
        let mut attachments = c.attachments.lock().unwrap();
        for id in 0..MAX_ATTACHMENTS {
            attachments.insert(id as u64, c.cancel.child_token());
        }
    }
    crate::test_support::poison(&c.attachments);
    c.attach(json!(4), Some(json!({"terminal_id":terminal.id()})));
    let mut replies = std::collections::BTreeMap::new();
    for _ in 0..4 {
        let bytes = tokio::time::timeout(Duration::from_secs(5), frames.recv())
            .await
            .unwrap()
            .unwrap();
        let frame: Value = serde_json::from_slice(&bytes).unwrap();
        replies.insert(frame["id"].as_u64().unwrap(), frame["error"].clone());
    }
    assert_eq!(replies[&4]["code"], ErrorCode::Overloaded.code());
    assert_eq!(replies[&4]["message"], "too many attachments");
    c.state.pty.kill(terminal.id()).unwrap();
    assert_eq!(replies[&1]["code"], ErrorCode::InvalidParams.code());
    assert!(replies[&2]["message"].as_str().unwrap().contains("filter"));
    assert_eq!(replies[&3]["code"], ErrorCode::Overloaded.code());
    assert_eq!(
        c.subscriptions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len(),
        MAX_SUBSCRIPTIONS
    );
    drop(frames);
    let e = c.out.notify("events.update", json!({})).await.unwrap_err();
    assert_eq!(e.kind(), Some(ErrorCode::Internal));
    assert_eq!(e.message, "connection closed");
}

#[tokio::test]
async fn desktop_activity_reports_the_unavailable_counter_and_recovers_after_repair() {
    let dir = tempfile::tempdir().unwrap();
    let root = StateRoot::open(dir.path()).unwrap();
    let store = Store::open(&root, Default::default()).unwrap();
    let cfg = crate::DaemonConfig::new(root.clone());
    let mut state = ServerState::new(store, root, Default::default(), Duration::from_secs(1));
    state.threads = Some(Arc::new(
        tamma_threads::Threads::open(cfg.threads, tamma_threads::null_sink()).unwrap(),
    ));
    state.workflows = Some(Arc::new(
        tamma_workflows::Workflows::open(cfg.workflows, tamma_workflows::null_sink()).unwrap(),
    ));
    state.secret_hooks = Some(Arc::new(crate::ipc::SecretHooks::new(dir.path(), None)));
    let state = Arc::new(state);
    let peer = Peer {
        principal: PrincipalId::local_user("fixture"),
        pid: None,
        consent_surface: false,
        user_session: UserSessionKind::DesktopCapability,
    };
    let thread_db = rusqlite::Connection::open(dir.path().join("threads/threads.sqlite")).unwrap();
    thread_db
        .execute_batch("ALTER TABLE projects RENAME TO unavailable_projects")
        .unwrap();
    let opts = Some(json!({"enabled":false}));
    let e = crate::ipc::secret_hooks::dispatch(&state, "secret_hook.set", opts)
        .await
        .unwrap_err();
    assert_eq!(e.kind(), Some(ErrorCode::Internal));
    assert!(e.message.contains("internal thread store error"));
    for method in ["orc.chat", "workflow.start"] {
        let error = crate::ipc::workflows::dispatch(
            &state,
            &peer,
            method,
            Some(json!({"project_id":"registered-project"})),
        )
        .await
        .unwrap_err();
        assert!(
            error.message.contains("internal thread store error"),
            "{}",
            error.message
        );
    }
    thread_db
        .execute_batch("ALTER TABLE unavailable_projects RENAME TO projects")
        .unwrap();
    let count = || dispatch(&state, &peer, 1, "daemon.activity", None);
    for (path, table) in [
        ("threads/threads.sqlite", "thread_attempts"),
        ("workflows/workflows.sqlite", "workflows"),
    ] {
        let db = rusqlite::Connection::open(dir.path().join(path)).unwrap();
        db.execute_batch(&format!("ALTER TABLE {table} RENAME TO offline"))
            .unwrap();
        let err = count().await.unwrap_err();
        assert_eq!(err.kind(), Some(ErrorCode::Internal));
        assert!(
            err.message.contains(if table == "thread_attempts" {
                "internal thread store error"
            } else {
                "internal workflow store error"
            }),
            "{}",
            err.message
        );
        db.execute_batch(&format!("ALTER TABLE offline RENAME TO {table}"))
            .unwrap();
        assert_eq!(count().await.unwrap(), 0);
    }
}

#[tokio::test]
async fn notification_cache_retains_inflight_answers_when_a_new_event_arrives() {
    use tamma_core::NewEvent;
    use tamma_store::AppendRequest;
    let dir = tempfile::tempdir().unwrap();
    let root = StateRoot::open(dir.path()).unwrap();
    let cfg = crate::DaemonConfig::new(root.clone());
    let store = Store::open(&root, Default::default()).unwrap();
    store
        .append(AppendRequest::events(vec![NewEvent::new(
            tamma_core::EventType::parse("THREAD.TURN.COMPLETED").unwrap(),
            json!({}),
        )]))
        .unwrap();
    let event = store
        .read_page(&EventQuery::after(Seq::ZERO))
        .unwrap()
        .events
        .pop()
        .unwrap();
    let mut state = ServerState::new(store, root, Default::default(), Duration::from_secs(1));
    state.workflows = Some(Arc::new(
        tamma_workflows::Workflows::open(cfg.workflows, tamma_workflows::null_sink()).unwrap(),
    ));
    let state = Arc::new(state);
    let decide = || {
        notifications::dispatch(
            &state,
            Some(json!({"seq":event.seq,"event_id":event.event_id})),
        )
    };
    let entries: Vec<_> = (0..512)
        .map(|_| (uuid::Uuid::now_v7(), Arc::new(tokio::sync::OnceCell::new())))
        .collect();
    state
        .notice_cache
        .lock()
        .unwrap()
        .extend(entries.iter().cloned());
    crate::test_support::poison(&state.notice_cache);
    assert_eq!(decide().await.unwrap()["action"], "baseline");
    let cache = || state.notice_cache.lock().unwrap_or_else(|p| p.into_inner());
    assert_eq!(cache().len(), 512);
    assert!(cache().iter().all(|(id, _)| *id != event.event_id));
    entries[15].1.set(("quiet", None)).unwrap();
    assert_eq!(decide().await.unwrap()["action"], "baseline");
    let updated = cache();
    assert_eq!(updated.len(), 512);
    assert!(updated.iter().all(|(id, _)| *id != entries[15].0));
    assert!(updated
        .iter()
        .any(|(id, cell)| *id == event.event_id && cell.get() == Some(&("baseline", None))));
}

#[cfg(unix)]
#[tokio::test]
async fn binding_a_too_long_local_endpoint_returns_the_actionable_path_error() {
    let dir = tempfile::tempdir().unwrap();
    let root = StateRoot::open(&dir.path().join("long".repeat(36))).unwrap();
    let error = match crate::ipc::transport::Listener::bind(&root) {
        Err(e) => e,
        Ok(_) => panic!("socket bound with an overlong path"),
    };
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    assert!(error.to_string().contains("shorter directory"));
    assert!(!root.socket_path().exists());
}

#[test]
fn a_retired_activity_worker_reports_failure_instead_of_an_idle_count() {
    let dir = tempfile::tempdir().unwrap();
    let root = StateRoot::open(dir.path()).unwrap();
    let state = Arc::new(ServerState::new(
        Store::open(&root, Default::default()).unwrap(),
        root,
        Default::default(),
        Duration::from_secs(1),
    ));
    let peer = Peer {
        principal: PrincipalId::local_user("fixture"),
        pid: None,
        consent_surface: false,
        user_session: UserSessionKind::DesktopCapability,
    };
    let worker = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let retired = worker.handle().clone();
    worker.shutdown_background();
    let receiver = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut task = std::pin::pin!(dispatch(&state, &peer, 1, "daemon.activity", None));
    let err = receiver
        .block_on(std::future::poll_fn(|cx| {
            let _entered = retired.enter();
            std::future::Future::poll(task.as_mut(), cx)
        }))
        .unwrap_err();
    assert_eq!(err.kind(), Some(ErrorCode::Internal));
    assert!(err.message.contains("cancel"), "{err:?}");
    assert_eq!(
        receiver
            .block_on(dispatch(&state, &peer, 1, "daemon.activity", None))
            .unwrap(),
        0
    );
}
