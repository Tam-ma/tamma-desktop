//! Tests that need to hold the writer still: a full queue and a stopped writer.

use std::sync::mpsc;

use serde_json::json;

use super::*;

fn out(text: &str) -> TurnOutput {
    TurnOutput::new(Some("p"), ThreadKey::thread("t1"), json!({ "text": text }))
}

/// Holds the writer until the returned sender is dropped.
fn hold(store: &ContextStore) -> mpsc::Sender<()> {
    let (held_tx, held_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    store
        .tx
        .send(Msg::Control(Control::Hold {
            held: held_tx,
            release: release_rx,
        }))
        .unwrap();
    held_rx.recv().unwrap();
    release_tx
}

#[tokio::test]
async fn a_full_queue_answers_busy_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let config = ContextConfig {
        queue_capacity: 2,
        ..Default::default()
    };
    let store = ContextStore::open_with(&dir.path().join("context"), config).unwrap();
    let release = hold(&store);
    let first = store.submit_turn_output(out("a"));
    let second = store.submit_turn_output(out("b"));
    let third = store.submit_turn_output(out("c"));
    let err = third.await.unwrap_err();
    assert!(matches!(err, ContextError::Busy));
    assert_eq!(err.code(), "busy");
    drop(release);
    assert_eq!(first.await.unwrap().seq, 1);
    assert_eq!(second.await.unwrap().seq, 2);
}

#[tokio::test]
async fn a_queue_over_its_byte_budget_answers_busy() {
    let dir = tempfile::tempdir().unwrap();
    let config = ContextConfig {
        queue_bytes: 64 << 10,
        ..Default::default()
    };
    let store = ContextStore::open_with(&dir.path().join("context"), config).unwrap();
    let release = hold(&store);
    let big = "x".repeat(40 << 10);
    // The first output always goes in, even alone over the budget.
    let first = store.submit_turn_output(out(&"y".repeat(100 << 10)));
    let second = store.submit_turn_output(out(&big));
    assert!(matches!(second.await, Err(ContextError::Busy)));
    drop(release);
    assert_eq!(first.await.unwrap().seq, 1);
    // Its bytes were given back once written, so the budget is free again.
    assert_eq!(store.queued.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(store.submit_turn_output(out(&big)).await.unwrap().seq, 2);
}

#[tokio::test]
async fn a_stopped_writer_answers_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let store = ContextStore::open(&dir.path().join("context")).unwrap();
    let release = hold(&store);
    store.tx.send(Msg::Control(Control::Shutdown)).unwrap();
    // Queued behind the stop: its answer is dropped with the writer.
    let queued = store.submit_turn_output(out("a"));
    drop(release);
    let err = queued.await.unwrap_err();
    assert!(matches!(err, ContextError::Unavailable(_)));
    assert_eq!(err.code(), "unavailable");
    // Once the writer has exited, the queue itself is closed.
    store.shutdown();
    let late = store.submit_turn_output(out("b")).await;
    assert!(matches!(late, Err(ContextError::Unavailable(_))));
}

