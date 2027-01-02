#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used)]

use serde_json::json;
use tamma_core::{EventFilter, Seq};
use tamma_store::{EventQuery, Store, StoreConfig};
use tamma_threads::events::{
    derived_uuid, ev, mark_delivered, pending, store_request, STORE_PRINCIPAL,
};
use tamma_threads::{db, store_sink};

#[test]
fn the_static_store_principal_is_a_valid_principal_id() {
    // `store_request` relies on this to `expect` the parse.
    assert!(tamma_core::PrincipalId::new(STORE_PRINCIPAL).is_ok());
}

#[test]
fn redelivery_after_restart_leaves_one_matching_store_event() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("threads.db");
    let mut conn = db::open(&db_path).unwrap();
    let key = derived_uuid(&["thread", "12"]);
    assert_ne!(key, derived_uuid(&["thread1", "2"]));
    let tx = conn.transaction().unwrap();
    ev(
        "THREAD.START.COMPLETED",
        json!({"entries":[{"title":"run","gone":null}], "skip":null}),
    )
    .keyed(key)
    .tag("projectId", "p")
    .tag_opt("threadId", Some("t"))
    .tag_opt("unused", None)
    .tag("empty", "")
    .emit(&tx)
    .unwrap();
    tx.commit().unwrap();
    let store = Store::open_at(
        &dir.path().join("events.db"),
        &dir.path().join("blobs"),
        StoreConfig::default(),
    )
    .unwrap();
    let sink = store_sink(store.clone());
    let rows = pending(&conn, 1).unwrap();
    assert_eq!(rows.len(), 1);
    sink(&rows[0].1).unwrap();
    drop(conn); // Crash between the store commit and the outbox acknowledgement.
    let conn = db::open(&db_path).unwrap();
    let retry = pending(&conn, 1).unwrap();
    assert_eq!(retry, rows);
    sink(&retry[0].1).unwrap();
    mark_delivered(&conn, retry[0].0).unwrap();
    assert!(pending(&conn, 1).unwrap().is_empty());
    let page = store
        .read_page(&EventQuery {
            filter: EventFilter::tagged("projectId", "p").unwrap(),
            ..EventQuery::after(Seq::ZERO)
        })
        .unwrap();
    assert_eq!(page.events.len(), 1);
    let event = &page.events[0];
    assert_eq!(event.command_id, Some(key));
    assert_eq!(event.tag("threadId"), Some("t"));
    assert_eq!(event.tags.len(), 2);
    assert_eq!(event.payload, json!({"entries":[{"title":"run"}]}));
}

#[test]
fn retrying_malformed_outbox_key_preserves_delivery_identity() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("threads.db");
    let conn = db::open(&db_path).unwrap();
    for title in ["first", "second"] {
        conn.execute(
            "INSERT INTO event_outbox (event_key, event_type, payload, tags, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![
                "not-a-uuid",
                "THREAD.START.COMPLETED",
                json!({"title": title}).to_string(),
                json!([["projectId", "p"]]).to_string(),
                tamma_core::now_rfc3339(),
            ],
        )
        .unwrap();
    }

    let first_read = pending(&conn, 10).unwrap();
    let second_read = pending(&conn, 10).unwrap();
    assert_eq!(first_read.len(), 2);
    assert_eq!(first_read, second_read);
    assert_ne!(first_read[0].1.key, first_read[1].1.key);
    assert_eq!(first_read[0].1.key.get_version_num(), 7);
    assert_eq!(first_read[1].1.key.get_version_num(), 7);

    let store = Store::open_at(
        &dir.path().join("events.db"),
        &dir.path().join("blobs"),
        StoreConfig::default(),
    )
    .unwrap();
    let sink = store_sink(store.clone());
    sink(&first_read[0].1).unwrap();
    sink(&second_read[0].1).unwrap();

    let page = store
        .read_page(&EventQuery {
            filter: EventFilter::tagged("projectId", "p").unwrap(),
            ..EventQuery::after(Seq::ZERO)
        })
        .unwrap();
    assert_eq!(page.events.len(), 1);
    assert_eq!(page.events[0].command_id, Some(first_read[0].1.key));
}

#[test]
fn malformed_rows_do_not_convert_to_append_requests() {
    let row = tamma_threads::ThreadEvent {
        key: derived_uuid(&["row"]),
        event_type: "THREAD.START.COMPLETED".into(),
        payload: json!({}),
        tags: vec![],
    };
    for invalid in [
        tamma_threads::ThreadEvent {
            key: uuid::Uuid::nil(),
            ..row.clone()
        },
        tamma_threads::ThreadEvent {
            event_type: "invalid".into(),
            ..row.clone()
        },
        tamma_threads::ThreadEvent {
            tags: vec![("".into(), "v".into())],
            ..row
        },
    ] {
        assert!(store_request(&invalid).is_err());
    }
}

