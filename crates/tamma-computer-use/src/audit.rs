//! Audit plumbing between the brokers and the durable DCB log.
//!
//! * **Admission** events are strict: [`Auditor::admit`] must succeed before an effect is
//!   dispatched, otherwise the effect is refused with `AUDIT_FAILED`.
//! * **Outcome / revocation** events are recorded best-effort: a safety action (pause, kill,
//!   revoke) always applies first, and when the sink is unavailable the event waits in a
//!   bounded [`AuditOutbox`] retried with capped exponential backoff.
//!
//! Payloads carry redacted metadata only (lengths, masked flags, ids) — never typed text,
//! cookies or credentials.

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};

use serde::Serialize;
use serde_json::Value;

use crate::clock::Clock;
use crate::error::{codes, CuError, ErrorKind, Result};

/// One event destined for the DCB log.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AuditEvent {
    pub event_type: String,
    pub payload: Value,
    pub tags: Vec<(String, String)>,
}

impl AuditEvent {
    pub fn new(event_type: &str, payload: Value) -> Self {
        AuditEvent {
            event_type: event_type.to_owned(),
            payload,
            tags: Vec::new(),
        }
    }

    /// Adds a correlation tag (empty values are skipped).
    pub fn tag(mut self, key: &str, value: &str) -> Self {
        if !value.is_empty() {
            self.tags.push((key.to_owned(), value.to_owned()));
        }
        self
    }
}

/// Synchronous sink: returns once the event is durable (or fails).
pub type AuditSink = Arc<dyn Fn(&AuditEvent) -> std::result::Result<(), String> + Send + Sync>;

/// An in-memory sink for tests and demos, plus the vector it fills.
pub fn memory_sink() -> (AuditSink, Arc<Mutex<Vec<AuditEvent>>>) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let sink_log = log.clone();
    let sink: AuditSink = Arc::new(move |e: &AuditEvent| {
        lock(&sink_log).push(e.clone());
        Ok(())
    });
    (sink, log)
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Most audit events held while the sink is unavailable.
pub const OUTBOX_CAPACITY: usize = 1024;
const BASE_BACKOFF_MS: u64 = 250;
const MAX_BACKOFF_MS: u64 = 30_000;

#[derive(Debug, Clone)]
struct Pending {
    event: AuditEvent,
    attempts: u32,
    next_attempt_ms: u64,
}

/// Bounded retry queue for best-effort audit events.
#[derive(Debug, Default)]
pub struct AuditOutbox {
    pending: VecDeque<Pending>,
    dropped: u64,
}

/// Result of an outbox retry pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct RetryReport {
    pub delivered: usize,
    pub deferred: usize,
    pub remaining: usize,
    pub dropped_total: u64,
}

/// Backoff before attempt `attempts + 1`: 250 ms doubling, capped at 30 s.
pub fn backoff_ms(attempts: u32) -> u64 {
    BASE_BACKOFF_MS
        .saturating_mul(1u64 << attempts.min(16))
        .min(MAX_BACKOFF_MS)
}

impl AuditOutbox {
    pub fn len(&self) -> usize {
        self.pending.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    fn push(&mut self, event: AuditEvent, now_ms: u64) {
        if self.pending.len() >= OUTBOX_CAPACITY {
            // Oldest first: the newest safety facts are the most relevant to a human.
            self.pending.pop_front();
            self.dropped += 1;
        }
        self.pending.push_back(Pending {
            event,
            attempts: 1,
            next_attempt_ms: now_ms + backoff_ms(1),
        });
    }

    fn retry(&mut self, sink: &AuditSink, now_ms: u64, force: bool) -> RetryReport {
        let mut report = RetryReport::default();
        while let Some(p) = self.pending.front_mut() {
            if !force && p.next_attempt_ms > now_ms {
                break;
            }
            match sink(&p.event) {
                Ok(()) => {
                    self.pending.pop_front();
                    report.delivered += 1;
                }
                Err(_) => {
                    p.attempts = p.attempts.saturating_add(1);
                    p.next_attempt_ms = now_ms + backoff_ms(p.attempts);
                    break;
                }
            }
        }
        report.remaining = self.pending.len();
        report.deferred = report.remaining;
        report.dropped_total = self.dropped;
        report
    }
}

/// Sink + outbox + clock shared by every broker.
#[derive(Clone)]
pub struct Auditor {
    sink: AuditSink,
    outbox: Arc<Mutex<AuditOutbox>>,
    clock: Arc<dyn Clock>,
}

impl fmt::Debug for Auditor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Auditor")
            .field("outbox", &lock(&self.outbox).len())
            .finish_non_exhaustive()
    }
}