#[tokio::test]
async fn fts5_search_and_reindex_recover_from_segments_across_projects() {
    let dir = tempfile::tempdir().unwrap();
    let store = ContextStore::open(&dir.path().join("context")).unwrap();

    let mut t1 = TurnOutput::new(
        Some("proj-alpha"),
        ThreadKey::thread("sess-1"),
        json!({
            "prompt": "Fix London DST fall-back booking overlap",
            "output": "Switched overlap checks to UTC instants.",
            "tool_calls": [
                {"tool_name": "edit_file", "input": {"file_path": "src/bookings.js"}, "output": "ok", "success": true}
            ]
        }),
    );
    t1.provider_instance_id = Some("claude-max".into());
    t1.model = Some("claude-opus".into());
    t1.turn_id = Some("turn-1".into());
    store.submit_turn_output(t1).await.unwrap();

    let mut t2 = TurnOutput::new(
        Some("proj-beta"),
        ThreadKey::thread("sess-2"),
        json!({
            "prompt": "Add CSV invoice export",
            "output": "Exported CSV with UTF-8 BOM.",
        }),
    );
    t2.provider_instance_id = Some("codex".into());
    t2.model = Some("gpt-6.2-astra".into());
    store.submit_turn_output(t2).await.unwrap();

    // Scoped search finds proj-alpha hit (even with punctuation in query).
    let hits = store
        .search(SearchQuery {
            project_id: Some("proj-alpha".into()),
            query: "London DST-fall-back overlap".into(),
            limit: 10,
        })
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].project_id, "proj-alpha");
    assert_eq!(hits[0].provider_instance_id.as_deref(), Some("claude-max"));
    assert!(hits[0].context_ref.starts_with("ctx:v1:proj-alpha:"));

    // Cross-project search finds proj-beta hit.
    let all_hits = store
        .search(SearchQuery {
            project_id: None,
            query: "invoice CSV".into(),
            limit: 10,
        })
        .await
        .unwrap();
    assert_eq!(all_hits.len(), 1);
    assert_eq!(all_hits[0].project_id, "proj-beta");

    // Reindex rebuilds FTS5 cleanly from immutable segment files on disk.
    let report = store.reindex(None).await.unwrap();
    assert_eq!(report.projects, 2);
    assert_eq!(report.records_indexed, 2);

    let after = store
        .search(SearchQuery {
            project_id: Some("proj-alpha".into()),
            query: "bookings.js".into(),
            limit: 10,
        })
        .await
        .unwrap();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].turn_id.as_deref(), Some("turn-1"));
}

