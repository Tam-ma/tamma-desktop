#![deny(unsafe_code)]
//! `after_seq` sync (D7-4, MOBILE-REMOTE §4): resume planning and delta reconciliation.
//!
//! * Deltas at or below the cursor are ignored (replays are harmless); duplicates apply once.
//! * A store identity change (or no cursor) invalidates the cursor: only a snapshot applies.
//! * Decision rows never move backwards in revision (CAS truth).

use std::collections::BTreeMap;

use tamma_saqr::routes::{plan_resume, ResumePlan};

/// A durable sync cursor.
#[derive(uniffi::Record, Debug, Clone, PartialEq, Eq, Hash)]
pub struct SaqrSyncCursor {
    pub store_id: String,
    pub seq: u64,
}

/// One projection delta (`kind` such as `decision.upsert`, payload opaque JSON).
#[derive(uniffi::Record, Debug, Clone, PartialEq, Eq)]
pub struct SaqrSyncDelta {
    pub seq: u64,
    pub kind: String,
    pub payload_json: String,
}

/// What a sync response does to the local cache.
#[derive(uniffi::Record, Debug, Clone, PartialEq, Eq)]
pub struct SaqrReconcileOutcome {
    /// The cursor is invalid for this store: discard deltas, request a snapshot.
    pub snapshot_required: bool,
    /// Deltas to apply, ascending by `seq`, each once.
    pub applied: Vec<SaqrSyncDelta>,
    /// Deltas ignored as replays or duplicates.
    pub skipped: u64,
    /// The new cursor (unchanged when a snapshot is required).
    pub cursor: Option<SaqrSyncCursor>,
}

/// Reconciles a delta response against the local cursor.
#[uniffi::export]
pub fn reconcile_sync_deltas(
    cursor: Option<SaqrSyncCursor>,
    store_id: String,
    high_water: u64,
    deltas: Vec<SaqrSyncDelta>,
) -> SaqrReconcileOutcome {
    let after = match &cursor {
        Some(c) if c.store_id == store_id => c.seq,
        _ => {
            return SaqrReconcileOutcome {
                snapshot_required: true,
                applied: Vec::new(),
                skipped: deltas.len() as u64,
                cursor,
            }
        }
    };
    let total = deltas.len() as u64;
    let mut by_seq: BTreeMap<u64, SaqrSyncDelta> = BTreeMap::new();
    for d in deltas.into_iter().filter(|d| d.seq > after) {
        by_seq.entry(d.seq).or_insert(d);
    }
    let applied: Vec<SaqrSyncDelta> = by_seq.into_values().collect();
    let top = applied.last().map_or(after, |d| d.seq);
    SaqrReconcileOutcome {
        snapshot_required: false,
        skipped: total - applied.len() as u64,
        cursor: Some(SaqrSyncCursor {
            store_id,
            seq: after.max(high_water).max(top),
        }),
        applied,
    }
}

/// How the host will answer a resuming subscriber.
#[derive(uniffi::Enum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaqrResumeKind {
    Delta,
    Snapshot,
}

/// A resume plan (mirror of the host's decision, for UI and prefetch).
#[derive(uniffi::Record, Debug, Clone, PartialEq, Eq)]
pub struct SaqrResumePlan {
    pub kind: SaqrResumeKind,
    pub after_seq: Option<u64>,
    pub head_seq: u64,
    pub reason: Option<String>,
}

/// Plans a resume: delta replay of `(after_seq, head]` within the 128-event window, else a
/// snapshot (`store-changed`, `no-cursor`, `cursor-ahead`, `gap-too-large`).
#[uniffi::export]
pub fn plan_sync_resume(
    cursor: Option<SaqrSyncCursor>,
    host_store_id: String,
    head_seq: u64,
) -> SaqrResumePlan {
    match plan_resume(
        cursor.as_ref().map(|c| c.store_id.as_str()),
        cursor.as_ref().map(|c| c.seq),
        &host_store_id,
        head_seq,
    ) {
        ResumePlan::Delta {
            after_seq,
            head_seq,
        } => SaqrResumePlan {
            kind: SaqrResumeKind::Delta,
            after_seq: Some(after_seq),
            head_seq,
            reason: None,
        },
        ResumePlan::Snapshot { reason, head_seq } => SaqrResumePlan {
            kind: SaqrResumeKind::Snapshot,
            after_seq: None,
            head_seq,
            reason: Some(reason.to_owned()),
        },
    }
}

/// CAS truth for decision rows: accept an incoming revision only if it does not move
/// backwards.
#[uniffi::export]
pub fn accept_decision_revision(local_revision: Option<u64>, incoming_revision: u64) -> bool {
    local_revision.is_none_or(|local| incoming_revision >= local)
}
