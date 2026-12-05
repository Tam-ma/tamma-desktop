#![allow(clippy::unwrap_used)]
use tamma_saqr_ffi::{SaqrOfflineQueue, SaqrQueueState, SaqrSupersede};

fn queue() -> std::sync::Arc<SaqrOfflineQueue> {
    let q = SaqrOfflineQueue::new(50);
    q.enqueue(
        "one".into(),
        "orc.prompt".into(),
        "thread:t".into(),
        "{}".into(),
        SaqrSupersede::Never,
        0,
    )
    .unwrap();
    q
}

#[test]
fn requeued_command_survives_restart_and_reuses_its_id() {
    let q = queue();
    q.mark_sending("one".into(), 1).unwrap();
    let item = q.requeue("one".into(), 2).unwrap();
    let restored = SaqrOfflineQueue::restore(q.snapshot_json(), 50, 3).unwrap();
    assert_eq!(restored.next_ready(), Some(item));
    assert!(restored.edit("one".into(), "changed".into(), 4).is_err());
    assert_eq!(restored.mark_sending("one".into(), 5).unwrap().attempts, 2);
    restored
        .mark_acked("one".into(), "receipt".into(), 6)
        .unwrap();
    assert!(restored.requeue("one".into(), 7).is_err());
    assert!(restored.pending(None).is_empty());
    assert_eq!(restored.list()[0].state, SaqrQueueState::Acked);
}

#[test]
#[ignore = "BUG: requeue revives non-retryable failures without an explicit retry"]
fn expired_failure_stays_terminal_during_transport_requeue() {
    let q = queue();
    let expired = q.expire(50);
    assert_eq!(expired.len(), 1);
    assert!(q.requeue("one".into(), 51).is_err());
    assert!(q.next_ready().is_none());
}

#[test]
#[ignore = "BUG: expiry reports an attempted command as never delivered after restart"]
fn restored_unconfirmed_send_cannot_expire_as_never_sent() {
    let q = queue();
    q.mark_sending("one".into(), 1).unwrap();
    let restored = SaqrOfflineQueue::restore(q.snapshot_json(), 50, 49).unwrap();
    assert!(restored.expire(50).is_empty());
    assert_eq!(restored.next_ready().unwrap().attempts, 1);
}

#[test]
fn durable_states_have_matching_wire_labels_and_display_text() {
    use tamma_saqr_ffi::{queue_state_copy, queue_state_label, SaqrQueueState::*};
    for state in [QueuedLocal, Sending, Delivered, Acked, Failed, Superseded] {
        let (label, copy) = match state {
            QueuedLocal => ("queued-local", "On your phone — will send when connected"),
            Sending => ("sending", "Sending…"),
            Delivered => ("delivered", "Delivered to workstation"),
            Acked => ("acked", "Applied"),
            Failed => ("failed", "Failed"),
            Superseded => ("superseded", "Not sent — a newer prompt replaced it"),
        };
        let restored: SaqrQueueState = serde_json::from_value(serde_json::json!(label)).unwrap();
        assert_eq!(restored, state);
        assert_eq!(queue_state_label(restored), label);
        assert_eq!(queue_state_copy(restored), copy);
    }
}
