#![deny(unsafe_code)]
//! The six-state offline command queue — the product contract shared with the desktop's
//! remote-command audit view and `@tamma/saqr-protocol/queue`:
//!
//! ```text
//! queued-local → sending → delivered → acked | failed | superseded
//! ```
//!
//! * **Idempotent:** an item's `command_id` is fixed for life; re-enqueueing the same id with
//!   the same payload returns the existing item, a different payload is refused.
//! * **Latest-wins:** a newer item for the same `(kind, target_key)` supersedes older items
//!   that never left the phone.
//! * **Honest:** a local expiry is `failed: expired — not delivered`, never a fake `sending`.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};

use crate::error::{codes, FfiResult, SaqrFfiError};

/// The relay's hold TTL; items never sent within it fail as expired.
pub const DEFAULT_LOCAL_TTL_MS: u64 = 24 * 60 * 60 * 1000;
/// The verbatim reason of a local expiry.
pub const EXPIRED_NOT_DELIVERED: &str = "expired — not delivered";

/// The six queue states.
#[derive(uniffi::Enum, Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SaqrQueueState {
    QueuedLocal,
    Sending,
    Delivered,
    Acked,
    Failed,
    Superseded,
}

impl SaqrQueueState {
    fn is_terminal(self) -> bool {
        matches!(
            self,
            SaqrQueueState::Acked | SaqrQueueState::Failed | SaqrQueueState::Superseded
        )
    }
}

/// Every legal edge (identical to `QUEUE_TRANSITIONS` in the TypeScript protocol).
#[uniffi::export]
pub fn queue_can_transition(from: SaqrQueueState, to: SaqrQueueState) -> bool {
    use SaqrQueueState::*;
    matches!(
        (from, to),
        (QueuedLocal, Sending | Superseded | Failed)
            | (Sending, QueuedLocal | Delivered | Acked | Failed)
            | (Delivered, Acked | Failed)
            | (Failed, QueuedLocal)
    )
}

/// The wire label (`queued-local`, `sending`, …).
#[uniffi::export]
pub fn queue_state_label(state: SaqrQueueState) -> String {
    match state {
        SaqrQueueState::QueuedLocal => "queued-local",
        SaqrQueueState::Sending => "sending",
        SaqrQueueState::Delivered => "delivered",
        SaqrQueueState::Acked => "acked",
        SaqrQueueState::Failed => "failed",
        SaqrQueueState::Superseded => "superseded",
    }
    .to_owned()
}

/// Rendered copy per state (UX §5.2).
#[uniffi::export]
pub fn queue_state_copy(state: SaqrQueueState) -> String {
    match state {
        SaqrQueueState::QueuedLocal => "On your phone — will send when connected",
        SaqrQueueState::Sending => "Sending…",
        SaqrQueueState::Delivered => "Delivered to workstation",
        SaqrQueueState::Acked => "Applied",
        SaqrQueueState::Failed => "Failed",
        SaqrQueueState::Superseded => "Not sent — a newer prompt replaced it",
    }
    .to_owned()
}

/// Failure classes.
#[derive(uniffi::Enum, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SaqrQueueFailureCode {
    Conflict,
    Rejected,
    ExpiredNotDelivered,
    DeliveryUnconfirmed,
    Refused,
    TooLarge,
}

/// A failure with the daemon's or relay's own verbatim reason.
#[derive(uniffi::Record, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaqrQueueFailure {
    pub code: SaqrQueueFailureCode,
    pub reason: String,
    pub retryable: bool,
    /// CAS conflicts: who decided first ("desktop") and when.
    pub conflict_by: Option<String>,
    pub conflict_at_ms: Option<u64>,
}

/// One state change.
#[derive(uniffi::Record, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaqrQueueTransition {
    pub state: SaqrQueueState,
    pub at_ms: u64,
}

