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
//! - **A torn append is cut back.** An append that fails part-way drops the file handle and
//!   cuts the journal back to its length before the write, so the journal never keeps half a
//!   line. A torn tail that a kill left anyway is dropped at the next start, with a WARN that
//!   counts the lines dropped.
//! - **A record that cannot be written is parked.** After [`MAX_ATTEMPTS`] failed writes (about
//!   [`MAX_ATTEMPTS`] × [`RETRY`], 5 s) a record is moved to the dead-letter file
//!   [`DEAD_LETTER_FILE`] (fsynced), logged, and named to the Orchestrator in its run's thread
//!   (`approvals.record_parked`). It is never queued again, also not at the next start. Automatic
//!   approvals stay off until a separate probe write succeeds.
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
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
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

/// Failed writes of one record before it is parked in [`DEAD_LETTER_FILE`]: with [`RETRY`]
/// between tries, about 5 s.
pub(crate) const MAX_ATTEMPTS: u32 = 20;

/// Records that could never be written, one JSON line each (fsynced), in the workflow directory.
pub(crate) const DEAD_LETTER_FILE: &str = "held-decisions.parked";

/// How long [`HeldRecorder::drain`] waits for the queue to empty.
pub(crate) const DRAIN_DEADLINE: Duration = Duration::from_secs(2);

/// The WARN event for a rules decision over its measured target. It never changes the outcome.
pub const DECISION_TARGET_MISSED: &str = "DECISION.TARGET.MISSED";
/// A held call denied with no rules audit of its own (cancelled, expired while it waited, its
/// run no longer active, a refusal before the rules ran): its terminal row was written.
pub const DECISION_HELD_DENIED: &str = "DECISION.HELD.DENIED";

/// Thread-note kinds the Orchestrator reads when automatic approvals stop and resume.
pub const NOTE_STORAGE_FAILED: &str = "approvals.storage_failed";
pub const NOTE_STORAGE_RECOVERED: &str = "approvals.storage_recovered";
pub const NOTE_RECORD_PARKED: &str = "approvals.record_parked";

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
    /// The parked-record (dead-letter) file beside the journal.
    parked_path: PathBuf,
    journal_file: HeldFile,
    parked_file: HeldFile,
    journal: Mutex<Journal>,
    queue: Mutex<Queue>,
    /// Wakes the writer (a new record) and [`Self::drain`] (a record written).
    wake: Condvar,
    /// Allowed calls whose record is not written yet, by decision key: the rules' time.
    pending: Mutex<HashMap<String, u64>>,
    /// A write failed and no later one has succeeded.
    trouble: AtomicBool,
    /// Runs told about the trouble and not yet told it ended. An id leaves only once its
    /// recovered note is stored.
    noted: Mutex<HashSet<String>>,
    /// Parked-record notes not stored yet: (run id, text).
    parked_notes: Mutex<Vec<(String, String)>>,
    /// A record was parked: only a probe write ends the trouble.
    needs_probe: AtomicBool,
    /// Failed writes before a record is parked ([`MAX_ATTEMPTS`]; tests lower it).
    max_attempts: AtomicU32,
    writer_started: AtomicBool,
    #[cfg(feature = "test-fixtures")]
    paused: AtomicBool,
    #[cfg(feature = "test-fixtures")]
    fail_writes: AtomicBool,
    /// Test-only: fail record writes but let probes through.
    #[cfg(feature = "test-fixtures")]
    fail_records_only: AtomicBool,
    /// Test-only: the next appends write half a line, then fail.
    #[cfg(feature = "test-fixtures")]
    tear_appends: AtomicBool,
    /// Test-only: held refusal and ask commits fail.
    #[cfg(feature = "test-fixtures")]
    fail_commits: AtomicBool,
    /// Test-only: the rules' own commit of a held decision fails; the denial written after it
    /// (`record_held_denial`) still commits.
    #[cfg(feature = "test-fixtures")]
    fail_rules_commits: AtomicBool,
    /// Test-only: Orchestrator notes fail.
    #[cfg(feature = "test-fixtures")]
    fail_notes: AtomicBool,
    /// Test-only: a park's fsync fails (after its line was written).
    #[cfg(any(test, feature = "test-fixtures"))]
    fail_park_syncs: AtomicBool,
    /// Test-only: a park writes half its line, then fails (a full disk).
    #[cfg(any(test, feature = "test-fixtures"))]
    tear_parks: AtomicBool,
    /// Test-only: how long each Orchestrator note waits before it is stored (milliseconds), so a
    /// test cannot pass by reading notes before the writer has stored them.
    #[cfg(feature = "test-fixtures")]
    note_delay_ms: std::sync::atomic::AtomicU64,
    /// Test-only: notes refused by the injected failure, and notes stored, by kind: what a test
    /// waits on instead of a sleep.
    #[cfg(feature = "test-fixtures")]
    note_failures: std::sync::atomic::AtomicUsize,
    #[cfg(feature = "test-fixtures")]
    notes_stored: Mutex<HashMap<String, usize>>,
}