impl Auditor {
    pub fn new(sink: AuditSink, clock: Arc<dyn Clock>) -> Self {
        Auditor {
            sink,
            outbox: Arc::new(Mutex::new(AuditOutbox::default())),
            clock,
        }
    }

    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    pub fn now_ms(&self) -> u64 {
        self.clock.now_ms()
    }

    /// Strict: the event is durable or the caller must not perform the effect.
    pub fn admit(&self, event: AuditEvent) -> Result<()> {
        (self.sink)(&event).map_err(|_| {
            CuError::new(
                ErrorKind::Unavailable,
                codes::AUDIT_FAILED,
                "the admission event could not be recorded; the effect was not performed",
            )
        })
    }

    /// Best-effort: retries earlier outcomes before recording this event.
    pub fn record(&self, event: AuditEvent) {
        let mut outbox = lock(&self.outbox);
        let now = self.now_ms();
        outbox.retry(&self.sink, now, false);
        if !outbox.is_empty() {
            outbox.push(event, now);
            return;
        }
        if (self.sink)(&event).is_err() {
            tracing::warn!(event_type = %event.event_type, "audit sink unavailable; queued for retry");
            outbox.push(event, now);
        }
    }

    pub fn outbox_len(&self) -> usize {
        lock(&self.outbox).len()
    }

    /// Retries due outbox entries (all of them when `force`).
    pub fn retry_outbox(&self, force: bool) -> RetryReport {
        let now = self.now_ms();
        lock(&self.outbox).retry(&self.sink, now, force)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::clock::ManualClock;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn backoff_is_bounded() {
        assert_eq!(backoff_ms(0), 250);
        assert_eq!(backoff_ms(1), 500);
        assert_eq!(backoff_ms(40), 30_000);
    }

    #[test]
    fn outbox_retries_in_order_with_backoff() {
        let up = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (u, s) = (up.clone(), seen.clone());
        let sink: AuditSink = Arc::new(move |e: &AuditEvent| {
            if u.load(Ordering::SeqCst) {
                lock(&s).push(e.event_type.clone());
                Ok(())
            } else {
                Err("down".into())
            }
        });
        let clock = ManualClock::new(0);
        let auditor = Auditor::new(sink, Arc::new(clock.clone()));
        auditor.record(AuditEvent::new("A.B.C", Value::Null));
        auditor.record(AuditEvent::new("A.B.D", Value::Null));
        assert!(auditor
            .admit(AuditEvent::new("A.B.E", Value::Null))
            .is_err());
        assert_eq!(auditor.outbox_len(), 2);
        up.store(true, Ordering::SeqCst);
        // Not yet due.
        assert_eq!(auditor.retry_outbox(false).delivered, 0);
        clock.advance(1_000);
        let report = auditor.retry_outbox(false);
        assert_eq!(report.delivered, 2);
        assert_eq!(report.remaining, 0);
        assert_eq!(*lock(&seen), vec!["A.B.C".to_owned(), "A.B.D".to_owned()]);
    }

    #[test]
    fn newer_outcomes_wait_for_the_head_of_the_outbox() {
        let (accept, log) = memory_sink();
        let online = Arc::new(AtomicBool::new(false));
        let flag = online.clone();
        let clock = ManualClock::new(0);
        let auditor = Auditor::new(
            Arc::new(move |event| {
                if flag.load(Ordering::SeqCst) {
                    accept(event)
                } else {
                    Err("down".into())
                }
            }),
            Arc::new(clock.clone()),
        );
        let paused = AuditEvent::new("LEASE.PAUSED", Value::Null);
        let resumed = AuditEvent::new("LEASE.RESUMED", Value::Null);
        auditor.record(paused.clone());
        clock.set(500);
        assert_eq!(auditor.retry_outbox(false).deferred, 1);
        online.store(true, Ordering::SeqCst);
        auditor.record(resumed.clone());
        clock.set(1000);
        assert_eq!(auditor.retry_outbox(false).deferred, 2);
        assert!(lock(&log).is_empty());
        clock.set(1500);
        assert_eq!(auditor.retry_outbox(false).delivered, 2);
        assert_eq!(*lock(&log), [paused, resumed]);
    }
}

#[cfg(test)]
mod capacity_tests;
