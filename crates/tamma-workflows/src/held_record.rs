//! The record of a held tool call the rules allowed, written after the answer.
//!
//! The owner's rule: once the rules know a call is under the dial, it is never delayed. A clear
//! allow is answered at once, and its record (the `DECISION.AUDIT.MADE` event and its
//! `held_tool_decisions` row) is written afterwards, the way the turns' own automatic answers are
//! (`tamma_providers::turns::store_writer`):
//!
//! - **The answer waits on no disk.** The allow appends the record to a small journal file (a
//!   plain write, no fsync) and queues it; one writer thread commits each queued record in order,
//!   durably (`synchronous = FULL`), and empties the journal once nothing is left open.
//! - **A process kill loses nothing; an OS crash loses at most the record.** The OS keeps a
//!   plain write when the process dies, so at the next start [`HeldRecorder::load`] queues every
//!   journaled record the store does not hold yet, and the writer rebuilds it. Only an OS crash or
//!   a power loss before the commit can lose one: the audit row of a call the rules already
//!   allowed, never a denial or a person's ask (those are committed before they are answered).
//! - **A record is written once.** A record whose `held_tool_decisions` row exists is skipped, so
//!   a replay after a commit that was not yet taken off the journal adds nothing.
//! - **A storage error stops automatic approvals.** A write that fails (an error, not a slow
//!   write) puts the store in trouble: a new held call the rules would allow is asked of the
//!   person instead (that ask is written durably before it waits), until the writer's next write
//!   succeeds (the failed record, tried
//!   again every [`RETRY`], or with nothing left to write a probe write). The Orchestrator is told
//!   once in each affected run's thread when it starts, and again when it ends.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::Result;
use crate::events::ev;
use crate::service::{lock, TxOutcome, WorkflowStore};

/// The journal file in the workflow directory.
pub(crate) const JOURNAL_FILE: &str = "held-decisions.journal";

/// How long the writer waits before trying a failed write again (or probing the store).
pub(crate) const RETRY: Duration = Duration::from_millis(250);

/// How long [`HeldRecorder::drain`] waits for the queue to empty.
pub(crate) const DRAIN_DEADLINE: Duration = Duration::from_secs(2);

/// The WARN event for a rules decision over its measured target. It never changes the outcome.
pub const DECISION_TARGET_MISSED: &str = "DECISION.TARGET.MISSED";

/// Thread-note kinds the Orchestrator reads when automatic approvals stop and resume.
pub const NOTE_STORAGE_FAILED: &str = "approvals.storage_failed";
pub const NOTE_STORAGE_RECOVERED: &str = "approvals.storage_recovered";

const STORAGE_FAILED_TEXT: &str = "Tamma could not save its tool-approval records, so it has \
stopped approving tool calls by itself until saving works again. Until then, the person is \
asked about each call it would have approved.";
const STORAGE_RECOVERED_TEXT: &str = "Tamma can save its tool-approval records again, so it \
approves tool calls by itself again.";

/// The reason on the person's task for a call the rules would allow, asked while the store is in
/// trouble.
pub const STORAGE_TROUBLE_ASK: &str = "Tamma cannot save its approval records right now, so it \
asks you about tool calls it would otherwise approve by itself.";

/// The refusal of such a call when no run inbox is attached to ask the person.
pub const STORAGE_TROUBLE_NO_INBOX: &str = "Refused: Tamma cannot save its approval records right \
now, so it approves nothing by itself, and no run inbox is attached to ask the person. Continue \
without using it.";

/// The audit's `askReason` for such an ask.
pub const ASK_REASON_STORAGE: &str = "storage_trouble";

/// One allowed held call's record, as the journal keeps it: the request with the rules'
/// answer, everything the store needs to hold it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct HeldRecord {
    pub decision_key: String,
    pub project_id: String,
    /// The audit's run id (the workflow id, or `standalone`).
    pub run_id: String,
    pub workflow_id: Option<String>,
    pub audit_id: String,
    /// The `DECISION.AUDIT.MADE` payload: the audit (decider, reason, outcome) and its extras.
    pub payload: Value,
    /// The `DECISION.TARGET.MISSED` payload, when the rules took longer than their target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slow: Option<Value>,
    pub decision_ms: u64,
    pub over_target: bool,
    pub now: String,
}

