//! The six-state offline queue and the `after_seq` reconciler.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use tamma_saqr_ffi::*;
use SaqrQueueState::*;

const T0: u64 = 1_800_000_000_000;

fn q() -> std::sync::Arc<SaqrOfflineQueue> {
    SaqrOfflineQueue::new(0)
}

fn prompt(q: &SaqrOfflineQueue, id: &str, target: &str, text: &str, at: u64) -> SaqrQueueItem {
    q.enqueue(
        id.into(),
        "orc.prompt".into(),
        target.into(),
        format!(r#"{{"text":"{text}"}}"#),
        SaqrSupersede::LatestWins,
        at,
    )
    .unwrap()
}

#[test]
fn transition_table_matches_the_protocol() {
    let all = [QueuedLocal, Sending, Delivered, Acked, Failed, Superseded];
    let legal: Vec<(SaqrQueueState, SaqrQueueState)> = all
        .iter()
        .flat_map(|a| all.iter().map(move |b| (*a, *b)))
        .filter(|(a, b)| queue_can_transition(*a, *b))
        .collect();
    assert_eq!(
        legal,
        vec![
            (QueuedLocal, Sending),
            (QueuedLocal, Failed),
            (QueuedLocal, Superseded),
            (Sending, QueuedLocal),
            (Sending, Delivered),
            (Sending, Acked),
            (Sending, Failed),
            (Delivered, Acked),
            (Delivered, Failed),
            (Failed, QueuedLocal),
        ]
    );
    assert_eq!(queue_state_label(QueuedLocal), "queued-local");
    assert_eq!(
        queue_state_copy(Superseded),
        "Not sent — a newer prompt replaced it"
    );
}

#[test]
fn happy_path_and_idempotent_acks() {
    let q = q();
    let item = prompt(&q, "c1", "thread:t1", "a", T0);
    assert_eq!(item.state, QueuedLocal);
    assert_eq!(q.next_ready().unwrap().command_id, "c1");
    assert_eq!(q.mark_sending("c1".into(), T0 + 1).unwrap().attempts, 1);
    assert_eq!(
        q.mark_delivered("c1".into(), T0 + 2).unwrap().state,
        Delivered
    );
    assert_eq!(
        q.mark_delivered("c1".into(), T0 + 3).unwrap().state,
        Delivered
    );
    let acked = q.mark_acked("c1".into(), "r1".into(), T0 + 4).unwrap();
    assert_eq!(acked.state, Acked);
    // Replayed ack converges.
    assert_eq!(
        q.mark_acked("c1".into(), "r1".into(), T0 + 5).unwrap(),
        acked
    );
    assert_eq!(
        q.mark_acked("c1".into(), "r2".into(), T0 + 5)
            .unwrap_err()
            .code(),
        "QUEUE.ILLEGAL_TRANSITION"
    );
    let states: Vec<_> = acked.history.iter().map(|h| h.state).collect();
    assert_eq!(states, vec![QueuedLocal, Sending, Delivered, Acked]);
    assert!(q.pending(None).is_empty());
}

#[test]
fn command_id_idempotency() {
    let q = q();
    let a = prompt(&q, "c1", "thread:t1", "a", T0);
    assert_eq!(prompt(&q, "c1", "thread:t1", "a", T0 + 9), a);
    assert_eq!(q.list().len(), 1);
    let err = q
        .enqueue(
            "c1".into(),
            "orc.prompt".into(),
            "thread:t1".into(),
            r#"{"text":"different"}"#.into(),
            SaqrSupersede::Never,
            T0,
        )
        .unwrap_err();
    assert_eq!(err.code(), "QUEUE.COMMAND_ID_REUSED");
}

#[test]
fn latest_wins_supersedes_only_unsent_items_for_the_same_target() {
    let q = q();
    prompt(&q, "c1", "thread:t1", "a", T0);
    prompt(&q, "c2", "thread:t2", "b", T0);
    prompt(&q, "c3", "thread:t1", "c", T0 + 1);
    let c1 = q.get("c1".into()).unwrap();
    assert_eq!(c1.state, Superseded);
    assert_eq!(c1.superseded_by.as_deref(), Some("c3"));
    assert_eq!(q.get("c2".into()).unwrap().state, QueuedLocal);

    // Once sending, an item is no longer superseded (it may be on the workstation).
    q.mark_sending("c3".into(), T0 + 2).unwrap();
    prompt(&q, "c4", "thread:t1", "d", T0 + 3);
    assert_eq!(q.get("c3".into()).unwrap().state, Sending);
    assert_eq!(
        q.edit("c3".into(), "{}".into(), T0 + 4).unwrap_err().code(),
        "QUEUE.NOT_EDITABLE"
    );
    assert_eq!(
        q.edit("c4".into(), r#"{"text":"e"}"#.into(), T0 + 4)
            .unwrap()
            .payload_json,
        r#"{"text":"e"}"#
    );
    let pending: Vec<_> = q
        .pending(Some("thread:t1".into()))
        .into_iter()
        .map(|i| i.command_id)
        .collect();
    assert_eq!(pending, vec!["c3", "c4"]);
}

#[test]
fn expiry_conflict_retry_and_restore() {
    let q = SaqrOfflineQueue::new(60_000);
    prompt(&q, "c1", "thread:t1", "a", T0);
    q.enqueue(
        "d1".into(),
        "decision.respond".into(),
        "decision:d7".into(),
        r#"{"verdict":"approve","expectedRevision":4}"#.into(),
        SaqrSupersede::Never,
        T0 + 30_000,
    )
    .unwrap();
    let expired = q.expire(T0 + 60_000);
    assert_eq!(expired.len(), 1);
    let f = expired[0].failure.clone().unwrap();
    assert_eq!(f.code, SaqrQueueFailureCode::ExpiredNotDelivered);
    assert_eq!(f.reason, "expired — not delivered");
    assert!(q.requeue("c1".into(), T0 + 60_001).is_err());
    assert_eq!(q.get("c1".into()).unwrap().state, Failed);
    assert_eq!(
        q.retry("c1".into(), T0).unwrap_err().code(),
        "QUEUE.NOT_RETRYABLE"
    );

    // CAS conflict reconciliation: desktop decided first.
    q.mark_sending("d1".into(), T0 + 31_000).unwrap();
    let failed = q
        .mark_failed(
            "d1".into(),
            SaqrQueueFailure {
                code: SaqrQueueFailureCode::Conflict,
                reason: "already decided by desktop".into(),
                retryable: false,
                conflict_by: Some("desktop".into()),
                conflict_at_ms: Some(T0 + 30_500),
            },
            T0 + 32_000,
        )
        .unwrap();
    assert_eq!(
        failed.failure.unwrap().conflict_by.as_deref(),
        Some("desktop")
    );

    // Restore after a crash mid-send returns the item to queued-local with the same id.
    prompt(&q, "c2", "thread:t9", "z", T0 + 40_000);
    q.mark_sending("c2".into(), T0 + 41_000).unwrap();
    let restored = SaqrOfflineQueue::restore(q.snapshot_json(), 60_000, T0 + 50_000).unwrap();
    let c2 = restored.get("c2".into()).unwrap();
    assert_eq!(c2.state, QueuedLocal);
    assert_eq!(c2.attempts, 1);
    let next = prompt(&restored, "c3", "thread:t3", "y", T0 + 51_000);
    assert!(next.order > c2.order);
    assert_eq!(
        SaqrOfflineQueue::restore("nope".into(), 0, T0)
            .unwrap_err()
            .code(),
        "QUEUE.MALFORMED"
    );
}

#[test]
fn local_ttl_only_expires_commands_without_send_attempts() {
    let q = SaqrOfflineQueue::new(50);
    prompt(&q, "attempted", "thread:t1", "first", T0);
    prompt(&q, "unsent", "thread:t2", "second", T0);
    q.mark_sending("attempted".into(), T0 + 1).unwrap();
    let restored = SaqrOfflineQueue::restore(q.snapshot_json(), 50, T0 + 49).unwrap();

    let expired = restored.expire(T0 + 50);
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].command_id, "unsent");
    assert_eq!(restored.next_ready().unwrap().attempts, 1);
}