#[tokio::test]
async fn incremental_projections_track_provider_switches_files_decisions_and_recall_chain() {
    let dir = tempfile::tempdir().unwrap();
    let store = ContextStore::open(&dir.path().join("context")).unwrap();

    // Parent thread turn.
    let mut parent = TurnOutput::new(
        Some("proj-x"),
        ThreadKey::thread("thread-parent"),
        json!({
            "prompt": "Scaffold Roombook API routes",
            "output": "Created booking endpoints.",
            "files_changed": ["src/server.js"]
        }),
    );
    parent.provider_instance_id = Some("claude".into());
    parent.model = Some("claude-sonnet".into());
    store.submit_turn_output(parent).await.unwrap();

    // Child thread turn 1 (Claude) -> turn 2 (Codex failover).
    let mut child1 = TurnOutput::new(
        Some("proj-x"),
        ThreadKey::thread("thread-child"),
        json!({
            "parent_thread_key": "t:thread-parent",
            "prompt": "Implement move booking endpoint",
            "output": "Wrote initial failing tests.",
            "tool_calls": [
                {"tool_name": "write_file", "input": {"file_path": "test/move.test.js"}, "output": "ok", "success": true},
                {"tool_name": "run_command", "input": "npm test", "error": "expected 200 got 404", "success": false}
            ]
        }),
    );
    child1.provider_instance_id = Some("claude".into());
    child1.model = Some("claude-opus".into());
    store.submit_turn_output(child1).await.unwrap();

    // Build initial snapshot (seq 1).
    let snap1 = store
        .project(
            "proj-x",
            ThreadKey::thread("thread-child"),
            ProjectionKind::ContextSnapshot,
            false,
        )
        .await
        .unwrap();
    assert_eq!(snap1["_last_sequence"], 1);
    assert_eq!(snap1["provider_switches"].as_array().unwrap().len(), 0);

    // Append turn 2 on Codex -> incremental rebuild should replay only seq 2 and record switch.
    let mut child2 = TurnOutput::new(
        Some("proj-x"),
        ThreadKey::thread("thread-child"),
        json!({
            "prompt": "Continue move booking implementation",
            "output": "All 33 tests pass.",
            "tool_calls": [
                {"tool_name": "edit_file", "input": {"file_path": "src/app.js"}, "output": "ok", "success": true}
            ]
        }),
    );
    child2.provider_instance_id = Some("codex".into());
    child2.model = Some("gpt-6.2-astra".into());
    store.submit_turn_output(child2).await.unwrap();

    let snap2 = store
        .project(
            "proj-x",
            ThreadKey::thread("thread-child"),
            ProjectionKind::ContextSnapshot,
            false,
        )
        .await
        .unwrap();
    assert_eq!(snap2["_last_sequence"], 2);
    assert_eq!(snap2["provider_switches"].as_array().unwrap().len(), 1);
    assert_eq!(snap2["provider_switches"][0]["from_provider"], "claude");
    assert_eq!(snap2["provider_switches"][0]["to_provider"], "codex");

    let decisions = store
        .project(
            "proj-x",
            ThreadKey::thread("thread-child"),
            ProjectionKind::Decisions,
            false,
        )
        .await
        .unwrap();
    assert_eq!(decisions["stats"]["total_groups"], 2);
    assert_eq!(decisions["stats"]["failed_actions"], 1);

    let files = store
        .project(
            "proj-x",
            ThreadKey::thread("thread-child"),
            ProjectionKind::FilesTouched,
            false,
        )
        .await
        .unwrap();
    assert_eq!(files["files"].as_array().unwrap().len(), 2);

    // Recall with parent chain returns child (full) + parent (compact) + Markdown.
    let recall = store
        .recall(RecallQuery {
            project_id: "proj-x".into(),
            thread_key: Some("t:thread-child".into()),
            include_parent: true,
            format: "markdown".into(),
        })
        .await
        .unwrap();
    assert_eq!(recall.chain.len(), 2);
    assert_eq!(recall.chain[0].detail, "full");
    assert_eq!(recall.chain[1].detail, "compact");
    assert!(recall.markdown.contains("claude"));
    assert!(recall.markdown.contains("codex"));
    assert!(recall.markdown.contains("src/app.js"));
    assert!(recall
        .markdown
        .contains("Previous Session (`t:thread-parent`)"));

    let summary_before = store
        .project(
            "proj-x",
            ThreadKey::thread("thread-child"),
            ProjectionKind::Summary,
            false,
        )
        .await
        .unwrap();
    assert_eq!(summary_before["files_touched_count"], 2);

    // Verify A -> B -> A provider switch detection + cumulative summary files + tool_call_started/completed pairing + large blobbing + workflow stage recall fallback.
    let mut child3 = TurnOutput::new(
        Some("proj-x"),
        ThreadKey::thread("thread-child"),
        json!({
            "prompt": "Switch back to claude and verify",
            "output": "x".repeat(6_000),
            "tool_calls": [
                {"type": "tool_call_started", "call_id": "c-1", "name": "edit_file", "input": {"file_path": "src/new_file.rs"}},
                {"type": "tool_call_completed", "call_id": "c-1", "output": "failed patch", "is_error": true}
            ]
        }),
    );
    child3.provider_instance_id = Some("claude".into());
    child3.model = Some("claude-opus-4-6".into());
    store.submit_turn_output(child3).await.unwrap();

    let snap3 = store
        .project(
            "proj-x",
            ThreadKey::thread("thread-child"),
            ProjectionKind::ContextSnapshot,
            false,
        )
        .await
        .unwrap();
    assert_eq!(snap3["provider_switches"].as_array().unwrap().len(), 2);
    assert_eq!(snap3["provider_switches"][1]["from_provider"], "codex");
    assert_eq!(snap3["provider_switches"][1]["to_provider"], "claude");

    let summary = store
        .project(
            "proj-x",
            ThreadKey::thread("thread-child"),
            ProjectionKind::Summary,
            false,
        )
        .await
        .unwrap();
    assert_eq!(summary["files_touched_count"], 3);
    assert_eq!(summary["failed_tool_calls"], 2);

    // Staged workflow record recalled by bare workflow prefix `w:wf-42`.
    let mut staged = TurnOutput::new(
        Some("proj-x"),
        ThreadKey::stage("wf-42", "implement"),
        json!({"prompt": "Implement feature", "output": "Done."}),
    );
    staged.workflow_id = Some("wf-42".into());
    staged.stage_id = Some("implement".into());
    store.submit_turn_output(staged).await.unwrap();
    let wf_recall = store
        .recall(RecallQuery {
            project_id: "proj-x".into(),
            thread_key: Some("w:wf-42".into()),
            include_parent: false,
            format: "json".into(),
        })
        .await
        .unwrap();
    assert_eq!(wf_recall.chain.len(), 1);
    assert_eq!(wf_recall.chain[0].thread_key, "w:wf-42:implement");
}