impl HeldRecorder {
    pub(crate) fn new(dir: &Path) -> Self {
        let journal_path = dir.join(JOURNAL_FILE);
        let parked_path = dir.join(DEAD_LETTER_FILE);
        Self {
            journal_file: HeldFile::new("journal", &journal_path),
            parked_file: HeldFile::new("parked", &parked_path),
            journal_path,
            parked_path,
            journal: Mutex::new(Journal::default()),
            queue: Mutex::new(Queue::default()),
            wake: Condvar::new(),
            pending: Mutex::new(HashMap::new()),
            trouble: AtomicBool::new(false),
            noted: Mutex::new(HashSet::new()),
            parked_notes: Mutex::new(Vec::new()),
            needs_probe: AtomicBool::new(false),
            max_attempts: AtomicU32::new(MAX_ATTEMPTS),
            writer_started: AtomicBool::new(false),
            #[cfg(feature = "test-fixtures")]
            paused: AtomicBool::new(false),
            #[cfg(feature = "test-fixtures")]
            fail_writes: AtomicBool::new(false),
            #[cfg(feature = "test-fixtures")]
            fail_records_only: AtomicBool::new(false),
            #[cfg(feature = "test-fixtures")]
            tear_appends: AtomicBool::new(false),
            #[cfg(feature = "test-fixtures")]
            fail_commits: AtomicBool::new(false),
            #[cfg(feature = "test-fixtures")]
            fail_rules_commits: AtomicBool::new(false),
            #[cfg(feature = "test-fixtures")]
            fail_notes: AtomicBool::new(false),
            #[cfg(any(test, feature = "test-fixtures"))]
            fail_park_syncs: AtomicBool::new(false),
            #[cfg(any(test, feature = "test-fixtures"))]
            tear_parks: AtomicBool::new(false),
            #[cfg(feature = "test-fixtures")]
            note_delay_ms: std::sync::atomic::AtomicU64::new(0),
            #[cfg(feature = "test-fixtures")]
            note_failures: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(feature = "test-fixtures")]
            notes_stored: Mutex::new(HashMap::new()),
        }
    }

    /// At start: queues every journaled record that was not parked (a later write skips one
    /// the store already holds), and rewrites the journal with just them, so no cut-short line
    /// stays in it; a WARN counts the lines dropped. Returns how many were queued.
    pub(crate) fn load(&self) -> usize {
        let raw = match std::fs::read(&self.journal_path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return 0,
            Err(e) => {
                tracing::error!(error = %e, "reading the held-decision journal failed");
                return 0;
            }
        };
        let parked = self.parked_keys();
        let mut records: Vec<HeldRecord> = Vec::new();
        let mut dropped = 0usize;
        for line in raw.split(|b| *b == b'\n').filter(|line| !line.is_empty()) {
            match serde_json::from_slice::<HeldRecord>(line) {
                Ok(r) if parked.contains(&r.decision_key) => {}
                Ok(r) => records.push(r),
                Err(_) => dropped += 1,
            }
        }
        if dropped > 0 {
            tracing::warn!(
                dropped,
                "the held-decision journal held {dropped} unreadable line(s), a cut-off append; \
                 they are dropped"
            );
        }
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

    /// Appends one line. A write that fails part-way drops the handle and cuts the journal back
    /// to its length before the write, so no half line stays in it.
    fn append(&self, journal: &mut Journal, record: &HeldRecord) -> std::io::Result<()> {
        let line = line_of(record);
        let appended = (|| {
            let f = match journal.file.take() {
                Some(f) => f,
                None => std::fs::OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(false)
                    .open(&self.journal_path)?,
            };
            let f = journal.file.insert(f);
            let before = f.seek(SeekFrom::End(0))?;
            if let Err(e) = self.write_line(f, &line) {
                if let Err(cut) = f.set_len(before) {
                    tracing::warn!(
                        error = %cut,
                        "cutting a torn held-decision journal append failed"
                    );
                }
                journal.file = None;
                return Err(e);
            }
            Ok(())
        })();
        record_held_file_written(&self.journal_file, line.len(), appended.is_ok());
        appended
    }

    fn write_line(&self, f: &mut std::fs::File, line: &[u8]) -> std::io::Result<()> {
        #[cfg(feature = "test-fixtures")]
        if self.tear_appends.load(Ordering::Acquire) {
            f.write_all(&line[..line.len() / 2])?;
            return Err(std::io::Error::other("injected torn journal append"));
        }
        f.write_all(line)
    }

    /// The decision keys of parked records.
    fn parked_keys(&self) -> HashSet<String> {
        let Ok(raw) = std::fs::read(&self.parked_path) else {
            return HashSet::new();
        };
        raw.split(|b| *b == b'\n')
            .filter_map(|line| serde_json::from_slice::<HeldRecord>(line).ok())
            .map(|r| r.decision_key)
            .collect()
    }

    /// Moves `record` to the dead-letter file (fsynced). On success it is off the queue and
    /// will never be written or queued again. A write that fails part-way (a full disk) is cut
    /// back, as a journal append is, so the file only holds whole lines. A retry after a failed
    /// fsync may find its line already in the file: it syncs it, never writes it twice.
    fn park(&self, record: &HeldRecord) -> std::io::Result<()> {
        let line = line_of(record);
        let parked = (|| {
            let already = self.parked_keys().contains(&record.decision_key);
            // `write` and a seek to the end, not `append`: on Windows an append-only handle
            // cannot cut the file back (`set_len`).
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(false)
                .open(&self.parked_path)?;
            if !already {
                let before = f.seek(SeekFrom::End(0))?;
                if let Err(e) = self.write_parked_line(&mut f, &line) {
                    if let Err(cut) = f.set_len(before) {
                        tracing::warn!(error = %cut, "cutting a torn parked-record write failed");
                    }
                    return Err(e);
                }
            }
            self.sync_parked(&f)
        })();
        record_held_file_written(&self.parked_file, line.len(), parked.is_ok());
        parked?;
        let mut q = lock(&self.queue);
        if q.records
            .front()
            .is_some_and(|f| f.decision_key == record.decision_key)
        {
            q.records.pop_front();
        }
        drop(q);
        self.written(&record.decision_key);
        Ok(())
    }

    fn write_parked_line(&self, f: &mut std::fs::File, line: &[u8]) -> std::io::Result<()> {
        #[cfg(any(test, feature = "test-fixtures"))]
        if self.tear_parks.load(Ordering::Acquire) {
            f.write_all(&line[..line.len() / 2])?;
            return Err(std::io::Error::other("injected torn parked-record write"));
        }
        f.write_all(line)
    }

    fn sync_parked(&self, f: &std::fs::File) -> std::io::Result<()> {
        #[cfg(any(test, feature = "test-fixtures"))]
        if self.fail_park_syncs.load(Ordering::Acquire) {
            return Err(std::io::Error::other("injected parked-file fsync failure"));
        }
        f.sync_all()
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

    #[cfg(feature = "test-fixtures")]
    pub(crate) fn set_fail_records_only_for_tests(&self, fail: bool) {
        self.fail_records_only.store(fail, Ordering::Release);
        self.wake.notify_all();
    }

    #[cfg(feature = "test-fixtures")]
    pub(crate) fn set_tear_appends_for_tests(&self, tear: bool) {
        self.tear_appends.store(tear, Ordering::Release);
    }

    #[cfg(feature = "test-fixtures")]
    pub(crate) fn set_fail_commits_for_tests(&self, fail: bool) {
        self.fail_commits.store(fail, Ordering::Release);
    }

    #[cfg(feature = "test-fixtures")]
    pub(crate) fn set_fail_rules_commits_for_tests(&self, fail: bool) {
        self.fail_rules_commits.store(fail, Ordering::Release);
    }

    /// Test-only: notes the injected failure refused so far.
    #[cfg(feature = "test-fixtures")]
    pub(crate) fn note_failures_for_tests(&self) -> usize {
        self.note_failures.load(Ordering::Acquire)
    }

    /// Test-only: notes of `kind` stored so far.
    #[cfg(feature = "test-fixtures")]
    pub(crate) fn notes_stored_for_tests(&self, kind: &str) -> usize {
        lock(&self.notes_stored).get(kind).copied().unwrap_or(0)
    }

    /// Test-only: every Orchestrator note waits `delay` before it is stored.
    #[cfg(feature = "test-fixtures")]
    pub(crate) fn set_note_delay_for_tests(&self, delay: Duration) {
        self.note_delay_ms.store(
            u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
            Ordering::Release,
        );
    }

    #[cfg(feature = "test-fixtures")]
    pub(crate) fn set_fail_notes_for_tests(&self, fail: bool) {
        self.fail_notes.store(fail, Ordering::Release);
    }

    #[cfg(feature = "test-fixtures")]
    pub(crate) fn set_max_attempts_for_tests(&self, n: u32) {
        self.max_attempts.store(n.max(1), Ordering::Release);
    }

    #[cfg(feature = "test-fixtures")]
    pub(crate) fn parked_keys_for_tests(&self) -> HashSet<String> {
        self.parked_keys()
    }

    /// The rules' own commit of a held decision, failed by tests as a broken store would: with
    /// every held commit, or with only this one.
    pub(crate) fn injected_rules_commit_failure(&self) -> Result<()> {
        #[cfg(feature = "test-fixtures")]
        if self.fail_rules_commits.load(Ordering::Acquire) {
            return Err(crate::error::WorkflowError::internal(
                "injected held-decision rules commit failure",
            ));
        }
        self.injected_commit_failure()
    }

    #[cfg(feature = "test-fixtures")]
    pub(crate) fn queued_for_tests(&self) -> usize {
        lock(&self.queue).records.len()
    }

    /// A held refusal's or ask's own commit, failed by tests as a broken store would.
    pub(crate) fn injected_commit_failure(&self) -> Result<()> {
        #[cfg(feature = "test-fixtures")]
        if self.fail_commits.load(Ordering::Acquire) {
            return Err(crate::error::WorkflowError::internal(
                "injected held-decision commit failure",
            ));
        }
        Ok(())
    }

    #[cfg(feature = "test-fixtures")]
    fn injected_note_failure(&self) -> bool {
        let fail = self.fail_notes.load(Ordering::Acquire);
        if fail {
            self.note_failures.fetch_add(1, Ordering::AcqRel);
        }
        fail
    }

    #[cfg(not(feature = "test-fixtures"))]
    #[allow(clippy::unused_self)]
    fn injected_note_failure(&self) -> bool {
        false
    }

    fn injected_record_failure(&self) -> Result<()> {
        #[cfg(feature = "test-fixtures")]
        if self.fail_records_only.load(Ordering::Acquire) {
            return Err(crate::error::WorkflowError::internal(
                "injected held-record write failure",
            ));
        }
        self.injected_failure()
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
/// succeeds. A record that fails [`MAX_ATTEMPTS`] times is parked, and then only a probe write
/// ends the trouble. Ends once the store is gone.
fn writer(weak: &Weak<WorkflowStore>) {
    enum Next {
        Record(Box<HeldRecord>),
        Probe,
    }
    // Failed writes of the record at the front of the queue: its decision key and the count.
    let mut attempts: Option<(String, u32)> = None;
    loop {
        let next = {
            let Some(store) = weak.upgrade() else { return };
            let rec = &store.held;
            let mut q = lock(&rec.queue);
            loop {
                if !rec.paused() {
                    if rec.needs_probe.load(Ordering::Acquire) {
                        break Next::Probe;
                    }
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
            Next::Record(r) => store.held.injected_record_failure().and_then(|()| {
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
                attempts = None;
                match &next {
                    Next::Record(r) => {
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
                    Next::Probe => store.held.needs_probe.store(false, Ordering::Release),
                }
                if store.held.trouble.swap(false, Ordering::AcqRel) {
                    tracing::info!(
                        "held tool-call decisions are saved again; automatic approvals resume"
                    );
                }
                if !store.held.in_trouble() {
                    send_due_notes(&store);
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
                    let tries = match attempts.take() {
                        Some((key, n)) if key == r.decision_key => n + 1,
                        _ => 1,
                    };
                    if tries >= store.held.max_attempts.load(Ordering::Acquire) {
                        park_and_report(&store, r, tries);
                    } else {
                        attempts = Some((r.decision_key.clone(), tries));
                    }
                }
                store.held.wake.notify_all();
                let q = lock(&store.held.queue);
                let _ = store.held.wake.wait_timeout(q, RETRY);
            }
        }
    }
}

/// Parks a record that failed `tries` writes: logged, named to its run's Orchestrator once
/// storing works again, and a probe write required before automatic approvals resume. A record
/// whose parking fails stays queued and is tried again.
fn park_and_report(store: &Arc<WorkflowStore>, r: &HeldRecord, tries: u32) {
    if let Err(e) = store.held.park(r) {
        tracing::error!(
            error = %e,
            decision_key = %r.decision_key,
            "parking a held tool-call record failed; it stays queued"
        );
        return;
    }
    store.held.needs_probe.store(true, Ordering::Release);
    tracing::error!(
        decision_key = %r.decision_key,
        run = %r.run_id,
        tries,
        "a held tool-call record could not be saved; it is parked in {DEAD_LETTER_FILE}"
    );
    if let Some(id) = r.workflow_id.as_deref().filter(|id| !id.is_empty()) {
        lock(&store.held.parked_notes).push((id.to_owned(), parked_text(r, tries)));
    }
}

fn parked_text(r: &HeldRecord, tries: u32) -> String {
    let field = |k: &str| r.payload[k].as_str().unwrap_or("unknown").to_owned();
    format!(
        "Tamma approved the tool call {} ({}, decision {}) but could not save its record after \
         {tries} tries, so the record is set aside in {DEAD_LETTER_FILE}. The call itself was \
         approved.",
        field("toolCall"),
        field("actionKey"),
        r.decision_key,
    )
}

/// The notes owed once storing works: the end of the trouble to each run told of it, and each
/// parked record. A note leaves the list only once it is stored.
fn send_due_notes(store: &Arc<WorkflowStore>) {
    let due: Vec<(String, String)> = std::mem::take(&mut *lock(&store.held.parked_notes));
    let left: Vec<(String, String)> = due
        .into_iter()
        .filter(|(id, text)| !note(store, id, NOTE_RECORD_PARKED, text))
        .collect();
    lock(&store.held.parked_notes).extend(left);
    let told: Vec<String> = lock(&store.held.noted).iter().cloned().collect();
    for id in told {
        if note(store, &id, NOTE_STORAGE_RECOVERED, STORAGE_RECOVERED_TEXT) {
            lock(&store.held.noted).remove(&id);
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

/// A terminal refusal or expiry of `decision_key`, written before it is answered. An open
/// (`escalated`) row becomes terminal; a row already decided is never overwritten.
pub(crate) fn record_terminal_denial(
    tx: &Connection,
    decision_key: &str,
    state: &str,
    reason: &str,
    decision_ms: u64,
    now: &str,
    workflow: Option<&crate::engine::WorkflowRow>,
) -> Result<()> {
    let changed = tx
        .prepare_cached(
            "INSERT INTO held_tool_decisions
             (decision_key, state, decider, reason, decision_ms, deadline_exceeded, updated_at)
         VALUES (?1, ?2, 'rules', ?3, ?4, 0, ?5)
         ON CONFLICT(decision_key) DO UPDATE SET
             state = excluded.state,
             decider = excluded.decider,
             reason = excluded.reason,
             decision_ms = excluded.decision_ms,
             updated_at = excluded.updated_at
         WHERE held_tool_decisions.state NOT IN ('proceed', 'refuse', 'expired')",
        )?
        .execute(rusqlite::params![
            decision_key,
            state,
            reason,
            i64::try_from(decision_ms).unwrap_or(i64::MAX),
            now,
        ])?;
    // Recorded only when the row changed: a decided row is kept, and so is its own record.
    if changed == 1 {
        ev(
            DECISION_HELD_DENIED,
            json!({
                "decisionKey": decision_key,
                "state": state,
                "reason": reason,
                "decisionMs": decision_ms,
            }),
        )
        .tag("projectId", workflow.map_or("", |w| w.project_id.as_str()))
        .tag(
            "workflowId",
            workflow.map_or("", |w| w.workflow_id.as_str()),
        )
        .emit(tx)?;
    }
    Ok(())
}

/// One held-decision file as its `ACT.STATE.WRITTEN` shows it, worked out once when the
/// recorder is made (never under the journal's lock on an allow).
#[derive(Debug)]
struct HeldFile {
    /// `journal` or `parked`.
    file: &'static str,
    /// The path as an act event shows it.
    shown: String,
    /// The rate limit's keys, per status: a failure never folds into a success.
    key_ok: String,
    key_failed: String,
}

impl HeldFile {
    fn new(file: &'static str, path: &Path) -> Self {
        let raw = path.to_string_lossy();
        Self {
            file,
            shown: tamma_core::act_events::shown_path(&raw, None),
            key_ok: format!("{raw}\0ok"),
            key_failed: format!("{raw}\0failed"),
        }
    }
}

/// [`tamma_core::act_events::STATE_WRITTEN`] for one append to a held-decision file: which
/// file, how many bytes, and whether the append succeeded. Appends of one file and status fold
/// into a count (a park the disk keeps refusing is retried every 250 ms); a failure never folds
/// into a success.
fn record_held_file_written(file: &HeldFile, bytes: usize, ok: bool) {
    let mut body = serde_json::Map::new();
    body.insert("file".into(), json!(file.file));
    body.insert("path".into(), json!(file.shown));
    body.insert("bytes".into(), json!(bytes));
    body.insert("status".into(), json!(if ok { "ok" } else { "failed" }));
    tamma_core::act_own::record(tamma_core::act_own::OwnAct {
        event_type: tamma_core::act_events::STATE_WRITTEN,
        action_id: "fs.write",
        key: if ok {
            file.key_ok.clone()
        } else {
            file.key_failed.clone()
        },
        body,
        fold: true,
    });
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
    if store.held.injected_note_failure() {
        tracing::warn!(kind, "a held-decision note could not be stored (injected)");
        return false;
    }
    #[cfg(feature = "test-fixtures")]
    {
        let ms = store.held.note_delay_ms.load(Ordering::Acquire);
        if ms > 0 {
            std::thread::sleep(Duration::from_millis(ms));
        }
    }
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
            #[cfg(feature = "test-fixtures")]
            {
                *lock(&store.held.notes_stored)
                    .entry(kind.to_owned())
                    .or_default() += 1;
            }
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::disallowed_types)]
mod tests {
    use super::*;

    fn record(key: &str) -> HeldRecord {
        HeldRecord {
            decision_key: key.to_owned(),
            project_id: "proj".to_owned(),
            run_id: "standalone".to_owned(),
            workflow_id: None,
            audit_id: format!("audit-{key}"),
            payload: serde_json::json!({"outcome": "proceed"}),
            slow: None,
            decision_ms: 3,
            over_target: false,
            now: "2026-12-20T00:00:00Z".to_owned(),
        }
    }

    /// Runs `f` with WARN logs written to the returned buffer (this thread only).
    fn with_logs<T>(f: impl FnOnce() -> T) -> (T, String) {
        #[derive(Clone)]
        struct Sink(Arc<std::sync::Mutex<Vec<u8>>>);
        impl std::io::Write for Sink {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let logs = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = Sink(logs.clone());
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_ansi(false)
            .with_writer(move || sink.clone())
            .finish();
        let out = tracing::subscriber::with_default(subscriber, f);
        let text = String::from_utf8(logs.lock().unwrap().clone()).unwrap();
        (out, text)
    }

    #[test]
    fn load_drops_a_torn_tail_says_how_many_lines_and_rewrites_whole_lines_only() {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join(JOURNAL_FILE);
        let mut raw = line_of(&record("whole"));
        let torn = line_of(&record("torn"));
        raw.extend_from_slice(&torn[..torn.len() / 2]);
        std::fs::write(&journal, &raw).unwrap();

        let rec = HeldRecorder::new(dir.path());
        let (queued, logs) = with_logs(|| rec.load());

        assert_eq!(queued, 1);
        assert!(logs.contains("1 unreadable line"), "{logs}");
        assert_eq!(std::fs::read(&journal).unwrap(), line_of(&record("whole")));
        assert!(!journal.with_extension("journal.tmp").exists());
        assert_eq!(rec.pending("whole"), Some(3));
        assert_eq!(rec.pending("torn"), None);
    }

    /// Collects only the acts of the recorder in `dir`, by their key (the file's real path).
    /// An event's shown path cannot tell recorders apart: every temp folder shows redacted, so
    /// another test's recorder, running at the same time, would land in the count.
    fn collect_for(
        dir: &Path,
    ) -> (
        tamma_core::act_own::SinkGuard,
        Arc<std::sync::Mutex<Vec<tamma_core::act_own::OwnEvent>>>,
    ) {
        let mine = format!("{}{}", dir.to_string_lossy(), std::path::MAIN_SEPARATOR);
        tamma_core::act_own::collect_where(matrix_level, move |a| a.key.starts_with(&mine))
    }

    /// The `ACT.STATE.WRITTEN` events for one held-decision file (`journal` or `parked`) of
    /// the recorder at `shown`, as (status, coalesced count or 1, has `coalesced`).
    fn held_file_acts(
        seen: &std::sync::Mutex<Vec<tamma_core::act_own::OwnEvent>>,
        file: &str,
        shown: &str,
    ) -> Vec<(String, u64, bool)> {
        seen.lock()
            .unwrap()
            .iter()
            .filter(|e| {
                e.event_type == tamma_core::act_events::STATE_WRITTEN
                    && e.payload["file"] == file
                    && e.payload["path"] == shown
            })
            .map(|e| {
                (
                    e.payload["status"].as_str().unwrap().to_owned(),
                    e.payload["coalesced"].as_u64().unwrap_or(1),
                    e.payload.get("coalesced").is_some(),
                )
            })
            .collect()
    }

    /// The shipped matrix's level, as the daemon's sink gives it: `fs.write` is above
    /// `COALESCE_MAX_LEVEL`, so only an act marked foldable folds.
    fn matrix_level(action_id: &str) -> Option<u8> {
        tamma_decide::matrix::effective_level(action_id).map(|(level, _)| level)
    }

    #[test]
    fn fs_write_folds_only_when_its_act_is_marked_foldable() {
        let level = matrix_level("fs.write").expect("fs.write is in the shipped matrix");
        assert!(level > tamma_core::act_own::COALESCE_MAX_LEVEL, "{level}");
    }

    fn total(acts: &[(String, u64, bool)], status: &str) -> u64 {
        acts.iter().filter(|a| a.0 == status).map(|a| a.1).sum()
    }

    /// Journal appends are Tamma's own acts: kept ones fold into a count, and a failure is its
    /// own event, never folded into the kept ones.
    #[test]
    fn journal_appends_are_recorded_and_a_failure_is_never_folded_into_kept_ones() {
        let _lock = tamma_core::act_own::test_lock();
        let dir = tempfile::tempdir().unwrap();
        let (sink, seen) = collect_for(dir.path());
        let rec = HeldRecorder::new(dir.path());
        for i in 0..11 {
            rec.append(&mut lock(&rec.journal), &record(&format!("kept-{i}")))
                .unwrap();
        }
        rec.tear_appends.store(true, Ordering::Release);
        assert!(rec
            .append(&mut lock(&rec.journal), &record("lost"))
            .is_err());
        // Another recorder's appends, kept and failed, are not this one's.
        let other_dir = tempfile::tempdir().unwrap();
        let other = HeldRecorder::new(other_dir.path());
        other
            .append(&mut lock(&other.journal), &record("other-kept"))
            .unwrap();
        other.tear_appends.store(true, Ordering::Release);
        assert!(other
            .append(&mut lock(&other.journal), &record("other-lost"))
            .is_err());
        assert!(tamma_core::act_own::flush());
        drop(sink);

        let acts = held_file_acts(&seen, "journal", &rec.journal_file.shown);
        assert_eq!(total(&acts, "ok"), 11, "{acts:?}");
        let failed: Vec<_> = acts.iter().filter(|a| a.0 == "failed").collect();
        assert_eq!(failed.len(), 1, "{acts:?}");
        assert!(
            !failed[0].2,
            "a lone failure is not a folded count: {acts:?}"
        );
        let events = seen.lock().unwrap().clone();
        let one = events
            .iter()
            .find(|e| e.payload["file"] == "journal" && e.payload["status"] == "ok")
            .unwrap();
        let p = tamma_core::act_events::full(tamma_core::act_events::STATE_WRITTEN, &one.payload);
        assert_eq!(p["actionId"], "fs.write");
        assert_eq!(p["actor"], "tamma");
        assert_eq!(
            p["path"],
            tamma_core::act_events::shown_path(
                &dir.path().join(JOURNAL_FILE).to_string_lossy(),
                None
            )
        );
        assert_eq!(p["bytes"], line_of(&record("kept-0")).len() as u64);
    }

    /// A park the disk keeps refusing (the writer retries it every 250 ms) folds its failures:
    /// at most a burst of events, then counts.
    #[test]
    fn repeated_failed_parks_fold_into_a_count() {
        let _lock = tamma_core::act_own::test_lock();
        let dir = tempfile::tempdir().unwrap();
        let (sink, seen) = collect_for(dir.path());
        std::fs::create_dir(dir.path().join(DEAD_LETTER_FILE)).unwrap();
        let rec = HeldRecorder::new(dir.path());
        for _ in 0..12 {
            assert!(rec.park(&record("stuck")).is_err());
        }
        assert!(tamma_core::act_own::flush());
        drop(sink);

        let acts = held_file_acts(&seen, "parked", &rec.parked_file.shown);
        assert_eq!(total(&acts, "failed"), 12, "{acts:?}");
        assert_eq!(total(&acts, "ok"), 0, "{acts:?}");
        assert!(
            acts.len() <= tamma_core::act_own::BURST as usize + 1,
            "{} events for 12 failures: {acts:?}",
            acts.len()
        );
    }

    /// A park whose fsync fails may still have left its line on disk: the retry syncs it
    /// without writing it twice.
    #[test]
    fn a_park_retried_after_a_failed_fsync_writes_its_line_once() {
        let _lock = tamma_core::act_own::test_lock();
        let dir = tempfile::tempdir().unwrap();
        let (sink, seen) = collect_for(dir.path());
        let rec = HeldRecorder::new(dir.path());
        rec.fail_park_syncs.store(true, Ordering::Release);
        assert!(rec.park(&record("synced-late")).is_err());
        // Another test's recorder fails a park while this sink is in (what CI saw): it is
        // not this recorder's, so it is not counted.
        let other_dir = tempfile::tempdir().unwrap();
        let other = HeldRecorder::new(other_dir.path());
        other.tear_parks.store(true, Ordering::Release);
        assert!(other.park(&record("other")).is_err());
        rec.fail_park_syncs.store(false, Ordering::Release);
        rec.park(&record("synced-late")).unwrap();
        assert!(tamma_core::act_own::flush());
        drop(sink);

        let raw = std::fs::read(dir.path().join(DEAD_LETTER_FILE)).unwrap();
        assert_eq!(
            raw,
            line_of(&record("synced-late")),
            "one line, written once"
        );
        let acts = held_file_acts(&seen, "parked", &rec.parked_file.shown);
        assert_eq!(total(&acts, "failed"), 1, "{acts:?}");
        assert_eq!(total(&acts, "ok"), 1, "{acts:?}");
    }

    /// A park cut short part-way (a full disk) is cut back: the parked file only ever holds
    /// whole lines, and the retry writes one that reads back.
    #[test]
    fn a_torn_park_is_cut_back_to_whole_lines() {
        let dir = tempfile::tempdir().unwrap();
        let rec = HeldRecorder::new(dir.path());
        rec.park(&record("before")).unwrap();
        let whole = std::fs::read(dir.path().join(DEAD_LETTER_FILE)).unwrap();
        rec.tear_parks.store(true, Ordering::Release);
        assert!(rec.park(&record("torn")).is_err());
        assert_eq!(
            std::fs::read(dir.path().join(DEAD_LETTER_FILE)).unwrap(),
            whole,
            "the half line is cut back"
        );
        rec.tear_parks.store(false, Ordering::Release);
        rec.park(&record("torn")).unwrap();
        let raw = std::fs::read(dir.path().join(DEAD_LETTER_FILE)).unwrap();
        let keys: Vec<String> = raw
            .split(|b| *b == b'\n')
            .filter(|l| !l.is_empty())
            .map(|l| {
                serde_json::from_slice::<HeldRecord>(l)
                    .expect("every parked line is whole")
                    .decision_key
            })
            .collect();
        assert_eq!(keys, ["before", "torn"]);
    }

    #[test]
    fn load_never_queues_a_parked_record_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut raw = line_of(&record("parked"));
        raw.extend_from_slice(&line_of(&record("kept")));
        std::fs::write(dir.path().join(JOURNAL_FILE), &raw).unwrap();
        std::fs::write(
            dir.path().join(DEAD_LETTER_FILE),
            line_of(&record("parked")),
        )
        .unwrap();

        let rec = HeldRecorder::new(dir.path());
        let (queued, logs) = with_logs(|| rec.load());

        assert_eq!(queued, 1);
        assert!(!logs.contains("unreadable"), "{logs}");
        assert_eq!(rec.pending("parked"), None);
        assert_eq!(rec.pending("kept"), Some(3));
        let queue: Vec<String> = lock(&rec.queue)
            .records
            .iter()
            .map(|r| r.decision_key.clone())
            .collect();
        assert_eq!(queue, ["kept"]);
    }
}