#[derive(Debug, Default)]
struct Journal {
    file: Option<std::fs::File>,
    /// Records appended (or queued) and not yet written to the store.
    open: usize,
}

#[derive(Debug, Default)]
struct Queue {
    records: VecDeque<HeldRecord>,
}

/// The writer, its queue and journal, and the store's health for automatic approvals.
#[derive(Debug)]
pub(crate) struct HeldRecorder {
    journal_path: PathBuf,
    journal: Mutex<Journal>,
    queue: Mutex<Queue>,
    /// Wakes the writer (a new record) and [`Self::drain`] (a record written).
    wake: Condvar,
    /// Allowed calls whose record is not written yet, by decision key: the rules' time.
    pending: Mutex<HashMap<String, u64>>,
    /// A write failed and no later one has succeeded.
    trouble: AtomicBool,
    /// Runs told about the trouble in this episode (told again when it ends).
    noted: Mutex<HashSet<String>>,
    writer_started: AtomicBool,
    #[cfg(feature = "test-fixtures")]
    paused: AtomicBool,
    #[cfg(feature = "test-fixtures")]
    fail_writes: AtomicBool,
}

impl HeldRecorder {
    pub(crate) fn new(dir: &Path) -> Self {
        Self {
            journal_path: dir.join(JOURNAL_FILE),
            journal: Mutex::new(Journal::default()),
            queue: Mutex::new(Queue::default()),
            wake: Condvar::new(),
            pending: Mutex::new(HashMap::new()),
            trouble: AtomicBool::new(false),
            noted: Mutex::new(HashSet::new()),
            writer_started: AtomicBool::new(false),
            #[cfg(feature = "test-fixtures")]
            paused: AtomicBool::new(false),
            #[cfg(feature = "test-fixtures")]
            fail_writes: AtomicBool::new(false),
        }
    }

    /// At start: queues every journaled record (a later write skips one the store already
    /// holds), and rewrites the journal with just them, so no cut-short line stays in it.
    /// Returns how many were queued.
    pub(crate) fn load(&self) -> usize {
        let raw = match std::fs::read(&self.journal_path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return 0,
            Err(e) => {
                tracing::error!(error = %e, "reading the held-decision journal failed");
                return 0;
            }
        };
        let records: Vec<HeldRecord> = raw
            .split(|b| *b == b'\n')
            .filter(|line| !line.is_empty())
            .filter_map(|line| serde_json::from_slice(line).ok())
            .collect();
        if let Err(e) = self.rewrite_journal(&records) {
            tracing::error!(error = %e, "rewriting the held-decision journal failed");
        }
        let n = records.len();
        let mut journal = lock(&self.journal);
        journal.open += n;
        drop(journal);
        let mut pending = lock(&self.pending);
        let mut queue = lock(&self.queue);
        for r in records {
            pending.insert(r.decision_key.clone(), r.decision_ms);
            queue.records.push_back(r);
        }
        n
    }

    /// Replaces the journal with `records` (a temporary file, fsync, rename): at start only.
    fn rewrite_journal(&self, records: &[HeldRecord]) -> std::io::Result<()> {
        let tmp = self.journal_path.with_extension("journal.tmp");
        {
            let mut f = std::fs::File::create(&tmp)?;
            for r in records {
                f.write_all(&line_of(r))?;
            }
            f.sync_all()?;
        }
        std::fs::rename(&tmp, &self.journal_path)
    }