#[test]
fn pty_kinds_cannot_be_queued() {
    let q = q();
    let err = q
        .enqueue(
            "c1".into(),
            "pty.write".into(),
            "t".into(),
            "{}".into(),
            SaqrSupersede::Never,
            T0,
        )
        .unwrap_err();
    assert_eq!(err.code(), "REMOTE.PTY_FORBIDDEN");
}

fn delta(seq: u64) -> SaqrSyncDelta {
    SaqrSyncDelta {
        seq,
        kind: "decision.upsert".into(),
        payload_json: format!(r#"{{"seq":{seq}}}"#),
    }
}

#[test]
fn reconciler_skips_replays_and_dedupes() {
    let cursor = Some(SaqrSyncCursor {
        store_id: "s1".into(),
        seq: 10,
    });
    let out = reconcile_sync_deltas(
        cursor.clone(),
        "s1".into(),
        14,
        vec![
            delta(13),
            delta(9),
            delta(11),
            delta(10),
            delta(13),
            delta(12),
        ],
    );
    assert!(!out.snapshot_required);
    assert_eq!(
        out.applied.iter().map(|d| d.seq).collect::<Vec<_>>(),
        vec![11, 12, 13]
    );
    assert_eq!(out.skipped, 3);
    assert_eq!(out.cursor.unwrap().seq, 14);

    let changed = reconcile_sync_deltas(cursor, "s2".into(), 3, vec![delta(1)]);
    assert!(changed.snapshot_required);
    assert!(changed.applied.is_empty());
    assert!(reconcile_sync_deltas(None, "s1".into(), 3, vec![]).snapshot_required);
}

#[test]
fn resume_plans_and_cas_revisions() {
    let c = |seq| {
        Some(SaqrSyncCursor {
            store_id: "s1".into(),
            seq,
        })
    };
    let p = plan_sync_resume(c(40), "s1".into(), 42);
    assert_eq!((p.kind, p.after_seq), (SaqrResumeKind::Delta, Some(40)));
    let p = plan_sync_resume(c(1), "s1".into(), 500);
    assert_eq!(p.reason.as_deref(), Some("gap-too-large"));
    assert_eq!(
        plan_sync_resume(c(50), "s1".into(), 42).reason.as_deref(),
        Some("cursor-ahead")
    );
    assert_eq!(
        plan_sync_resume(c(1), "s2".into(), 2).reason.as_deref(),
        Some("store-changed")
    );
    assert_eq!(
        plan_sync_resume(None, "s1".into(), 2).reason.as_deref(),
        Some("no-cursor")
    );
    assert!(accept_decision_revision(None, 1));
    assert!(accept_decision_revision(Some(4), 4));
    assert!(!accept_decision_revision(Some(5), 4));
}

#[test]
fn reports_for_an_unknown_id_leave_the_queue_snapshot_untouched() {
    let q = q();
    prompt(&q, "known", "thread:t1", "hello", T0);
    let before = q.snapshot_json();
    let missing = || "missing".to_owned();
    let failure = SaqrQueueFailure {
        code: SaqrQueueFailureCode::Rejected,
        reason: "offline".into(),
        retryable: true,
        conflict_by: None,
        conflict_at_ms: None,
    };
    for result in [
        q.edit(missing(), "{}".into(), T0),
        q.mark_sending(missing(), T0),
        q.requeue(missing(), T0),
        q.mark_delivered(missing(), T0),
        q.mark_acked(missing(), "r".into(), T0),
        q.mark_failed(missing(), failure, T0),
        q.retry(missing(), T0),
    ] {
        assert_eq!(result.unwrap_err().code(), "QUEUE.UNKNOWN_COMMAND");
    }
    assert_eq!(q.snapshot_json(), before);
}