/// One queued command.
#[derive(uniffi::Record, Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaqrQueueItem {
    pub command_id: String,
    pub kind: String,
    /// Supersede scope, e.g. `thread:t1`, `decision:d7`.
    pub target_key: String,
    pub payload_json: String,
    pub order: u64,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    pub state: SaqrQueueState,
    pub attempts: u32,
    pub receipt_id: Option<String>,
    pub failure: Option<SaqrQueueFailure>,
    pub superseded_by: Option<String>,
    pub history: Vec<SaqrQueueTransition>,
}

impl SaqrQueueItem {
    /// Never left the phone: may be edited or superseded.
    fn editable(&self) -> bool {
        self.state == SaqrQueueState::QueuedLocal && self.attempts == 0
    }
}

/// Supersede policy for an enqueue.
#[derive(uniffi::Enum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaqrSupersede {
    Never,
    LatestWins,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Core {
    items: Vec<SaqrQueueItem>,
    next_order: u64,
}

fn unknown() -> SaqrFfiError {
    SaqrFfiError::new(codes::QUEUE_UNKNOWN, "no queued command has this id")
}

impl Core {
    fn index(&self, command_id: &str) -> FfiResult<usize> {
        self.items
            .iter()
            .position(|i| i.command_id == command_id)
            .ok_or_else(unknown)
    }

    fn transition(&mut self, idx: usize, to: SaqrQueueState, now_ms: u64) -> FfiResult<()> {
        let item = &mut self.items[idx];
        if !queue_can_transition(item.state, to) {
            return Err(SaqrFfiError::new(
                codes::QUEUE_TRANSITION,
                "this queue transition is not allowed",
            ));
        }
        item.state = to;
        item.updated_at_ms = now_ms;
        item.history.push(SaqrQueueTransition {
            state: to,
            at_ms: now_ms,
        });
        Ok(())
    }

    fn sorted(&self) -> Vec<SaqrQueueItem> {
        let mut v = self.items.clone();
        v.sort_by_key(|i| (i.order, i.created_at_ms));
        v
    }
}

/// The durable offline queue. Persist [`Self::snapshot_json`] after every mutation.
#[derive(uniffi::Object, Debug)]
pub struct SaqrOfflineQueue {
    local_ttl_ms: u64,
    core: Mutex<Core>,
}

#[uniffi::export]
impl SaqrOfflineQueue {
    /// An empty queue (`local_ttl_ms = 0` uses the relay's 24 h hold TTL).
    #[uniffi::constructor]
    pub fn new(local_ttl_ms: u64) -> Arc<Self> {
        Arc::new(SaqrOfflineQueue {
            local_ttl_ms: if local_ttl_ms == 0 {
                DEFAULT_LOCAL_TTL_MS
            } else {
                local_ttl_ms
            },
            core: Mutex::new(Core::default()),
        })
    }

    /// Restores from a snapshot. An item found mid-`sending` means the process died before
    /// a verdict: it returns to `queued-local` with the same id (the daemon dedupes).
    #[uniffi::constructor]
    pub fn restore(snapshot_json: String, local_ttl_ms: u64, now_ms: u64) -> FfiResult<Arc<Self>> {
        let mut core: Core = serde_json::from_str(&snapshot_json).map_err(|_| {
            SaqrFfiError::new(codes::QUEUE_MALFORMED, "queue snapshot is malformed")
        })?;
        for idx in 0..core.items.len() {
            if core.items[idx].state == SaqrQueueState::Sending {
                core.transition(idx, SaqrQueueState::QueuedLocal, now_ms)?;
            }
        }
        let floor = core.items.iter().map(|i| i.order + 1).max().unwrap_or(0);
        core.next_order = core.next_order.max(floor);
        let q = SaqrOfflineQueue::new(local_ttl_ms);
        *q.lock() = core;
        Ok(q)
    }

    pub fn snapshot_json(&self) -> String {
        serde_json::to_string(&*self.lock())
            .expect("invariant: queue Core JSON serialization is infallible")
    }