#[test]
fn detail_preserves_the_code_consumed_by_rpc_clients() {
    let err = tamma_threads::ThreadsError::conflict("THREAD.TERMINAL", "already ended")
        .with_detail(json!({"code":"nested", "generation":2}));
    assert_eq!(err.stable_code(), Some("THREAD.TERMINAL"));
    assert_eq!(err.data.unwrap()["generation"], 2);
}

#[test]
fn daemon_state_root_loads_only_usable_import_keys() {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use tamma_core::StateRoot;
    use tamma_threads::{ThreadsConfig, TrustedKey};
    let dir = tempfile::tempdir().unwrap();
    let root = StateRoot::open(dir.path()).unwrap();
    let path = root.path().join("import-trust.toml");
    let config = || ThreadsConfig::for_state_root(&root);
    assert!(config().trusted_import_keys.is_empty());
    std::fs::write(&path, "bad = [").unwrap();
    assert!(config().trusted_import_keys.is_empty());
    let public = [3u8; 32];
    let contents = format!("[[keys]]\nkey_id='ok'\npublic_key='{}'\n[[keys]]\nkey_id='short'\npublic_key='YQ=='\n[[keys]]\nkey_id='bad'\npublic_key='!'\n",STANDARD.encode(public));
    std::fs::write(path, contents).unwrap();
    let config = config();
    assert!(format!("{config:?}").contains("trusted_import_keys: 1"));
    assert_eq!(config.root, root.path().join("threads"));
    assert_eq!(config.global_dir.as_deref(), Some(root.path()));
    assert_eq!(
        config.trusted_import_keys,
        [TrustedKey {
            key_id: "ok".into(),
            public_key: public
        }]
    );
}

#[test]
fn offline_sink_acknowledges_committed_rows_and_sql_errors_keep_their_public_message() {
    use tamma_threads::{null_sink, Threads, ThreadsConfig};
    let dir = tempfile::tempdir().unwrap();
    let t = Threads::open(ThreadsConfig::new(dir.path().join("threads")), null_sink()).unwrap();
    t.call(
        "thread.create",
        "test",
        json!({"project_id":"project","title":"Offline"}),
    )
    .unwrap();
    assert!(format!("{t:?}").contains("threads"));
    t.flush();
    assert_eq!(t.outbox_pending().unwrap(), 0);
    let err = tamma_threads::ThreadsError::from(rusqlite::Error::InvalidColumnName(
        "private-column".into(),
    ));
    assert_eq!(err.code, tamma_core::ErrorCode::Internal);
    assert!(!err.to_string().contains("private-column"));
}

#[test]
fn builtin_config_sources_name_the_section_and_template() {
    use tamma_threads::config::builtin::source_path;
    for (section, path) in [
        ("roles", "builtin:agents/example.toml"),
        ("prompts", "builtin:templates/prompts/example.md"),
        ("documents", "builtin:templates/documents/example.md"),
        ("forge", "builtin:templates/forge/example.md"),
        ("conventions", "builtin:conventions/example.md"),
        ("project", "builtin:project.toml"),
    ] {
        assert_eq!(source_path(section, "example"), path);
    }
}

#[test]
fn unconfigured_provider_reports_an_empty_inventory_and_a_coded_turn_failure() {
    use tamma_threads::{NoProviders, ProviderPort, TurnRequest};
    assert!(NoProviders.inventory().unwrap().is_empty());
    let turn = TurnRequest {
        route: "sample".into(),
        start_at: None,
        cwd: None,
        scratch_dir: None,
        role: "reviewer".into(),
        run_id: None,
        project_id: "project".into(),
        task: "review".into(),
        input: "read".into(),
        execution: Default::default(),
        agent_token: Some(serde_json::from_value(json!("sample-turn-identity")).unwrap()),
        is_cancelled: None,
    };
    assert!(!format!("{turn:?}").contains("sample-turn-identity"));
    let err = NoProviders.turn(&turn).unwrap_err();
    assert_eq!(err.code, tamma_core::ErrorCode::Internal);
    assert_eq!(
        err.stable_code(),
        Some(tamma_threads::error::codes::PROVIDERS)
    );
}

#[test]
fn service_error_conversions_preserve_the_fields_visible_to_thread_clients() {
    use tamma_core::ErrorCode;
    use tamma_threads::ThreadsError;
    let hub = tamma_providers::HubError::conflict("busy").with_data(json!({"code":"busy"}));
    let converted = ThreadsError::from(hub);
    assert_eq!(converted.code, ErrorCode::Conflict);
    assert_eq!(converted.message, "busy");
    assert_eq!(converted.stable_code(), Some("busy"));
    let git = ThreadsError::from(tamma_git::GitError::NotFound("sample".into()));
    assert_eq!(git.code, ErrorCode::NotFound);
    assert!(git.message.contains("sample"));
    let io = ThreadsError::from(std::io::Error::other("fixture I/O detail"));
    assert_eq!(io.code, ErrorCode::Internal);
    assert!(!io.message.contains("fixture I/O detail"));
    let json = ThreadsError::from(serde_json::from_str::<bool>("?").unwrap_err());
    assert_eq!(json.code, ErrorCode::Internal);
    assert!(json.message.contains("encoding failure"));
}
