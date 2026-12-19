//! Store B beside store A in the daemon: opened right after A, a failure that leaves the
//! daemon running with a health warning, and A's rows untouched by anything B does.
#![allow(clippy::unwrap_used)]
mod common;

use common::{client, Home};
use serde_json::{json, Value};
use tamma_context::{ContextConfig, ContextStore, ThreadKey, TurnOutput};

fn has_finding(health: &Value, code: &str) -> bool {
    health["findings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f["code"] == code)
}

#[tokio::test]
async fn the_daemon_opens_store_b_beside_store_a() {
    let home = Home::new();
    let daemon = home.start().await;
    let context = home.root.context_dir();
    assert!(context.join(".lock").is_file());
    // The daemon holds B's lock: nothing else can write B while it runs.
    assert!(matches!(
        ContextStore::open(&context),
        Err(tamma_context::ContextError::Locked)
    ));
    let mut c = client(&daemon).await;
    let health = c.call("daemon.health.check", json!({})).await.unwrap();
    assert!(
        !has_finding(&health, "CONTEXT_STORE_UNAVAILABLE"),
        "{health}"
    );
    daemon.shutdown().await;
    // Shutting down released B with A.
    drop(ContextStore::open(&context).unwrap());
}

#[tokio::test]
async fn a_daemon_whose_store_b_cannot_open_still_runs_and_warns() {
    let home = Home::new();
    std::fs::write(home.root.context_dir(), b"not a folder").unwrap();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    let status = c.call("daemon.status", json!({})).await.unwrap();
    assert!(status.is_object());
    let health = c.call("daemon.health.check", json!({})).await.unwrap();
    assert_eq!(health["healthy"], false);
    assert!(
        has_finding(&health, "CONTEXT_STORE_UNAVAILABLE"),
        "{health}"
    );
    daemon.shutdown().await;
}

fn degraded_events(root: &tamma_core::StateRoot) -> i64 {
    let conn = rusqlite::Connection::open_with_flags(
        root.db_path(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    conn.query_row(
        "SELECT COUNT(*) FROM dcb_events WHERE type = 'DAEMON.HEALTH.DEGRADED'",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

/// #590: a quiet check answers the same findings and records nothing; without `quiet` an
/// unhealthy check is recorded as before.
#[tokio::test]
async fn a_quiet_health_check_reports_without_recording_degraded() {
    let home = Home::new();
    std::fs::write(home.root.context_dir(), b"not a folder").unwrap();
    let daemon = home.start().await;
    let mut c = client(&daemon).await;
    let before = degraded_events(&home.root);
    for _ in 0..3 {
        let health = c
            .call("daemon.health.check", json!({"quiet": true}))
            .await
            .unwrap();
        assert_eq!(health["healthy"], false);
        assert!(
            has_finding(&health, "CONTEXT_STORE_UNAVAILABLE"),
            "{health}"
        );
    }
    assert_eq!(degraded_events(&home.root), before);
    for params in [json!({}), json!({"quiet": false})] {
        let health = c.call("daemon.health.check", params).await.unwrap();
        assert_eq!(health["healthy"], false);
    }
    assert_eq!(degraded_events(&home.root), before + 2);
    daemon.shutdown().await;
}

fn a_rows(root: &tamma_core::StateRoot) -> (i64, i64) {
    let conn = rusqlite::Connection::open_with_flags(
        root.db_path(),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let count = |t: &str| {
        conn.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get(0))
            .unwrap()
    };
    (count("dcb_events"), count("dcb_event_tags"))
}

#[tokio::test]
async fn store_a_rows_are_unchanged_across_b_open_write_seal_and_recovery() {
    let home = Home::new();
    home.start().await.shutdown().await;
    let store_a = tamma_store::Store::open(&home.root, Default::default()).unwrap();
    let events = (0..3)
        .map(|i| {
            tamma_core::NewEvent::new(
                tamma_core::EventType::parse("TASK.UPDATE.COMPLETED").unwrap(),
                json!({ "task_id": format!("task-{i}"), "n": i }),
            )
            .with_tag("workflowId", "wf")
            .unwrap()
        })
        .collect();
    store_a
        .append(tamma_store::AppendRequest::events(events))
        .unwrap();
    let before = a_rows(&home.root);
    assert!(before.0 >= 3 && before.1 >= 3, "{before:?}");

    let dir = home.root.context_dir();
    let config = ContextConfig {
        seal_bytes: 512,
        ..Default::default()
    };
    {
        let b = ContextStore::open_with(&dir, config.clone()).unwrap();
        for i in 0..8 {
            let out = TurnOutput::new(
                Some("p"),
                ThreadKey::thread("t"),
                json!({ "text": format!("{i} {}", "y".repeat(5000)) }),
            );
            b.submit_turn_output(out).await.unwrap();
        }
    }
    {
        // One more record that stays in a live segment.
        let b = ContextStore::open(&dir).unwrap();
        let out = TurnOutput::new(Some("p"), ThreadKey::thread("t"), json!({ "text": "live" }));
        b.submit_turn_output(out).await.unwrap();
    }
    assert_eq!(a_rows(&home.root), before);
    // Leave a torn frame and a temporary file behind for recovery.
    let live = dir
        .join(tamma_context::project_dir_name("p"))
        .join("live")
        .join(tamma_context::thread_dir_name(&ThreadKey::thread("t")));
    let seg = std::fs::read_dir(&live)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let len = std::fs::metadata(&seg).unwrap().len();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&seg)
        .unwrap()
        .set_len(len - 1)
        .unwrap();
    std::fs::write(
        dir.join(tamma_context::project_dir_name("p"))
            .join("tmp")
            .join("x.part"),
        b"x",
    )
    .unwrap();
    drop(ContextStore::open_with(&dir, config).unwrap());
    assert_eq!(a_rows(&home.root), before);
    drop(store_a);
}

#[tokio::test]
async fn context_ipc_methods_round_trip_through_daemon() {
    let home = Home::new();
    let ctx_dir = home.root.context_dir();
    {
        let b = ContextStore::open(&ctx_dir).unwrap();
        let mut turn = TurnOutput::new(
            Some("proj-ipc"),
            ThreadKey::thread("sub-ipc-1"),
            json!({
                "prompt": "Investigate zephyr router dispatch",
                "output": "Wired context.* methods through router.rs",
                "files_changed": ["crates/tammad/src/ipc/router.rs"]
            }),
        );
        turn.provider_instance_id = Some("claude".into());
        turn.model = Some("claude-opus".into());
        b.submit_turn_output(turn).await.unwrap();
    }

    let daemon = home.start().await;
    let mut c = client(&daemon).await;

    // Missing project_id without all_projects=true must be rejected instead of searching every project.
    let err = c
        .call(
            "context.search",
            json!({"query": "zephyr", "all_projects": false}),
        )
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("project_id") || err.to_string().contains("Invalid"),
        "expected InvalidParams error, got: {err}"
    );

    // Scoped search finds the seeded turn through the daemon router.
    let scoped = c
        .call(
            "context.search",
            json!({"project_id": "proj-ipc", "query": "zephyr", "all_projects": false, "limit": 10}),
        )
        .await
        .unwrap();
    assert_eq!(scoped["hits"].as_array().unwrap().len(), 1);
    assert_eq!(scoped["hits"][0]["project_id"], "proj-ipc");

    // Global all_projects search works too.
    let global = c
        .call(
            "context.search",
            json!({"query": "zephyr", "all_projects": true, "limit": 10}),
        )
        .await
        .unwrap();
    assert_eq!(global["hits"].as_array().unwrap().len(), 1);

    // context.threads, context.project, context.recall, and context.reindex all route cleanly.
    let threads = c
        .call("context.threads", json!({"project_id": "proj-ipc"}))
        .await
        .unwrap();
    assert_eq!(threads["threads"].as_array().unwrap().len(), 1);

    let snap = c
        .call(
            "context.project",
            json!({
                "project_id": "proj-ipc",
                "thread_key": "t:sub-ipc-1",
                "kind": "context-snapshot",
                "rebuild": false
            }),
        )
        .await
        .unwrap();
    assert_eq!(snap["project_id"], "proj-ipc");

    let recall = c
        .call(
            "context.recall",
            json!({
                "project_id": "proj-ipc",
                "thread_key": "t:sub-ipc-1",
                "include_parent": true,
                "format": "markdown"
            }),
        )
        .await
        .unwrap();
    assert!(recall["markdown"]
        .as_str()
        .unwrap()
        .contains("crates/tammad/src/ipc/router.rs"));

    let reindex = c
        .call("context.reindex", json!({"project_id": "proj-ipc"}))
        .await
        .unwrap();
    assert_eq!(reindex["projects"], 1);
    assert_eq!(reindex["records_indexed"], 1);

    daemon.shutdown().await;
}