    /// Answer first, record after: journals and queues `record` (no fsync, no store write) and
    /// wakes the writer.
    pub(crate) fn enqueue(store: &Arc<WorkflowStore>, record: HeldRecord) {
        let rec = &store.held;
        lock(&rec.pending).insert(record.decision_key.clone(), record.decision_ms);
        {
            let mut journal = lock(&rec.journal);
            journal.open += 1;
            if let Err(e) = rec.append(&mut journal, &record) {
                // The answer is never held up by the journal; a kill could now lose this record.
                tracing::warn!(error = %e, "appending to the held-decision journal failed");
            }
        }
        lock(&rec.queue).records.push_back(record);
        rec.wake.notify_all();
        Self::ensure_writer(store);
    }

    fn append(&self, journal: &mut Journal, record: &HeldRecord) -> std::io::Result<()> {
        if journal.file.is_none() {
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(false)
                .open(&self.journal_path)?;
            f.seek(SeekFrom::End(0))?;
            journal.file = Some(f);
        }
        let f = journal.file.as_mut().expect("opened above");
        f.write_all(&line_of(record))
    }

    /// The rules' time for an allowed call whose record is still queued.
    pub(crate) fn pending(&self, decision_key: &str) -> Option<u64> {
        lock(&self.pending).get(decision_key).copied()
    }

    /// True while a write has failed and no later one has succeeded: no automatic approvals.
    pub(crate) fn in_trouble(&self) -> bool {
        self.trouble.load(Ordering::Acquire)
    }

    /// Records a failed held write made outside the writer (a denial or an ask the caller
    /// commits itself): the store is in trouble until the writer's next write succeeds.
    pub(crate) fn failed_elsewhere(store: &Arc<WorkflowStore>) {
        if !store.held.trouble.swap(true, Ordering::AcqRel) {
            tracing::error!(
                "a held tool-call decision could not be saved; automatic approvals stop"
            );
        }
        store.held.wake.notify_all();
        Self::ensure_writer(store);
    }

    /// Tells the run's thread once per episode that automatic approvals stopped.
    pub(crate) fn note_trouble(store: &Arc<WorkflowStore>, workflow_id: Option<&str>) {
        let Some(id) = workflow_id.filter(|id| !id.is_empty()) else {
            return;
        };
        // Claim the note before writing it, so the writer and a refused call racing on the same
        // run tell the Orchestrator once; a note that could not be stored is tried again later.
        if !lock(&store.held.noted).insert(id.to_owned()) {
            return;
        }
        if !note(store, id, NOTE_STORAGE_FAILED, STORAGE_FAILED_TEXT) {
            lock(&store.held.noted).remove(id);
        }
    }

    /// Waits (at most `deadline` from now) until every queued record is written, or the store
    /// is in trouble.
    pub(crate) fn drain(&self, within: Duration) {
        let end = Instant::now() + within;
        let mut q = lock(&self.queue);
        while !q.records.is_empty() && !self.in_trouble() {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            q = self
                .wake
                .wait_timeout(q, left.min(Duration::from_millis(50)))
                .map_or_else(|p| p.into_inner().0, |(g, _)| g);
        }
    }

    pub(crate) fn ensure_writer(store: &Arc<WorkflowStore>) {
        if store.held.writer_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let weak = Arc::downgrade(store);
        let spawned = std::thread::Builder::new()
            .name("tamma-held-record".into())
            .spawn(move || writer(&weak));
        if spawned.is_err() {
            store.held.writer_started.store(false, Ordering::Release);
            tracing::error!("starting the held-decision writer failed");
        }
    }

    #[cfg(feature = "test-fixtures")]
    pub(crate) fn set_paused_for_tests(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
        self.wake.notify_all();
    }

    #[cfg(feature = "test-fixtures")]
    pub(crate) fn set_fail_writes_for_tests(&self, fail: bool) {
        self.fail_writes.store(fail, Ordering::Release);
        self.wake.notify_all();
    }

    fn paused(&self) -> bool {
        #[cfg(feature = "test-fixtures")]
        return self.paused.load(Ordering::Acquire);
        #[cfg(not(feature = "test-fixtures"))]
        false
    }

