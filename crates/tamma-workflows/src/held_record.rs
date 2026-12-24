//! The record of a held tool call the rules allowed, written after the answer.
//!
//! The owner's rule: once the rules know a call is under the dial, it is never delayed. A clear
//! allow is answered at once, and its record (the `DECISION.AUDIT.MADE` event and its
//! `held_tool_decisions` row) is written afterwards by one writer thread:
//!
//! - **The answer path touches no file.** [`HeldRecorder::enqueue`] pushes the record onto an
//!   in-memory queue and wakes the writer: no file, no lock the writer holds across I/O.
//! - **The writer journals, then commits.** It takes up to [`BATCH`] queued records, appends them
//!   to a journal file (a plain write, no fsync), commits them in one durable transaction
//!   (`synchronous = FULL`), and empties the journal once no journaled record is left. Only the
//!   writer touches the journal.
//! - **What a crash can lose.** A record still only in memory when the process ends is lost; a
//!   journaled one the store does not hold yet is rebuilt at the next start ([`HeldRecorder::load`])
//!   with its decider and reason, unless the OS lost the plain write (an OS crash or power loss).
//!   Either way it is the audit row of a call the rules already allowed, never a denial or a
//!   person's ask: those are committed before they are answered.
//! - **A record is written once.** A record whose `held_tool_decisions` row exists is skipped.
//! - **A storage failure stops automatic approvals.** A write the storage refuses (I/O, a full or
//!   read-only disk, corruption, a lock that never cleared: [`WorkflowError::is_storage_failure`])
//!   puts the store in trouble: no held call is allowed automatically, without asking the person
//!   about each one, until the writer's next write succeeds (the failed batch, tried again every
//!   [`RETRY`], or with nothing left to write a probe write). Any other failure of one record (a
//!   bug, a guard that refuses its payload) is tried [`MAX_ATTEMPTS`] times and then quarantined:
//!   logged, counted, and dropped, so it never stops approvals.
//! - **The Orchestrator is told, in order.** Only the writer writes the notes: one
//!   `approvals.storage_failed` in each affected run's thread per episode, then one
//!   `approvals.storage_recovered`, each tried again until stored.
//!
//! [`WorkflowError::is_storage_failure`]: crate::error::WorkflowError::is_storage_failure

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::{Result, WorkflowError};
use crate::events::ev;
use crate::service::{lock, TxOutcome, WorkflowStore};

/// The journal file in the workflow directory.
pub(crate) const JOURNAL_FILE: &str = "held-decisions.journal";

/// How long the writer waits before trying a failed write again (or probing the store).
pub(crate) const RETRY: Duration = Duration::from_millis(250);

/// How long [`HeldRecorder::drain`] waits for the queue to empty.
pub(crate) const DRAIN_DEADLINE: Duration = Duration::from_secs(2);

/// The most records the writer commits in one transaction.
pub(crate) const BATCH: usize = 64;

/// How many times a record that fails for a reason other than storage is tried.
pub(crate) const MAX_ATTEMPTS: u32 = 3;

/// The WARN event for a rules decision over its measured target, written with a
/// `tracing::warn!`. It never changes the outcome.
pub const DECISION_TARGET_MISSED: &str = "DECISION.TARGET.MISSED";

/// Thread-note kinds the Orchestrator reads when automatic approvals stop and resume.
pub const NOTE_STORAGE_FAILED: &str = "approvals.storage_failed";
pub const NOTE_STORAGE_RECOVERED: &str = "approvals.storage_recovered";

const STORAGE_FAILED_TEXT: &str = "Tamma could not save its tool-approval records, so it has \
stopped approving tool calls by itself until saving works again. Until then, calls it would \
have approved are refused; you are not asked about each one.";
const STORAGE_RECOVERED_TEXT: &str = "Tamma can save its tool-approval records again, so it \
approves tool calls by itself again.";

