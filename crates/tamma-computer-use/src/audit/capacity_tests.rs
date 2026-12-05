use super::*;
use crate::ManualClock;

#[test]
fn overflow_retries_only_the_newest_events_and_reports_the_loss() {
    let mut outbox = AuditOutbox::default();
    assert!(outbox.is_empty());
    for sequence in 0..=OUTBOX_CAPACITY {
        outbox.push(
            AuditEvent::new("TEST.RETRY.EVENT", serde_json::json!(sequence)),
            0,
        );
    }
    assert_eq!(outbox.dropped(), 1);
    let (sink, seen) = memory_sink();
    let report = outbox.retry(&sink, 500, false);
    let log = lock(&seen);
    assert_eq!(log.len(), OUTBOX_CAPACITY);
    assert_eq!(log[0].payload, 1);
    assert_eq!(log.last().unwrap().payload, OUTBOX_CAPACITY);
    assert_eq!(report.dropped_total, 1);
    assert!(outbox.is_empty());
}

#[test]
#[ignore = "BUG: a deferred older event is overtaken by a newer event on retry"]
fn retry_preserves_order_across_different_backoff_deadlines() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let clock = ManualClock::new(0);
    let (accept, log) = memory_sink();
    let online = Arc::new(AtomicBool::new(false));
    let flag = online.clone();
    let auditor = Auditor::new(
        Arc::new(move |e| {
            if flag.load(Ordering::SeqCst) {
                accept(e)
            } else {
                Err("offline".into())
            }
        }),
        Arc::new(clock.clone()),
    );
    auditor.record(AuditEvent::new("LEASE.PAUSE.ONE", Value::Null));
    clock.set(500);
    auditor.retry_outbox(false);
    auditor.record(AuditEvent::new("LEASE.RESUME.TWO", Value::Null));
    online.store(true, Ordering::SeqCst);
    clock.set(1000);
    auditor.retry_outbox(false);
    clock.set(1500);
    auditor.retry_outbox(false);
    let log = lock(&log);
    assert_eq!(
        log.iter()
            .map(|e| e.event_type.as_str())
            .collect::<Vec<_>>(),
        ["LEASE.PAUSE.ONE", "LEASE.RESUME.TWO"]
    );
}
