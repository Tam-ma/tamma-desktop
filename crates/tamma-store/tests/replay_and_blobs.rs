//! D2-2 AC3/AC4/AC5: 128-event cursor paging, delta-vs-snapshot sync, historical replay
//! parity, blob caps/eviction/recovery, and consistent online export.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::*;
use serde_json::json;
use tamma_core::{EventFilter, Seq, REPLAY_WINDOW};
use tamma_store::{
    AppendRequest, BlobLookup, EventQuery, ReplaySession, Retention, SnapshotReason, Store,
    StoreConfig, StoreError, SyncResponse,
};

fn fill(store: &Store, scope: &str, n: usize) {
    for chunk in (0..n).collect::<Vec<_>>().chunks(64) {
        let events = chunk
            .iter()
            .map(|i| {
                ev(
                    "TASK.UPDATE.COMPLETED",
                    json!({"task_id": format!("{scope}-{}", i % 7), "n": i}),
                    &[("workflowId", scope)],
                )
            })
            .collect();
        store.append(AppendRequest::events(events)).unwrap();
    }
}

#[test]
fn sync_delivers_exactly_128_as_delta_and_129_as_snapshot() {
    let fx = Fixture::new();
    let store = fx.open();
    fill(&store, "noise", 50);
    let cursor = store.head().unwrap();
    fill(&store, "wf", REPLAY_WINDOW);
    fill(&store, "noise", 10);
    let filter = EventFilter::tagged("workflowId", "wf").unwrap();

    match store.sync(&filter, cursor).unwrap() {
        SyncResponse::Delta { events, high_water } => {
            assert_eq!(events.len(), REPLAY_WINDOW);
            assert!(events.iter().all(|e| e.tag("workflowId") == Some("wf")));
            assert!(events.windows(2).all(|w| w[0].seq < w[1].seq));
            assert_eq!(
                high_water,
                store.head().unwrap(),
                "filtered streams advance to head"
            );
        }
        other => panic!("expected delta, got {other:?}"),
    }

    fill(&store, "wf", 1);
    match store.sync(&filter, cursor).unwrap() {
        SyncResponse::Snapshot {
            snapshot,
            high_water,
            reason,
        } => {
            assert_eq!(reason, SnapshotReason::GapExceedsWindow);
            assert_eq!(snapshot.head, high_water);
            let tasks = snapshot
                .tables
                .iter()
                .find(|t| t.name == "tasks_inbox")
                .unwrap();
            assert!(!tasks.rows.is_empty());
        }
        other => panic!("expected snapshot, got {other:?}"),
    }

    // Resuming at the high-water mark yields an empty delta; a cursor from the future
    // (foreign/restored store) gets a snapshot.
    let head = store.head().unwrap();
    assert!(matches!(
        store.sync(&filter, head).unwrap(),
        SyncResponse::Delta { ref events, .. } if events.is_empty()
    ));
    assert!(matches!(
        store
            .sync(&filter, Seq::new(head.get() + 10).unwrap())
            .unwrap(),
        SyncResponse::Snapshot {
            reason: SnapshotReason::CursorAhead,
            ..
        }
    ));
}

#[test]
fn oversized_gap_by_bytes_falls_back_to_snapshot() {
    let fx = Fixture::new();
    let store = fx.open_with(StoreConfig {
        page_byte_budget: 4 * 1024,
        ..Default::default()
    });
    let big = "x".repeat(2 * 1024);
    for i in 0..3 {
        append_one(
            &store,
            ev(
                "LOG.WRITE.COMPLETED",
                json!({"line": big, "i": i}),
                &[("repoId", "r")],
            ),
        );
    }
    let resp = store.sync(&EventFilter::all(), Seq::ZERO).unwrap();
    assert!(matches!(
        resp,
        SyncResponse::Snapshot {
            reason: SnapshotReason::GapExceedsBytes,
            ..
        }
    ));
    // Paging still makes progress within the byte budget.
    let page = store.read_page(&EventQuery::after(Seq::ZERO)).unwrap();
    assert_eq!(page.events.len(), 1);
    assert!(page.has_more);
}

