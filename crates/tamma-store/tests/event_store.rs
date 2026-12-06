//! D2-2 AC1/AC2: WAL configuration, migrations, append path, tag index, DCB concurrency,
//! atomic projections and idempotent receipts.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::{Arc, Barrier};

use common::*;
use rusqlite::Connection;
use serde_json::json;
use tamma_core::{CommandId, EventFilter, Seq, Tag};
use tamma_store::{
    migrations, AppendRequest, EventQuery, ReceiptOutcome, StoreConfig, StoreError, Synchronous,
};

#[test]
fn wal_pragmas_are_applied() {
    let fx = Fixture::new();
    let store = fx.open();
    let p = store.pragmas().unwrap();
    assert_eq!(p.journal_mode, "wal");
    assert_eq!(p.synchronous, 1, "NORMAL");
    assert!(p.foreign_keys);
    assert_eq!(p.busy_timeout_ms, 5000);
    store.shutdown();

    let full = fx.open_with(StoreConfig {
        synchronous: Synchronous::Full,
        ..Default::default()
    });
    assert_eq!(full.pragmas().unwrap().synchronous, 2, "FULL");
}

#[test]
fn seqs_strictly_increase_across_restarts_and_tags_survive() {
    let fx = Fixture::new();
    let mut seen = Vec::new();
    for round in 0..3 {
        let store = fx.open();
        for i in 0..5 {
            let id = format!("wf-{round}-{i}");
            seen.push(append_one(
                &store,
                ev(
                    "WORKFLOW.START.COMPLETED",
                    json!({"workflow_id": id, "issue_id": "ISS-1"}),
                    &[
                        ("workflowId", &id),
                        ("repoId", "repo-a"),
                        ("issueId", "ISS-1"),
                        ("providerInstanceId", "claude-work"),
                    ],
                ),
            ));
        }
        store.shutdown();
    }
    assert!(seen.windows(2).all(|w| w[0] < w[1]), "{seen:?}");

    let store = fx.open();
    assert_eq!(store.head().unwrap(), *seen.last().unwrap());
    for (key, value, expected) in [
        ("repoId", "repo-a", 15),
        ("issueId", "ISS-1", 15),
        ("workflowId", "wf-1-3", 1),
        ("providerInstanceId", "claude-work", 15),
        ("repoId", "other", 0),
    ] {
        let page = store
            .read_page(&EventQuery {
                filter: EventFilter::tagged(key, value).unwrap(),
                ..EventQuery::after(Seq::ZERO)
            })
            .unwrap();
        assert_eq!(page.events.len(), expected, "{key}={value}");
        assert!(page
            .events
            .iter()
            .all(|e| e.tags.contains(&Tag::new(key, value).unwrap())));
    }
    // Intersection of two tags plus a type filter.
    let page = store
        .read_page(&EventQuery {
            filter: EventFilter {
                types: vec!["WORKFLOW.START.COMPLETED".parse().unwrap()],
                tags: vec![
                    Tag::new("repoId", "repo-a").unwrap(),
                    Tag::new("workflowId", "wf-2-0").unwrap(),
                ],
            },
            ..EventQuery::after(Seq::ZERO)
        })
        .unwrap();
    assert_eq!(page.events.len(), 1);
    assert_eq!(page.events[0].payload["workflow_id"], "wf-2-0");
}

#[test]
fn tag_paging_uses_the_tag_index() {
    let fx = Fixture::new();
    let store = fx.open();
    append_one(
        &store,
        ev("LOG.WRITE.COMPLETED", json!({}), &[("repoId", "r")]),
    );
    store.shutdown();
    let conn = Connection::open(fx.db()).unwrap();
    let mut stmt = conn
        .prepare(
            "EXPLAIN QUERY PLAN SELECT e.seq FROM dcb_event_tags t0 JOIN dcb_events e \
             ON e.seq = t0.seq WHERE t0.tag_key = 'repoId' AND t0.tag_value = 'r' \
             AND t0.seq > 0 AND t0.seq <= 100 ORDER BY t0.seq LIMIT 129",
        )
        .unwrap();
    let plan: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(3))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let plan = plan.join("\n");
    assert!(plan.contains("dcb_event_tags_lookup"), "{plan}");
    assert!(!plan.contains("TEMP B-TREE"), "no sort needed: {plan}");
}