    fn injected_failure(&self) -> Result<()> {
        #[cfg(feature = "test-fixtures")]
        if self.fail_writes.load(Ordering::Acquire) {
            return Err(crate::error::WorkflowError::internal(
                "injected held-record write failure",
            ));
        }
        Ok(())
    }

    /// After a record is written: forgets it, and empties the journal once nothing is open.
    fn written(&self, decision_key: &str) {
        lock(&self.pending).remove(decision_key);
        let mut journal = lock(&self.journal);
        journal.open = journal.open.saturating_sub(1);
        if journal.open == 0 {
            if let Some(f) = journal.file.as_mut() {
                let emptied = f
                    .set_len(0)
                    .and_then(|()| f.seek(SeekFrom::Start(0)).map(drop));
                if let Err(e) = emptied {
                    tracing::warn!(error = %e, "emptying the held-decision journal failed");
                    journal.file = None;
                }
            } else if let Err(e) = std::fs::File::create(&self.journal_path) {
                tracing::warn!(error = %e, "emptying the held-decision journal failed");
            }
        }
    }
}

fn line_of(record: &HeldRecord) -> Vec<u8> {
    let mut line = serde_json::to_vec(record).unwrap_or_default();
    line.push(b'\n');
    line
}

/// The writer thread: writes each queued record in order; on a failure, puts the store in
/// trouble and tries again every [`RETRY`] (a probe write when nothing is queued) until a write
/// succeeds. Ends once the store is gone.
fn writer(weak: &Weak<WorkflowStore>) {
    enum Next {
        Record(Box<HeldRecord>),
        Probe,
    }
    loop {
        let next = {
            let Some(store) = weak.upgrade() else { return };
            let rec = &store.held;
            let mut q = lock(&rec.queue);
            loop {
                if !rec.paused() {
                    if let Some(r) = q.records.front() {
                        break Next::Record(Box::new(r.clone()));
                    }
                    if rec.in_trouble() {
                        break Next::Probe;
                    }
                }
                let (g, _) = rec
                    .wake
                    .wait_timeout(q, Duration::from_millis(500))
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                q = g;
                if weak.strong_count() <= 1 {
                    // Only this thread's upgrade keeps the store alive: it is closing.
                    return;
                }
            }
        };
        let Some(store) = weak.upgrade() else { return };
        let written = match &next {
            Next::Record(r) => store.held.injected_failure().and_then(|()| {
                store
                    .tx_commit_or_rollback_no_flush(|tx| {
                        write_record(tx, r)?;
                        Ok(TxOutcome::<(), ()>::Commit(()))
                    })
                    .map(drop)
            }),
            Next::Probe => store.held.injected_failure().and_then(|()| {
                store
                    .tx_commit_or_rollback_no_flush(|tx| {
                        probe(tx)?;
                        Ok(TxOutcome::<(), ()>::Commit(()))
                    })
                    .map(drop)
            }),
        };
        match written {
            Ok(()) => {
                if let Next::Record(r) = &next {
                    let mut q = lock(&store.held.queue);
                    if q.records
                        .front()
                        .is_some_and(|f| f.decision_key == r.decision_key)
                    {
                        q.records.pop_front();
                    }
                    drop(q);
                    store.held.written(&r.decision_key);
                    WorkflowStore::schedule_flush(&store);
                }
                if store.held.trouble.swap(false, Ordering::AcqRel) {
                    tracing::info!(
                        "held tool-call decisions are saved again; automatic approvals resume"
                    );
                    let told: Vec<String> = lock(&store.held.noted).drain().collect();
                    for id in told {
                        note(&store, &id, NOTE_STORAGE_RECOVERED, STORAGE_RECOVERED_TEXT);
                    }
                }
                store.held.wake.notify_all();
            }
            Err(e) => {
                if !store.held.trouble.swap(true, Ordering::AcqRel) {
                    tracing::error!(
                        error = %e,
                        "saving a held tool-call decision failed; automatic approvals stop"
                    );
                }
                if let Next::Record(r) = &next {
                    HeldRecorder::note_trouble(&store, r.workflow_id.as_deref());
                }
                store.held.wake.notify_all();
                let q = lock(&store.held.queue);
                let _ = store.held.wake.wait_timeout(q, RETRY);
            }
        }
    }
}