#[test]
fn keyset_paging_is_capped_at_128_and_covers_everything_once() {
    let fx = Fixture::new();
    let store = fx.open();
    fill(&store, "wf", 300);
    fill(&store, "other", 40);
    let pinned = store.head().unwrap();
    fill(&store, "wf", 20); // arrives after the scrub session pinned its head

    let filter = EventFilter::tagged("workflowId", "wf").unwrap();
    let mut cursor = Seq::ZERO;
    let mut seen = Vec::new();
    loop {
        let page = store
            .read_page(&EventQuery {
                filter: filter.clone(),
                after_seq: cursor,
                through_seq: Some(pinned),
                limit: 1000, // clamped to 128
            })
            .unwrap();
        assert!(page.events.len() <= REPLAY_WINDOW);
        seen.extend(page.events.iter().map(|e| e.seq));
        cursor = page.next_after_seq;
        if !page.has_more {
            break;
        }
    }
    assert_eq!(seen.len(), 300, "only events through the pinned head");
    assert!(
        seen.windows(2).all(|w| w[0] < w[1]),
        "ordered, no duplicates"
    );
    assert_eq!(cursor, pinned);
}

#[test]
fn historical_replay_matches_live_projections() {
    let fx = Fixture::new();
    let store = fx.open();
    append_one(
        &store,
        ev(
            "WORKFLOW.START.COMPLETED",
            json!({"workflow_id": "w", "issue_id": "I"}),
            &[],
        ),
    );
    let mid = append_one(
        &store,
        ev(
            "WORKFLOW.STAGE.COMPLETED",
            json!({"workflow_id": "w", "status": "planning"}),
            &[],
        ),
    );
    fill(&store, "wf", 700);
    append_one(
        &store,
        ev(
            "WORKFLOW.STAGE.COMPLETED",
            json!({"workflow_id": "w", "status": "done"}),
            &[],
        ),
    );

    let head = store.head().unwrap();
    let (live_snapshot, replay_digest) = store.state_at(head).unwrap();
    assert_eq!(
        replay_digest,
        store.projection_digest().unwrap(),
        "replay parity"
    );
    assert_eq!(live_snapshot.head, head);

    let (at_mid, _) = store.state_at(mid).unwrap();
    let wf = at_mid
        .tables
        .iter()
        .find(|t| t.name == "workflows")
        .unwrap();
    assert_eq!(wf.rows[0].status, "planning");
    assert_eq!(wf.rows[0].last_seq, mid);
    let tasks = at_mid
        .tables
        .iter()
        .find(|t| t.name == "tasks_inbox")
        .unwrap();
    assert!(tasks.rows.is_empty(), "later events are not folded");

    let (genesis, _) = store.state_at(Seq::ZERO).unwrap();
    assert!(genesis.tables.iter().all(|t| t.rows.is_empty()));

    // Historical reads never move live state.
    assert_eq!(store.head().unwrap(), head);
}

#[test]
fn resumable_replay_folds_forward_and_restores_nearest_snapshots() {
    let fx = Fixture::new();
    let store = fx.open();
    append_one(
        &store,
        ev(
            "WORKFLOW.START.COMPLETED",
            json!({"workflow_id": "w", "project_id": "p"}),
            &[],
        ),
    );
    let mid = append_one(
        &store,
        ev(
            "WORKFLOW.STAGE.COMPLETED",
            json!({"workflow_id": "w", "project_id": "p", "status": "planning"}),
            &[],
        ),
    );
    fill(&store, "noise", 5_000);
    let done = append_one(
        &store,
        ev(
            "WORKFLOW.STAGE.COMPLETED",
            json!({"workflow_id": "w", "project_id": "p", "status": "done"}),
            &[],
        ),
    );

    let mut session = ReplaySession::new().unwrap();
    for target in [done, mid, Seq::new(3_000).unwrap(), mid, done] {
        let (through, row) = session
            .projection_at(&store, target, "WORKFLOW", "w")
            .unwrap();
        assert_eq!(through, target);
        let row = row.unwrap();
        let (snapshot, _) = store.state_at(target).unwrap();
        let expected = snapshot
            .tables
            .iter()
            .find(|table| table.name == "workflows")
            .unwrap()
            .rows
            .iter()
            .find(|row| row.id == "w")
            .unwrap();
        assert_eq!(row, *expected);
    }

    let latest = append_one(
        &store,
        ev(
            "WORKFLOW.STAGE.COMPLETED",
            json!({"workflow_id": "w", "project_id": "p", "status": "latest"}),
            &[],
        ),
    );
    let (_, row) = session
        .projection_at(&store, latest, "WORKFLOW", "w")
        .unwrap();
    assert_eq!(row.unwrap().status, "latest");
    let (_, missing) = session
        .projection_at(&store, latest, "WORKFLOW", "other")
        .unwrap();
    assert!(missing.is_none());
}