#[test]
fn upgrades_a_previous_version_store() {
    let fx = Fixture::new();
    {
        let mut conn = Connection::open(fx.db()).unwrap();
        migrations::migrate_to(&mut conn, 2).unwrap();
        conn.execute(
            "INSERT INTO dcb_events (event_id, type, schema_version, recorded_at, correlation_id, payload)
             VALUES ('0190a0a0-0000-7000-8000-000000000001', 'PROJECT.CREATE.COMPLETED', 1,
                     '2026-01-01T00:00:00.000Z', '0190a0a0-0000-7000-8000-000000000002', '{}')",
            [],
        )
        .unwrap();
    }
    let store = fx.open();
    assert_eq!(store.head().unwrap(), Seq::new(1).unwrap());
    let next = append_one(
        &store,
        ev("PROJECT.CREATE.COMPLETED", json!({"project_id": "p"}), &[]),
    );
    assert_eq!(next, Seq::new(2).unwrap());
    store.shutdown();
    let conn = Connection::open(fx.db()).unwrap();
    assert_eq!(
        migrations::applied(&conn).unwrap().len(),
        migrations::MIGRATIONS.len()
    );
}

#[test]
fn history_is_append_only() {
    let fx = Fixture::new();
    let store = fx.open();
    append_one(
        &store,
        ev("LOG.WRITE.COMPLETED", json!({}), &[("repoId", "r")]),
    );
    store.shutdown();
    let conn = Connection::open(fx.db()).unwrap();
    for sql in [
        "UPDATE dcb_events SET type = 'X.Y.Z'",
        "DELETE FROM dcb_events",
        "UPDATE dcb_event_tags SET tag_value = 'x'",
        "DELETE FROM dcb_event_tags",
    ] {
        let err = conn.execute(sql, []).unwrap_err().to_string();
        assert!(err.contains("append-only"), "{sql}: {err}");
    }
}

#[test]
fn event_and_projection_commit_atomically() {
    let fx = Fixture::new();
    let store = fx.open();
    let out = store
        .append(AppendRequest::events(vec![
            ev(
                "PROJECT.CREATE.COMPLETED",
                json!({"project_id": "p1", "name": "Tamma", "repo_id": "r1"}),
                &[("projectId", "p1")],
            ),
            ev(
                "WORKFLOW.START.COMPLETED",
                json!({"workflow_id": "w1", "project_id": "p1", "issue_id": "I-1"}),
                &[("workflowId", "w1")],
            ),
            ev(
                "WORKFLOW.STAGE.COMPLETED",
                json!({"workflow_id": "w1", "status": "reviewing", "stage": "review"}),
                &[("workflowId", "w1")],
            ),
        ]))
        .unwrap();
    assert_eq!(out.events.len(), 3);
    let snap = store.snapshot().unwrap();
    let table = |name: &str| snap.tables.iter().find(|t| t.name == name).unwrap();
    let wf = &table("workflows").rows[0];
    assert_eq!(wf.id, "w1");
    assert_eq!(wf.status, "reviewing");
    assert_eq!(wf.state["issue_id"], "I-1");
    assert_eq!(wf.state["stage"], "review", "payloads merge");
    assert_eq!(wf.last_seq, out.events[2].seq);
    assert_eq!(wf.created_seq, out.events[1].seq);
    assert_eq!(table("projects").rows[0].status, "create_completed");
}

#[test]
fn failed_reducer_rolls_back_events_projections_and_receipt() {
    let fx = Fixture::new();
    let store = fx.open();
    append_one(
        &store,
        ev("PROJECT.CREATE.COMPLETED", json!({"project_id": "p"}), &[]),
    );
    let head = store.head().unwrap();
    let before = store.projection_digest().unwrap();

    let params = json!({"bad": true});
    let id = CommandId::generate();
    let err = store
        .append(AppendRequest {
            command: Some(command(id, &params)),
            boundary: None,
            events: vec![
                ev(
                    "WORKFLOW.START.COMPLETED",
                    json!({"workflow_id": "ok"}),
                    &[],
                ),
                // Missing `approval_id`: the reducer rejects it mid-transaction.
                ev(
                    "APPROVAL.REQUEST.CREATED",
                    json!({"workflow_id": "ok"}),
                    &[],
                ),
            ],
            blob_refs: vec![],
        })
        .unwrap_err();
    assert!(matches!(err, StoreError::Reducer { .. }), "{err}");
    assert_eq!(store.head().unwrap(), head, "no event");
    assert_eq!(store.projection_digest().unwrap(), before, "no projection");
    assert!(
        store.receipt(&principal(), &id).unwrap().is_none(),
        "no receipt"
    );
}