    /// Enqueues (idempotent by `command_id`). PTY-shaped kinds are refused outright.
    pub fn enqueue(
        &self,
        command_id: String,
        kind: String,
        target_key: String,
        payload_json: String,
        supersede: SaqrSupersede,
        now_ms: u64,
    ) -> FfiResult<SaqrQueueItem> {
        if tamma_saqr::allowlist::is_pty_method(&kind) {
            return Err(SaqrFfiError::new(
                tamma_saqr::codes::PTY_FORBIDDEN,
                "remote devices cannot attach to or write a terminal",
            ));
        }
        if command_id.is_empty() || command_id.len() > 64 {
            return Err(SaqrFfiError::new(
                codes::QUEUE_MALFORMED,
                "command ids are 1–64 characters",
            ));
        }
        let mut core = self.lock();
        if let Some(existing) = core.items.iter().find(|i| i.command_id == command_id) {
            return if existing.kind == kind
                && existing.target_key == target_key
                && existing.payload_json == payload_json
            {
                Ok(existing.clone())
            } else {
                Err(SaqrFfiError::new(
                    codes::QUEUE_ID_REUSED,
                    "this command id was already used for a different command",
                ))
            };
        }
        if supersede == SaqrSupersede::LatestWins {
            for idx in 0..core.items.len() {
                let old = &core.items[idx];
                if old.kind == kind && old.target_key == target_key && old.editable() {
                    core.transition(idx, SaqrQueueState::Superseded, now_ms)?;
                    core.items[idx].superseded_by = Some(command_id.clone());
                }
            }
        }
        let order = core.next_order;
        core.next_order += 1;
        let item = SaqrQueueItem {
            command_id,
            kind,
            target_key,
            payload_json,
            order,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            state: SaqrQueueState::QueuedLocal,
            attempts: 0,
            receipt_id: None,
            failure: None,
            superseded_by: None,
            history: vec![SaqrQueueTransition {
                state: SaqrQueueState::QueuedLocal,
                at_ms: now_ms,
            }],
        };
        core.items.push(item.clone());
        Ok(item)
    }

    /// Edits the payload in place — only while the item has never left the phone.
    pub fn edit(
        &self,
        command_id: String,
        payload_json: String,
        now_ms: u64,
    ) -> FfiResult<SaqrQueueItem> {
        let mut core = self.lock();
        let idx = core.index(&command_id)?;
        let item = &mut core.items[idx];
        if !item.editable() {
            return Err(SaqrFfiError::new(
                codes::QUEUE_NOT_EDITABLE,
                "already sent — it may be on the workstation",
            ));
        }
        item.payload_json = payload_json;
        item.updated_at_ms = now_ms;
        Ok(item.clone())
    }

    /// The oldest item ready to send (serial, oldest-first replay).
    pub fn next_ready(&self) -> Option<SaqrQueueItem> {
        self.lock()
            .sorted()
            .into_iter()
            .find(|i| i.state == SaqrQueueState::QueuedLocal)
    }

    pub fn mark_sending(&self, command_id: String, now_ms: u64) -> FfiResult<SaqrQueueItem> {
        self.apply(&command_id, |core, idx| {
            core.transition(idx, SaqrQueueState::Sending, now_ms)?;
            core.items[idx].attempts += 1;
            Ok(())
        })
    }

    /// No receipt arrived — back to `queued-local` with the same id.
    pub fn requeue(&self, command_id: String, now_ms: u64) -> FfiResult<SaqrQueueItem> {
        self.apply(&command_id, |core, idx| {
            if core.items[idx].state != SaqrQueueState::Sending {
                return Err(SaqrFfiError::new(
                    codes::QUEUE_TRANSITION,
                    "only a sending command can be requeued",
                ));
            }
            core.transition(idx, SaqrQueueState::QueuedLocal, now_ms)
        })
    }

    /// Idempotent: a repeated delivery report for a delivered/acked item is a no-op.
    pub fn mark_delivered(&self, command_id: String, now_ms: u64) -> FfiResult<SaqrQueueItem> {
        self.apply(&command_id, |core, idx| match core.items[idx].state {
            SaqrQueueState::Delivered | SaqrQueueState::Acked => Ok(()),
            _ => core.transition(idx, SaqrQueueState::Delivered, now_ms),
        })
    }