/// The reason a held call is refused while the store is in trouble.
pub const STORAGE_TROUBLE_REFUSAL: &str = "Refused: Tamma cannot save its approval records right \
now, so it approves nothing by itself until it can. Continue without using it.";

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

#[derive(Debug)]
struct Queued {
    record: HeldRecord,
    /// In the journal file (the writer appended it, or it came from it at start).
    journaled: bool,
    /// Failures for a reason other than storage.
    failures: u32,
}

/// The notes the writer owes the runs' threads (only the writer writes them, so they keep order).
#[derive(Debug, Default)]
struct Notes {
    /// Runs a refused or failed call asked to be told about the trouble.
    to_tell: HashSet<String>,
    /// Runs told this episode: each is told again when it ends.
    told: HashSet<String>,
    /// Runs owed an `approvals.storage_recovered` note not stored yet.
    recovered: HashSet<String>,
}

/// The writer, its queue, and the store's health for automatic approvals.
#[derive(Debug)]
pub(crate) struct HeldRecorder {
    journal_path: PathBuf,
    queue: Mutex<VecDeque<Queued>>,
    /// Wakes the writer (a new record) and [`Self::drain`] (a record written).
    wake: Condvar,
    /// Allowed calls whose record is not written yet, by decision key: the rules' time.
    pending: Mutex<HashMap<String, u64>>,
    /// A storage write failed and no later one has succeeded.
    trouble: AtomicBool,
    notes: Mutex<Notes>,
    writer_started: AtomicBool,
    /// Records dropped after [`MAX_ATTEMPTS`] failures that were not the storage's.
    quarantined: AtomicU64,
    #[cfg(feature = "test-fixtures")]
    paused: AtomicBool,
    #[cfg(feature = "test-fixtures")]
    fail_writes: AtomicBool,
    #[cfg(feature = "test-fixtures")]
    fail_records: AtomicBool,
    #[cfg(feature = "test-fixtures")]
    panic_once: AtomicBool,
}

impl HeldRecorder {
    pub(crate) fn new(dir: &Path) -> Self {
        Self {
            journal_path: dir.join(JOURNAL_FILE),
            queue: Mutex::new(VecDeque::new()),
            wake: Condvar::new(),
            pending: Mutex::new(HashMap::new()),
            trouble: AtomicBool::new(false),
            notes: Mutex::new(Notes::default()),
            writer_started: AtomicBool::new(false),
            quarantined: AtomicU64::new(0),
            #[cfg(feature = "test-fixtures")]
            paused: AtomicBool::new(false),
            #[cfg(feature = "test-fixtures")]
            fail_writes: AtomicBool::new(false),
            #[cfg(feature = "test-fixtures")]
            fail_records: AtomicBool::new(false),
            #[cfg(feature = "test-fixtures")]
            panic_once: AtomicBool::new(false),
        }
    }