#[test]
fn unsupported_schema_version_does_not_advance_the_reducer() {
    let fx = Fixture::new();
    let store = fx.open();
    append_one(
        &store,
        ev("WORKFLOW.START.COMPLETED", json!({"workflow_id": "w"}), &[]),
    );
    let head = store.head().unwrap();
    let mut future = ev(
        "WORKFLOW.STAGE.COMPLETED",
        json!({"workflow_id": "w", "status": "x"}),
        &[],
    );
    future.schema_version = 2;
    let err = store
        .append(AppendRequest::events(vec![future]))
        .unwrap_err();
    assert!(
        matches!(err, StoreError::UnsupportedSchema { version: 2, .. }),
        "{err}"
    );
    assert_eq!(err.code(), tamma_core::ErrorCode::UnsupportedSchema);
    assert_eq!(store.head().unwrap(), head);
    let snap = store.snapshot().unwrap();
    let wf = snap.tables.iter().find(|t| t.name == "workflows").unwrap();
    assert_eq!(wf.rows[0].status, "start_completed");
    // Aggregates without a read model accept any version.
    let mut other = ev("LOG.WRITE.COMPLETED", json!({}), &[]);
    other.schema_version = 7;
    store.append(AppendRequest::events(vec![other])).unwrap();
}

#[test]
fn committed_state_survives_reopen() {
    let fx = Fixture::new();
    let id = CommandId::generate();
    let params = json!({"k": 1});
    let (digest, head) = {
        let store = fx.open();
        store
            .append(AppendRequest {
                command: Some(command(id, &params)),
                boundary: None,
                events: vec![ev("TASK.CREATE.COMPLETED", json!({"task_id": "t1"}), &[])],
                blob_refs: vec![],
            })
            .unwrap();
        let out = (store.projection_digest().unwrap(), store.head().unwrap());
        // Simulate an abrupt stop: drop without an orderly shutdown.
        drop(store);
        out
    };
    let store = fx.open();
    assert_eq!(store.head().unwrap(), head);
    assert_eq!(store.projection_digest().unwrap(), digest);
    assert!(store.receipt(&principal(), &id).unwrap().is_some());
}

#[test]
fn duplicate_command_returns_original_receipt_even_after_restart() {
    let fx = Fixture::new();
    let id = CommandId::generate();
    let params = json!({"approval": "a1", "decision": "approve"});
    let req = || AppendRequest {
        command: Some(command(id, &params)),
        boundary: None,
        events: vec![ev(
            "APPROVAL.RESPOND.COMPLETED",
            json!({"approval_id": "a1", "status": "approved"}),
            &[("approvalId", "a1")],
        )],
        blob_refs: vec![],
    };
    let first = {
        let store = fx.open();
        let first = store.append(req()).unwrap();
        assert!(!first.replayed);
        let again = store.append(req()).unwrap();
        assert!(again.replayed);
        assert_eq!(again.receipt, first.receipt);
        first
    };
    let store = fx.open();
    let retried = store.append(req()).unwrap();
    assert!(retried.replayed);
    assert_eq!(retried.receipt, first.receipt);
    assert_eq!(
        store.head().unwrap(),
        first.events[0].seq,
        "exactly one event"
    );

    // Same id, different payload: ID-reuse conflict, nothing appended.
    let mut other = req();
    other.command = Some(command(
        id,
        &json!({"approval": "a1", "decision": "reject"}),
    ));
    let err = store.append(other).unwrap_err();
    assert!(matches!(err, StoreError::CommandIdReuse { .. }));
    assert_eq!(err.code(), tamma_core::ErrorCode::CommandIdReuse);
    assert_eq!(store.head().unwrap(), first.events[0].seq);
}

#[test]
fn conflicting_writers_from_the_same_head_cannot_both_commit() {
    let fx = Fixture::new();
    let store = fx.open();
    append_one(
        &store,
        ev(
            "APPROVAL.REQUEST.CREATED",
            json!({"approval_id": "a1"}),
            &[("approvalId", "a1")],
        ),
    );
    let observed = store.head().unwrap();
    let respond = |decision: &str| {
        let params = json!({"decision": decision});
        AppendRequest {
            command: Some(command(CommandId::generate(), &params)),
            boundary: Some(Boundary {
                selectors: vec![EventFilter {
                    types: vec!["APPROVAL.RESPOND.COMPLETED".parse().unwrap()],
                    tags: vec![Tag::new("approvalId", "a1").unwrap()],
                }],
                after_seq: observed,
            }),
            events: vec![ev(
                "APPROVAL.RESPOND.COMPLETED",
                json!({"approval_id": "a1", "status": decision}),
                &[("approvalId", "a1")],
            )],
            blob_refs: vec![],
        }
    };
    let phone = respond("approved");
    let desktop = respond("rejected");
    let a = store.append(phone.clone()).unwrap();
    let b = store.append(desktop.clone()).unwrap();
    assert!(!a.is_conflict());
    let ReceiptOutcome::Conflict {
        conflicting_seq,
        head,
    } = b.receipt.outcome
    else {
        panic!("second responder must conflict: {:?}", b.receipt);
    };
    assert_eq!(conflicting_seq, a.events[0].seq);
    assert_eq!(head, a.events[0].seq);
    // The conflict receipt is durable: retrying the losing command reports the same conflict.
    let retry = store.append(desktop).unwrap();
    assert!(retry.replayed && retry.is_conflict());
    let snap = store.snapshot().unwrap();
    let approvals = snap.tables.iter().find(|t| t.name == "approvals").unwrap();
    assert_eq!(approvals.rows[0].status, "approved");
}