/// Writes one allowed call's record, unless the store already holds its decision.
pub(crate) fn write_record(tx: &Connection, r: &HeldRecord) -> Result<()> {
    let held: bool = tx
        .prepare_cached("SELECT 1 FROM held_tool_decisions WHERE decision_key = ?1")?
        .exists([&r.decision_key])?;
    if held {
        return Ok(());
    }
    ev(crate::decision::DECISION_MADE_EVENT, r.payload.clone())
        .tag("projectId", &r.project_id)
        .tag("workflowId", &r.run_id)
        .tag("decisionId", &r.audit_id)
        .emit(tx)?;
    if let Some(slow) = &r.slow {
        ev(DECISION_TARGET_MISSED, slow.clone())
            .tag("projectId", &r.project_id)
            .tag("workflowId", &r.run_id)
            .emit(tx)?;
    }
    upsert_held_tool_decision(
        tx,
        &r.decision_key,
        "proceed",
        "rules",
        None,
        r.decision_ms,
        r.over_target,
        &r.now,
    )
}

/// A write that changes nothing the runtime reads: proof the store takes writes again.
fn probe(tx: &Connection) -> Result<()> {
    tx.execute(
        "INSERT INTO meta (key, value) VALUES ('held_record_probe', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [tamma_core::now_rfc3339()],
    )?;
    Ok(())
}

/// The durable state of one held decision, read by bounded recovery.
#[allow(clippy::too_many_arguments)]
pub(crate) fn upsert_held_tool_decision(
    tx: &Connection,
    decision_key: &str,
    state: &str,
    decider: &str,
    reason: Option<&str>,
    decision_ms: u64,
    over_target: bool,
    now: &str,
) -> Result<()> {
    tx.prepare_cached(
        "INSERT INTO held_tool_decisions
             (decision_key, state, decider, reason, decision_ms, deadline_exceeded, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(decision_key) DO UPDATE SET
             state = excluded.state,
             decider = excluded.decider,
             reason = excluded.reason,
             decision_ms = excluded.decision_ms,
             deadline_exceeded = excluded.deadline_exceeded,
             updated_at = excluded.updated_at",
    )?
    .execute(rusqlite::params![
        decision_key,
        state,
        decider,
        reason,
        i64::try_from(decision_ms).unwrap_or(i64::MAX),
        i64::from(over_target),
        now,
    ])?;
    Ok(())
}

/// A Tamma note in run `workflow_id`'s thread. True once it is stored.
fn note(store: &Arc<WorkflowStore>, workflow_id: &str, kind: &str, text: &str) -> bool {
    let now = tamma_core::now_rfc3339();
    let stored = store.tx_commit_or_rollback_no_flush(|tx| {
        let wf = crate::engine::load_workflow(tx, workflow_id)?;
        let stage = wf
            .graph
            .get(wf.stage_index)
            .map_or("unknown", crate::engine::StageDef::id)
            .to_owned();
        crate::orc::thread_note_listing(tx, &wf, kind, &stage, text, None, &now)?;
        Ok(TxOutcome::<(), ()>::Commit(()))
    });
    match stored {
        Ok(_) => {
            WorkflowStore::schedule_flush(store);
            true
        }
        Err(e) => {
            tracing::warn!(error = %e, kind, "a held-decision note could not be stored");
            false
        }
    }
}

/// The `DECISION.TARGET.MISSED` payload for a rules decision that took `decision_ms` against its
/// `target_ms`.
pub(crate) fn slow_payload(
    step: &str,
    tool_call: &str,
    action_key: &str,
    outcome: &str,
    decision_ms: u64,
    target_ms: u64,
) -> Value {
    json!({
        "step": step,
        "toolCall": tool_call,
        "actionKey": action_key,
        "outcome": outcome,
        "decisionMs": decision_ms,
        "targetMs": target_ms,
    })
}