    /// At start, before the writer runs: queues every journaled record (a later write skips
    /// one the store already holds), and rewrites the journal with just them, so no cut-short
    /// line stays in it. Lines that cannot be read are counted and logged. Returns how many
    /// were queued.
    pub(crate) fn load(&self) -> usize {
        let raw = match std::fs::read(&self.journal_path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return 0,
            Err(e) => {
                tracing::error!(error = %e, "reading the held-decision journal failed");
                return 0;
            }
        };
        let mut skipped = 0usize;
        let records: Vec<HeldRecord> = raw
            .split(|b| *b == b'\n')
            .filter(|line| !line.is_empty())
            .filter_map(|line| {
                let parsed = serde_json::from_slice(line).ok();
                skipped += usize::from(parsed.is_none());
                parsed
            })
            .collect();
        if skipped > 0 {
            tracing::warn!(
                skipped,
                "held-decision journal lines could not be read and were dropped"
            );
        }
        if let Err(e) = self.rewrite_journal(&records) {
            tracing::error!(error = %e, "rewriting the held-decision journal failed");
        }
        let n = records.len();
        let mut pending = lock(&self.pending);
        let mut queue = lock(&self.queue);
        for record in records {
            pending.insert(record.decision_key.clone(), record.decision_ms);
            queue.push_back(Queued {
                record,
                journaled: true,
                failures: 0,
            });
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

    /// Answer first, record after: an in-memory push (no file, no store write) and a wake-up.
    pub(crate) fn enqueue(store: &Arc<WorkflowStore>, record: HeldRecord) {
        let rec = &store.held;
        lock(&rec.pending).insert(record.decision_key.clone(), record.decision_ms);
        lock(&rec.queue).push_back(Queued {
            record,
            journaled: false,
            failures: 0,
        });
        rec.wake.notify_all();
        // Started when the store opened; this only restarts one that stopped.
        Self::ensure_writer(store);
    }

    /// The rules' time for an allowed call whose record is still queued.
    pub(crate) fn pending(&self, decision_key: &str) -> Option<u64> {
        lock(&self.pending).get(decision_key).copied()
    }

    /// True while a storage write has failed and no later one has succeeded: no automatic
    /// approvals.
    pub(crate) fn in_trouble(&self) -> bool {
        self.trouble.load(Ordering::Acquire)
    }

    /// How many records were quarantined (dropped after failing for a reason not the storage's).
    #[cfg(feature = "test-fixtures")]
    pub(crate) fn quarantined(&self) -> u64 {
        self.quarantined.load(Ordering::Relaxed)
    }

    /// A held write made outside the writer failed (a denial or an ask the caller commits
    /// itself). A storage failure puts the store in trouble until the writer's next write
    /// succeeds, and the run's thread is told; any other error changes nothing here.
    pub(crate) fn failed_elsewhere(
        store: &Arc<WorkflowStore>,
        error: &WorkflowError,
        workflow_id: Option<&str>,
    ) {
        if !error.is_storage_failure() {
            return;
        }
        Self::set_trouble_telling(store, error, workflow_id.into_iter());
    }

    fn set_trouble(store: &Arc<WorkflowStore>, error: &WorkflowError) {
        Self::set_trouble_telling(store, error, std::iter::empty());
    }

    /// Puts the store in trouble and adds the runs to tell, under the notes' lock, so a
    /// recovery the writer records at the same time never clears them after the flag is set.
    fn set_trouble_telling<'a>(
        store: &Arc<WorkflowStore>,
        error: &WorkflowError,
        runs: impl Iterator<Item = &'a str>,
    ) {
        {
            let mut n = lock(&store.held.notes);
            n.to_tell
                .extend(runs.filter(|id| !id.is_empty()).map(str::to_owned));
            if !store.held.trouble.swap(true, Ordering::AcqRel) {
                tracing::error!(
                    error = %error,
                    "a held tool-call decision could not be saved; automatic approvals stop"
                );
            }
        }
        store.held.wake.notify_all();
        Self::ensure_writer(store);
    }

    /// Asks the writer to tell the run's thread, once per episode, that automatic approvals
    /// stopped. Never writes on the caller's path.
    pub(crate) fn note_trouble(store: &Arc<WorkflowStore>, workflow_id: Option<&str>) {
        if let Some(id) = workflow_id.filter(|id| !id.is_empty()) {
            let mut n = lock(&store.held.notes);
            // Only while the trouble lasts: told once the writer's next pass sees it.
            if store.held.in_trouble() {
                n.to_tell.insert(id.to_owned());
            }
            drop(n);
            store.held.wake.notify_all();
        }
        Self::ensure_writer(store);
    }

    /// Waits (at most `within` from now) until every queued record is written, or the store
    /// is in trouble.
    pub(crate) fn drain(&self, within: Duration) {
        let end = Instant::now() + within;
        let mut q = lock(&self.queue);
        while !q.is_empty() && !self.in_trouble() {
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

    /// Starts the writer, or a new one after the last one stopped (a panic): a writer that
    /// panicked puts the store in trouble first, so nothing is allowed unrecorded meanwhile.
    pub(crate) fn ensure_writer(store: &Arc<WorkflowStore>) {
        if store.held.writer_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let weak = Arc::downgrade(store);
        let rec = Arc::clone(&store.held);
        let spawned = std::thread::Builder::new()
            .name("tamma-held-record".into())
            .spawn(move || {
                let ran =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| writer(&weak, &rec)));
                if ran.is_err() {
                    if let Some(store) = weak.upgrade() {
                        store.held.trouble.store(true, Ordering::Release);
                        store.held.writer_started.store(false, Ordering::Release);
                        store.held.wake.notify_all();
                        tracing::error!(
                            "the held-decision writer stopped; automatic approvals stop until a \
                             new one saves a record"
                        );
                    }
                }
            });
        if spawned.is_err() {
            store.held.writer_started.store(false, Ordering::Release);
            store.held.trouble.store(true, Ordering::Release);
            tracing::error!("starting the held-decision writer failed; automatic approvals stop");
        }
    }

    #[cfg(feature = "test-fixtures")]
    pub(crate) fn set_paused_for_tests(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
        self.wake.notify_all();
    }

    /// Test-only: every write fails as the storage's (`fail`), or every record write fails for
    /// another reason (`records`).
    #[cfg(feature = "test-fixtures")]
    pub(crate) fn set_fail_writes_for_tests(&self, fail: bool) {
        self.fail_writes.store(fail, Ordering::Release);
        self.wake.notify_all();
    }

    #[cfg(feature = "test-fixtures")]
    pub(crate) fn set_fail_records_for_tests(&self, fail: bool) {
        self.fail_records.store(fail, Ordering::Release);
        self.wake.notify_all();
    }

    #[cfg(feature = "test-fixtures")]
    pub(crate) fn panic_once_for_tests(&self) {
        self.panic_once.store(true, Ordering::Release);
        self.wake.notify_all();
    }

    fn paused(&self) -> bool {
        #[cfg(feature = "test-fixtures")]
        return self.paused.load(Ordering::Acquire);
        #[cfg(not(feature = "test-fixtures"))]
        false
    }

    fn injected_storage_failure(&self) -> Result<()> {
        #[cfg(feature = "test-fixtures")]
        if self.fail_writes.load(Ordering::Acquire) {
            return Err(WorkflowError::storage(
                "injected held-record storage failure",
            ));
        }
        Ok(())
    }

    fn injected_record_failure(&self) -> Result<()> {
        #[cfg(feature = "test-fixtures")]
        {
            if self.panic_once.swap(false, Ordering::AcqRel) {
                panic!("injected held-record writer panic");
            }
            if self.fail_records.load(Ordering::Acquire) {
                return Err(WorkflowError::internal("injected held-record failure"));
            }
        }
        Ok(())
    }
}

fn line_of(record: &HeldRecord) -> Vec<u8> {
    let mut line = serde_json::to_vec(record).unwrap_or_default();
    line.push(b'\n');
    line
}

/// The journal, owned by the writer thread alone.
struct Journal {
    path: PathBuf,
    file: Option<std::fs::File>,
    /// Appends that failed (the batch is committed all the same).
    append_failures: u64,
}

impl Journal {
    fn append(&mut self, records: &[HeldRecord]) {
        if records.is_empty() {
            return;
        }
        let appended = (|| -> std::io::Result<()> {
            if self.file.is_none() {
                self.file = Some(
                    std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&self.path)?,
                );
            }
            let f = self.file.as_mut().expect("opened above");
            let mut lines = Vec::new();
            for r in records {
                lines.extend_from_slice(&line_of(r));
            }
            f.write_all(&lines)?;
            f.flush()
        })();
        if let Err(e) = appended {
            self.append_failures += 1;
            self.file = None;
            tracing::warn!(
                error = %e,
                failures = self.append_failures,
                "appending to the held-decision journal failed; the batch is committed without it"
            );
        }
    }