use tamma_core::command::Boundary;

#[test]
fn first_event_race_on_an_empty_scope_and_disjoint_scopes() {
    let fx = Fixture::new();
    let store = fx.open();
    let observed = store.head().unwrap();
    let barrier = Arc::new(Barrier::new(4));
    let handles: Vec<_> = [("wf-new", 0), ("wf-new", 1), ("wf-a", 2), ("wf-b", 3)]
        .into_iter()
        .map(|(scope, n)| {
            let store = store.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                let params = json!({"scope": scope, "n": n});
                let req = AppendRequest {
                    command: Some(command(CommandId::generate(), &params)),
                    boundary: Some(boundary_on(("workflowId", scope), observed)),
                    events: vec![ev(
                        "WORKFLOW.START.COMPLETED",
                        json!({"workflow_id": scope, "n": n}),
                        &[("workflowId", scope)],
                    )],
                    blob_refs: vec![],
                };
                barrier.wait();
                (scope, store.append(req).unwrap())
            })
        })
        .collect();
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    let committed = |scope: &str| {
        results
            .iter()
            .filter(|(s, o)| *s == scope && !o.is_conflict())
            .count()
    };
    assert_eq!(committed("wf-new"), 1, "exactly one first event wins");
    assert_eq!(committed("wf-a"), 1, "disjoint scopes both succeed");
    assert_eq!(committed("wf-b"), 1);
    assert_eq!(store.head().unwrap().get(), 3);
}

#[test]
fn concurrent_readers_see_consistent_heads_during_writes() {
    let fx = Fixture::new();
    let store = fx.open();
    let writer = {
        let store = store.clone();
        std::thread::spawn(move || {
            for i in 0..200 {
                append_one(
                    &store,
                    ev(
                        "TASK.CREATE.COMPLETED",
                        json!({"task_id": format!("t{i}")}),
                        &[],
                    ),
                );
            }
        })
    };
    let readers: Vec<_> = (0..4)
        .map(|_| {
            let store = store.clone();
            std::thread::spawn(move || {
                let mut last = Seq::ZERO;
                for _ in 0..100 {
                    let page = store.read_page(&EventQuery::after(Seq::ZERO)).unwrap();
                    assert!(page.head >= last, "head never regresses");
                    assert!(page.events.len() <= 128);
                    if let Some(e) = page.events.last() {
                        assert!(e.seq <= page.head);
                    }
                    last = page.head;
                }
            })
        })
        .collect();
    writer.join().unwrap();
    for r in readers {
        r.join().unwrap();
    }
    assert_eq!(store.head().unwrap().get(), 200);
}

#[test]
fn commit_hints_follow_commits() {
    let fx = Fixture::new();
    let store = fx.open();
    let mut rx = store.subscribe();
    let seq = append_one(&store, ev("LOG.WRITE.COMPLETED", json!({}), &[]));
    assert_eq!(rx.try_recv().unwrap(), seq);
    // Rejected appends publish nothing.
    let _ = store.append(AppendRequest::events(vec![ev(
        "TASK.CREATE.COMPLETED",
        json!({}),
        &[],
    )]));
    assert!(rx.try_recv().is_err());
}

#[test]
fn rejects_invalid_requests_before_the_writer() {
    let fx = Fixture::new();
    let store = fx.open();
    assert!(matches!(
        store.append(AppendRequest::events(vec![])),
        Err(StoreError::Invalid(_))
    ));
    let mut req = AppendRequest::events(vec![ev("LOG.WRITE.COMPLETED", json!({}), &[])]);
    req.blob_refs = vec!["not-a-digest".into()];
    assert!(matches!(store.append(req), Err(StoreError::Invalid(_))));
}

#[test]
fn shutdown_store_reports_closed() {
    let fx = Fixture::new();
    let store = fx.open();
    store.shutdown();
    let err = store
        .append(AppendRequest::events(vec![ev(
            "LOG.WRITE.COMPLETED",
            json!({}),
            &[],
        )]))
        .unwrap_err();
    assert!(matches!(err, StoreError::Closed));
    assert_eq!(err.code(), tamma_core::ErrorCode::ShuttingDown);
}