#[test]
fn replay_snapshots_stay_bounded_and_can_be_evicted() {
    let fx = Fixture::new();
    let store = fx.open();
    append_one(
        &store,
        ev(
            "WORKFLOW.START.COMPLETED",
            json!({"workflow_id": "w", "project_id": "p", "status": "early"}),
            &[],
        ),
    );
    fill(&store, "noise", 20_000);
    let head = store.head().unwrap();

    let mut session = ReplaySession::new().unwrap();
    session
        .projection_at(&store, head, "WORKFLOW", "w")
        .unwrap();
    let kept = session.checkpoint_count();
    assert!((2..=4).contains(&kept), "{kept}");
    assert!(session.checkpoint_memory_bytes().unwrap() > 0);

    // Scrubbing back still agrees with a fresh fold, with or without snapshots.
    let early = Seq::new(5_000).unwrap();
    let (_, row) = session
        .projection_at(&store, early, "WORKFLOW", "w")
        .unwrap();
    assert_eq!(row.unwrap().status, "early");
    // Scrubbing to before the first snapshot keeps the snapshots.
    let (_, row) = session
        .projection_at(&store, Seq::new(1).unwrap(), "WORKFLOW", "w")
        .unwrap();
    assert_eq!(row.unwrap().status, "early");
    assert_eq!(session.checkpoint_count(), kept);
    while session.evict_checkpoint() {}
    assert_eq!(session.checkpoint_count(), 0);
    assert_eq!(session.checkpoint_memory_bytes().unwrap(), 0);
    let (through, row) = session
        .projection_at(&store, Seq::new(2).unwrap(), "WORKFLOW", "w")
        .unwrap();
    assert_eq!(through, Seq::new(2).unwrap());
    assert_eq!(row.unwrap().status, "early");
}

#[test]
fn blobs_deduplicate_and_enforce_the_size_cap() {
    let fx = Fixture::new();
    let store = fx.open_with(StoreConfig {
        max_blob_bytes: 1024,
        expendable_blob_cap: 4096,
        ..Default::default()
    });
    let a = store
        .put_blob(b"same bytes", Retention::Expendable)
        .unwrap();
    let b = store.put_blob(b"same bytes", Retention::Required).unwrap();
    assert_eq!(a.digest, b.digest);
    assert_eq!(b.retention, Retention::Required, "required wins on dedup");
    assert_eq!(
        store.get_blob(&a.digest).unwrap(),
        BlobLookup::Present(b"same bytes".to_vec())
    );
    let err = store
        .put_blob(&[0u8; 1025], Retention::Required)
        .unwrap_err();
    assert!(matches!(
        err,
        StoreError::BlobTooLarge {
            size: 1025,
            limit: 1024
        }
    ));
    assert_eq!(
        store.get_blob(&"0".repeat(64)).unwrap(),
        BlobLookup::Missing
    );
    assert!(store.get_blob("../../etc/passwd").is_err());
    let files = std::fs::read_dir(fx.blobs()).unwrap().count();
    assert_eq!(files, 2, "one shard dir + tmp");
}

#[test]
fn lru_eviction_stays_within_cap_and_reports_expired() {
    let fx = Fixture::new();
    let store = fx.open_with(StoreConfig {
        max_blob_bytes: 1000,
        expendable_blob_cap: 2500,
        ..Default::default()
    });
    let pinned = store.put_blob(&[9u8; 1000], Retention::Required).unwrap();
    let b1 = store.put_blob(&[1u8; 1000], Retention::Expendable).unwrap();
    let b2 = store.put_blob(&[2u8; 1000], Retention::Expendable).unwrap();
    // Touch b1 so b2 becomes least recently used.
    assert!(matches!(
        store.get_blob(&b1.digest).unwrap(),
        BlobLookup::Present(_)
    ));
    // The LRU touch is queued best-effort on the writer; any writer round-trip drains it.
    let _ = store.diagnostics().unwrap();
    let b3 = store.put_blob(&[3u8; 1000], Retention::Expendable).unwrap();

    assert_eq!(store.get_blob(&b2.digest).unwrap(), BlobLookup::Expired);
    assert!(matches!(
        store.get_blob(&b1.digest).unwrap(),
        BlobLookup::Present(_)
    ));
    assert!(matches!(
        store.get_blob(&b3.digest).unwrap(),
        BlobLookup::Present(_)
    ));
    assert!(matches!(
        store.get_blob(&pinned.digest).unwrap(),
        BlobLookup::Present(_)
    ));
    let diag = store.diagnostics().unwrap();
    assert!(diag.live_expendable_blob_bytes <= 2500, "{diag:?}");

    // Referencing an expired blob fails the whole append: no dangling reference.
    let head = store.head().unwrap();
    let mut req = AppendRequest::events(vec![ev(
        "DOCUMENT.PRODUCE.COMPLETED",
        json!({"document_id": "d1", "body": b2.digest}),
        &[],
    )]);
    req.blob_refs = vec![b2.digest.clone()];
    let err = store.append(req).unwrap_err();
    assert!(matches!(err, StoreError::BlobUnavailable { .. }), "{err}");
    assert_eq!(store.head().unwrap(), head);

    // Re-putting evicted content revives it.
    store.put_blob(&[2u8; 1000], Retention::Expendable).unwrap();
    assert!(matches!(
        store.get_blob(&b2.digest).unwrap(),
        BlobLookup::Present(_)
    ));
}