    fn empty(&mut self) {
        let emptied = match self.file.as_mut() {
            Some(f) => f.set_len(0),
            None => std::fs::File::create(&self.path).map(drop),
        };
        if let Err(e) = emptied {
            self.file = None;
            tracing::warn!(error = %e, "emptying the held-decision journal failed");
        }
    }
}

/// The writer thread: journals and commits queued records in batches; on a storage failure,
/// puts the store in trouble and tries again every [`RETRY`] (a probe write when nothing is
/// queued) until a write succeeds; writes the runs' notes. Ends once the store is gone.
///
/// It waits on the recorder alone and holds the store only while it writes, so a store whose
/// last user dropped it closes at once.
fn writer(weak: &Weak<WorkflowStore>, rec: &Arc<HeldRecorder>) {
    let mut journal = Journal {
        path: rec.journal_path.clone(),
        file: None,
        append_failures: 0,
    };
    loop {
        // The next batch (cloned: it stays queued, and so findable, until it is written).
        let batch: Option<Vec<(HeldRecord, bool)>> = {
            let mut q = lock(&rec.queue);
            loop {
                let owes_notes = {
                    let n = lock(&rec.notes);
                    (rec.in_trouble() && !n.to_tell.is_subset(&n.told))
                        || (!rec.in_trouble() && !n.recovered.is_empty())
                };
                if !rec.paused() {
                    if !q.is_empty() {
                        // A record that failed for another reason goes alone, so it fails alone.
                        let alone = q.front().is_some_and(|f| f.failures > 0);
                        let take = if alone { 1 } else { BATCH.min(q.len()) };
                        break Some(
                            q.iter()
                                .take(take)
                                .map(|e| (e.record.clone(), e.journaled))
                                .collect(),
                        );
                    }
                    if rec.in_trouble() || owes_notes {
                        break None;
                    }
                }
                let (g, _) = rec
                    .wake
                    .wait_timeout(q, Duration::from_millis(500))
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                q = g;
                if weak.strong_count() == 0 {
                    // The store is gone: nothing more to write.
                    return;
                }
            }
        };
        let Some(store) = weak.upgrade() else { return };

        let written = match &batch {
            Some(batch) => {
                let fresh: Vec<HeldRecord> = batch
                    .iter()
                    .filter(|(_, journaled)| !journaled)
                    .map(|(r, _)| r.clone())
                    .collect();
                journal.append(&fresh);
                {
                    let mut q = lock(&rec.queue);
                    for e in q.iter_mut().take(batch.len()) {
                        e.journaled = true;
                    }
                }
                rec.injected_storage_failure().and_then(|()| {
                    store
                        .tx_commit_or_rollback_no_flush(|tx| {
                            for (r, _) in batch {
                                rec.injected_record_failure()?;
                                write_record(tx, r)?;
                            }
                            Ok(TxOutcome::<(), ()>::Commit(()))
                        })
                        .map(drop)
                })
            }
            None if rec.in_trouble() => rec.injected_storage_failure().and_then(|()| {
                store
                    .tx_commit_or_rollback_no_flush(|tx| {
                        probe(tx)?;
                        Ok(TxOutcome::<(), ()>::Commit(()))
                    })
                    .map(drop)
            }),
            None => Ok(()),
        };

        match written {
            Ok(()) => {
                if let Some(batch) = &batch {
                    let mut q = lock(&rec.queue);
                    let mut pending = lock(&rec.pending);
                    for (r, _) in batch {
                        if q.front()
                            .is_some_and(|f| f.record.decision_key == r.decision_key)
                        {
                            q.pop_front();
                        }
                        pending.remove(&r.decision_key);
                    }
                    if !q.iter().any(|e| e.journaled) {
                        journal.empty();
                    }
                    drop(pending);
                    drop(q);
                    WorkflowStore::schedule_flush(&store);
                }
                {
                    // Under the notes' lock: a trouble set meanwhile keeps its runs to tell.
                    let mut n = lock(&rec.notes);
                    if rec.trouble.swap(false, Ordering::AcqRel) {
                        tracing::info!(
                            "held tool-call decisions are saved again; automatic approvals resume"
                        );
                        let told: Vec<String> = n.told.drain().collect();
                        n.recovered.extend(told);
                        n.to_tell.clear();
                    }
                }
                rec.wake.notify_all();
            }
            Err(e) if e.is_storage_failure() => {
                let runs = batch
                    .iter()
                    .flatten()
                    .filter_map(|(r, _)| r.workflow_id.as_deref());
                HeldRecorder::set_trouble_telling(&store, &e, runs);
            }
            Err(e) => {
                // Not the storage's: the record is tried alone, then quarantined.
                let mut q = lock(&rec.queue);
                let quarantined = match q.front_mut() {
                    Some(front) => {
                        front.failures += 1;
                        front.failures >= MAX_ATTEMPTS
                    }
                    None => false,
                };
                if quarantined {
                    if let Some(dropped) = q.pop_front() {
                        lock(&rec.pending).remove(&dropped.record.decision_key);
                        let count = rec.quarantined.fetch_add(1, Ordering::Relaxed) + 1;
                        tracing::error!(
                            error = %e,
                            decision_key = %dropped.record.decision_key,
                            quarantined = count,
                            "a held tool-call record failed {MAX_ATTEMPTS} times for a reason \
                             other than storage and was dropped"
                        );
                    }
                    if !q.iter().any(|e| e.journaled) {
                        journal.empty();
                    }
                }
                drop(q);
                rec.wake.notify_all();
            }
        }

        tell(&store);
        drop(store);
        if rec.in_trouble() {
            let q = lock(&rec.queue);
            let _ = rec.wake.wait_timeout(q, RETRY);
        }
    }
}