#[tokio::test]
async fn recall_follows_same_workflow_and_explicit_parent_without_leaking_unrelated_workflows() {
    let dir = tempfile::tempdir().unwrap();
    let store = ContextStore::open(&dir.path().join("context")).unwrap();

    // Unrelated workflow written earlier.
    let mut other = TurnOutput::new(
        Some("proj-iso"),
        ThreadKey::stage("wf-other", "implement"),
        json!({"prompt": "Unrelated workflow secret task", "output": "Done."}),
    );
    other.workflow_id = Some("wf-other".into());
    other.stage_id = Some("implement".into());
    store.submit_turn_output(other).await.unwrap();

    // Same workflow stage 1 (plan) then stage 2 (implement).
    let mut plan = TurnOutput::new(
        Some("proj-iso"),
        ThreadKey::stage("wf-main", "plan"),
        json!({"prompt": "Plan main workflow", "output": "Plan ready."}),
    );
    plan.workflow_id = Some("wf-main".into());
    plan.stage_id = Some("plan".into());
    store.submit_turn_output(plan).await.unwrap();

    let mut impl_turn = TurnOutput::new(
        Some("proj-iso"),
        ThreadKey::stage("wf-main", "implement"),
        json!({"prompt": "Implement main workflow", "output": "Implemented."}),
    );
    impl_turn.workflow_id = Some("wf-main".into());
    impl_turn.stage_id = Some("implement".into());
    store.submit_turn_output(impl_turn).await.unwrap();

    let recall = store
        .recall(RecallQuery {
            project_id: "proj-iso".into(),
            thread_key: Some("w:wf-main".into()),
            include_parent: true,
            format: "markdown".into(),
        })
        .await
        .unwrap();
    let keys: Vec<&str> = recall.chain.iter().map(|e| e.thread_key.as_str()).collect();
    assert_eq!(keys, vec!["w:wf-main:implement", "w:wf-main:plan"]);
    assert!(!recall.markdown.contains("wf-other"));
}

#[tokio::test]
async fn search_merges_across_projects_by_bm25_and_backfills_pre_fts_projects() {
    let dir = tempfile::tempdir().unwrap();
    let ctx_dir = dir.path().join("context");
    {
        let store = ContextStore::open(&ctx_dir).unwrap();
        // Older project with strong multi-occurrence BM25 match.
        store
            .submit_turn_output(TurnOutput::new(
                Some("proj-strong"),
                ThreadKey::thread("t-strong"),
                json!({"prompt": "quasar quasar quasar calibration", "output": "quasar ok"}),
            ))
            .await
            .unwrap();
        // Newer project with weak match buried in filler text.
        store
            .submit_turn_output(TurnOutput::new(
                Some("proj-weak"),
                ThreadKey::thread("t-weak"),
                json!({"prompt": "general maintenance notes and unrelated filler text ".repeat(10), "output": "mentioned quasar once"}),
            ))
            .await
            .unwrap();

        let hits = store
            .search(SearchQuery {
                project_id: None,
                query: "quasar".into(),
                limit: 10,
            })
            .await
            .unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].project_id, "proj-strong");
    }

    // Simulate a pre-FTS5 project by clearing search tables and removing the backfill marker.
    let idx = ctx_dir
        .join(project_dir_name("proj-strong"))
        .join("index.sqlite");
    {
        let conn = rusqlite::Connection::open(&idx).unwrap();
        conn.execute("DELETE FROM search_fts", []).unwrap();
        conn.execute("DELETE FROM search_meta", []).unwrap();
        conn.execute("DELETE FROM meta WHERE key = 'fts_backfilled'", [])
            .unwrap();
    }

    // Re-opening Store B automatically backfills FTS5 so search finds the pre-existing record.
    let reopened = ContextStore::open(&ctx_dir).unwrap();
    let hits = reopened
        .search(SearchQuery {
            project_id: Some("proj-strong".into()),
            query: "calibration".into(),
            limit: 10,
        })
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].project_id, "proj-strong");
}