#[test]
fn durable_blob_references_survive_restart_and_orphans_are_reconciled() {
    let fx = Fixture::new();
    let digest = {
        let store = fx.open();
        let blob = store.put_blob(b"plan body", Retention::Required).unwrap();
        let mut req = AppendRequest::events(vec![ev(
            "DOCUMENT.PRODUCE.COMPLETED",
            json!({"document_id": "d1", "body_digest": blob.digest}),
            &[("documentId", "d1")],
        )]);
        req.blob_refs = vec![blob.digest.clone()];
        store.append(req).unwrap();
        blob.digest
    };
    // Crash leftovers: a temp file and a published-but-never-indexed blob.
    std::fs::write(fx.blobs().join("tmp/interrupted.part"), b"partial").unwrap();
    let orphan = tamma_store::blob::BlobFiles::new(fx.blobs())
        .unwrap()
        .write(b"never committed")
        .unwrap()
        .0;

    let store = fx.open();
    let report = store.reconcile_report();
    assert_eq!(report.temp_files_removed, 1);
    assert_eq!(report.orphans_removed, 1);
    assert!(report.required_missing.is_empty());
    assert_eq!(store.get_blob(&orphan).unwrap(), BlobLookup::Missing);
    assert_eq!(
        store.get_blob(&digest).unwrap(),
        BlobLookup::Present(b"plan body".to_vec())
    );
}

#[test]
fn backup_while_writing_restores_identical_state() {
    let fx = Fixture::new();
    let store = fx.open();
    fill(&store, "wf", 200);
    let blob = store
        .put_blob(b"required artifact", Retention::Required)
        .unwrap();
    let writer = {
        let store = store.clone();
        std::thread::spawn(move || fill(&store, "late", 200))
    };
    let dest = fx.path().join("export");
    let manifest = store.backup_to(&dest).unwrap();
    writer.join().unwrap();

    assert_eq!(manifest.store_id, store.store_id());
    assert!(manifest.blobs.iter().any(|b| b.digest == blob.digest));
    let restored = Store::open_at(
        &dest.join("tamma.db"),
        &dest.join("blobs"),
        StoreConfig::default(),
    )
    .unwrap();
    assert_eq!(restored.head().unwrap(), manifest.head);
    assert_eq!(restored.store_id(), store.store_id());
    let (_, original_at_head) = store.state_at(manifest.head).unwrap();
    assert_eq!(restored.projection_digest().unwrap(), original_at_head);
    assert_eq!(
        restored.get_blob(&blob.digest).unwrap(),
        BlobLookup::Present(b"required artifact".to_vec())
    );
    assert!(
        store.backup_to(&dest).is_err(),
        "never overwrites an existing export"
    );
}

#[test]
fn a_provider_account_registered_again_starts_a_new_row() {
    let fx = Fixture::new();
    let store = fx.open();
    let first = append_one(
        &store,
        ev(
            "PROVIDER.ACCOUNT.REGISTERED",
            json!({"provider_instance_id": "claude", "status": "active", "account": "old", "limits": {"left": 0}}),
            &[],
        ),
    );
    append_one(
        &store,
        ev(
            "PROVIDER.ACCOUNT.REMOVED",
            json!({"provider_instance_id": "claude", "status": "removed", "pendingCleanup": false}),
            &[],
        ),
    );
    let again = append_one(
        &store,
        ev(
            "PROVIDER.ACCOUNT.REGISTERED",
            json!({"provider_instance_id": "claude", "status": "active", "account": "new"}),
            &[],
        ),
    );
    let (snapshot, _) = store.state_at(store.head().unwrap()).unwrap();
    let rows = &snapshot
        .tables
        .iter()
        .find(|t| t.name == "provider_instances")
        .unwrap()
        .rows;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.state["account"], "new");
    assert!(
        row.state.get("limits").is_none(),
        "nothing of the removed account is merged in"
    );
    assert!(row.state.get("pendingCleanup").is_none());
    assert_eq!(row.created_seq, again);
    assert_ne!(row.created_seq, first);
    // Live rows still match a replay of history.
    let (_, replay) = store.state_at(store.head().unwrap()).unwrap();
    assert_eq!(replay, store.projection_digest().unwrap());
}