/// Writes the notes the runs are owed, in order (the writer alone calls it): the trouble while
/// it lasts, the recovery once it is over. A note not stored is tried again on the next pass.
fn tell(store: &Arc<WorkflowStore>) {
    let rec = &store.held;
    let (kind, text, owed): (&str, &str, Vec<String>) = {
        let mut n = lock(&rec.notes);
        if rec.in_trouble() {
            // A run whose recovery note is not stored yet still believes the last trouble goes
            // on: it is not told again, and is told of the recovery when this trouble ends.
            let still_told: Vec<String> = n
                .recovered
                .iter()
                .filter(|id| n.to_tell.contains(*id))
                .cloned()
                .collect();
            for id in still_told {
                n.recovered.remove(&id);
                n.told.insert(id);
            }
            (
                NOTE_STORAGE_FAILED,
                STORAGE_FAILED_TEXT,
                n.to_tell.difference(&n.told).cloned().collect(),
            )
        } else {
            (
                NOTE_STORAGE_RECOVERED,
                STORAGE_RECOVERED_TEXT,
                n.recovered.iter().cloned().collect(),
            )
        }
    };
    for id in owed {
        match note(store, &id, kind, text) {
            Ok(()) => {
                let mut n = lock(&rec.notes);
                n.recovered.remove(&id);
                if kind == NOTE_STORAGE_FAILED {
                    n.told.insert(id);
                }
            }
            // The storage refused it: tried again after the next [`RETRY`].
            Err(e) if e.is_storage_failure() => {
                HeldRecorder::set_trouble(store, &e);
                return;
            }
            // Anything else (the run is gone): this note is not owed any more.
            Err(_) => {
                let mut n = lock(&rec.notes);
                n.recovered.remove(&id);
                n.to_tell.remove(&id);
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

/// A Tamma note in run `workflow_id`'s thread.
fn note(store: &Arc<WorkflowStore>, workflow_id: &str, kind: &str, text: &str) -> Result<()> {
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
            Ok(())
        }
        Err(e) => {
            tracing::warn!(error = %e, kind, "a held-decision note could not be stored");
            Err(e)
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