    /// Idempotent: acking an already-acked item with the same receipt is a no-op.
    pub fn mark_acked(
        &self,
        command_id: String,
        receipt_id: String,
        now_ms: u64,
    ) -> FfiResult<SaqrQueueItem> {
        self.apply(&command_id, |core, idx| {
            let item = &core.items[idx];
            if item.state == SaqrQueueState::Acked {
                return if item.receipt_id.as_deref() == Some(receipt_id.as_str()) {
                    Ok(())
                } else {
                    Err(SaqrFfiError::new(
                        codes::QUEUE_TRANSITION,
                        "already applied under a different receipt",
                    ))
                };
            }
            core.transition(idx, SaqrQueueState::Acked, now_ms)?;
            core.items[idx].receipt_id = Some(receipt_id.clone());
            core.items[idx].failure = None;
            Ok(())
        })
    }

    /// Records a failure with the verbatim reason (CAS conflicts carry who/when).
    pub fn mark_failed(
        &self,
        command_id: String,
        failure: SaqrQueueFailure,
        now_ms: u64,
    ) -> FfiResult<SaqrQueueItem> {
        self.apply(&command_id, |core, idx| {
            core.transition(idx, SaqrQueueState::Failed, now_ms)?;
            core.items[idx].failure = Some(failure.clone());
            Ok(())
        })
    }

    /// Explicit user retry of a retryable failure (same command id).
    pub fn retry(&self, command_id: String, now_ms: u64) -> FfiResult<SaqrQueueItem> {
        self.apply(&command_id, |core, idx| {
            if !core.items[idx]
                .failure
                .as_ref()
                .is_some_and(|f| f.retryable)
            {
                return Err(SaqrFfiError::new(
                    codes::QUEUE_NOT_RETRYABLE,
                    "this failure cannot be retried",
                ));
            }
            core.transition(idx, SaqrQueueState::QueuedLocal, now_ms)?;
            core.items[idx].failure = None;
            Ok(())
        })
    }

    /// Fails every never-sent item older than the local TTL as `expired — not delivered`.
    pub fn expire(&self, now_ms: u64) -> Vec<SaqrQueueItem> {
        let ttl = self.local_ttl_ms;
        let mut core = self.lock();
        let mut out = Vec::new();
        for idx in 0..core.items.len() {
            let item = &core.items[idx];
            if item.editable()
                && now_ms.saturating_sub(item.created_at_ms) >= ttl
                && core.transition(idx, SaqrQueueState::Failed, now_ms).is_ok()
            {
                core.items[idx].failure = Some(SaqrQueueFailure {
                    code: SaqrQueueFailureCode::ExpiredNotDelivered,
                    reason: EXPIRED_NOT_DELIVERED.to_owned(),
                    retryable: false,
                    conflict_by: None,
                    conflict_at_ms: None,
                });
                out.push(core.items[idx].clone());
            }
        }
        out
    }

    pub fn get(&self, command_id: String) -> Option<SaqrQueueItem> {
        self.lock()
            .items
            .iter()
            .find(|i| i.command_id == command_id)
            .cloned()
    }

    /// All items in replay order.
    pub fn list(&self) -> Vec<SaqrQueueItem> {
        self.lock().sorted()
    }

    /// Items still owed a verdict, optionally for one target.
    pub fn pending(&self, target_key: Option<String>) -> Vec<SaqrQueueItem> {
        self.lock()
            .sorted()
            .into_iter()
            .filter(|i| !i.state.is_terminal())
            .filter(|i| target_key.as_ref().is_none_or(|t| *t == i.target_key))
            .collect()
    }
}

impl SaqrOfflineQueue {
    fn lock(&self) -> MutexGuard<'_, Core> {
        self.core.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn apply(
        &self,
        command_id: &str,
        f: impl FnOnce(&mut Core, usize) -> FfiResult<()>,
    ) -> FfiResult<SaqrQueueItem> {
        let mut core = self.lock();
        let idx = core.index(command_id)?;
        f(&mut core, idx)?;
        Ok(core.items[idx].clone())
    }
}
