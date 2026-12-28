//! The [`Store`] handle: one dedicated blocking writer thread fed by a bounded mailbox, a small
//! pool of short-lived read connections, a commit-hint broadcast, and the blob store.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use tamma_core::{CommandId, EventFilter, PrincipalId, Seq, StateRoot};
use tokio::sync::broadcast;

use crate::append::{self, AppendOutcome, AppendRequest, Receipt};
use crate::blob::{is_valid_digest, BlobFiles, BlobLookup, BlobRef, Retention};
use crate::error::{Result, StoreError};
use crate::migrations;
use crate::projection;
use crate::query::{self, EventPage, EventQuery, Snapshot, SyncResponse};
use crate::shred::{self, Keyring, Opener, ShredReport, ShredScope};
use crate::telemetry::{
    CheckpointMode, CheckpointReport, EventFamily, EventGrowth, EventStats, StatsState,
    StoreTelemetry,
};

/// `PRAGMA synchronous` level for the writer connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Synchronous {
    /// WAL + NORMAL: durable across process crashes; the last commits may roll back on power
    /// loss. Default for interactive latency.
    Normal,
    /// WAL + FULL: every commit is fsynced before acknowledgement.
    Full,
}

impl Synchronous {
    fn pragma(self) -> &'static str {
        match self {
            Synchronous::Normal => "NORMAL",
            Synchronous::Full => "FULL",
        }
    }
}

/// Store tuning knobs.
#[derive(Debug, Clone)]
pub struct StoreConfig {
    pub synchronous: Synchronous,
    pub busy_timeout: Duration,
    /// Writer mailbox depth; a full mailbox returns [`StoreError::Overloaded`].
    pub writer_queue: usize,
    /// Pooled read connections kept warm.
    pub read_pool: usize,
    /// Largest single blob accepted.
    pub max_blob_bytes: u64,
    /// Total bytes of live expendable blobs before LRU eviction.
    pub expendable_blob_cap: u64,
    /// Byte budget for one page / delta of events.
    pub page_byte_budget: usize,
}

impl Default for StoreConfig {
    fn default() -> Self {
        StoreConfig {
            synchronous: Synchronous::Normal,
            busy_timeout: Duration::from_millis(5000),
            writer_queue: 1024,
            read_pool: 4,
            max_blob_bytes: 64 * 1024 * 1024,
            expendable_blob_cap: 512 * 1024 * 1024,
            page_byte_budget: query::DEFAULT_PAGE_BYTE_BUDGET,
        }
    }
}

impl StoreConfig {
    fn validate(&self) -> Result<()> {
        if self.writer_queue == 0 {
            return Err(StoreError::Invalid("writer_queue must be > 0".into()));
        }
        if self.expendable_blob_cap < self.max_blob_bytes {
            return Err(StoreError::Invalid(
                "expendable_blob_cap must be >= max_blob_bytes".into(),
            ));
        }
        Ok(())
    }
}

/// Effective connection settings, for health checks and tests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PragmaReport {
    pub journal_mode: String,
    pub synchronous: i64,
    pub foreign_keys: bool,
    pub busy_timeout_ms: i64,
}

/// Passive checkpoint and WAL health.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreDiagnostics {
    pub store_id: String,
    pub head: Seq,
    pub wal_bytes: u64,
    /// `1` when a reader blocked the passive checkpoint.
    pub checkpoint_busy: i64,
    pub checkpoint_log_frames: i64,
    pub checkpoint_checkpointed_frames: i64,
    pub live_expendable_blob_bytes: u64,
}

/// One materialized projection row returned in [`BootstrapSnapshot`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootstrapRow {
    pub id: String,
    pub status: String,
    pub state: serde_json::Value,
    pub created_seq: Seq,
    pub last_seq: Seq,
    pub updated_at: String,
}

/// Active projects and unfinished workflows read directly from the projection tables on connect
/// so a client hydrating only a bounded event tail never loses older projects or open runs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootstrapSnapshot {
    pub head: Seq,
    pub projects: Vec<BootstrapRow>,
    pub workflows: Vec<BootstrapRow>,
}

/// Outcome of startup blob reconciliation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconcileReport {
    pub temp_files_removed: usize,
    pub orphans_removed: usize,
    pub expendable_marked_expired: usize,
    pub required_missing: Vec<String>,
}

/// Result of an online export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupManifest {
    pub store_id: String,
    pub head: Seq,
    pub blobs: Vec<BlobRef>,
}

type Job = Box<dyn FnOnce(&mut Connection) + Send>;

struct Inner {
    db_path: PathBuf,
    config: StoreConfig,
    store_id: String,
    writer: Mutex<Option<SyncSender<Job>>>,
    writer_thread: Mutex<Option<JoinHandle<()>>>,
    readers: Mutex<Vec<Connection>>,
    hints: broadcast::Sender<Seq>,
    blobs: BlobFiles,
    keys: Arc<Keyring>,
    reconcile: ReconcileReport,
    stats: Arc<Mutex<StatsState>>,
    last_checkpoint: Mutex<Option<CheckpointReport>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        drop(lock(&self.writer).take());
        if let Some(handle) = lock(&self.writer_thread).take() {
            let _ = handle.join();
        }
    }
}

/// Cheaply clonable handle to the single-writer event store.
#[derive(Clone)]
pub struct Store {
    inner: Arc<Inner>,
}

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Store")
            .field("db_path", &self.inner.db_path)
            .field("store_id", &self.inner.store_id)
            .finish_non_exhaustive()
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn configure(conn: &Connection, config: &StoreConfig, writer: bool) -> Result<()> {
    conn.busy_timeout(config.busy_timeout)?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    if writer {
        let mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(StoreError::Corrupt(format!(
                "could not enable WAL (journal_mode = {mode}); is the state root on a local disk?"
            )));
        }
        conn.pragma_update(None, "synchronous", config.synchronous.pragma())?;
    } else {
        conn.pragma_update(None, "query_only", "ON")?;
    }
    Ok(())
}

const REPLAY_BATCH: usize = 512;
const REPLAY_CHECKPOINT_INTERVAL: u64 = 2_048;
const MAX_REPLAY_CHECKPOINTS: usize = 4;

/// Resumable historical projection. Periodic in-memory snapshots make backward scrubbing start
/// near the requested sequence instead of folding the entire log again. Each snapshot is a full
/// copy of the projection, so at most `MAX_REPLAY_CHECKPOINTS` are kept, spread across the folded
/// history: when one more is taken, every other one is dropped and the spacing doubles.
pub struct ReplaySession {
    mem: Connection,
    cursor: Seq,
    checkpoints: BTreeMap<Seq, Connection>,
    next_checkpoint: u64,
    interval: u64,
    /// The keyring epoch the folded state was read at; a shred since then starts over, so no
    /// erased payload survives in a session's projection or snapshots.
    epoch: Option<u64>,
}

impl fmt::Debug for ReplaySession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReplaySession")
            .field("cursor", &self.cursor)
            .field("checkpoints", &self.checkpoints.len())
            .finish_non_exhaustive()
    }
}

impl ReplaySession {
    pub fn new() -> Result<Self> {
        let mem = Connection::open_in_memory()?;
        mem.execute_batch(migrations::PROJECTION_SCHEMA)?;
        Ok(Self {
            mem,
            cursor: Seq::ZERO,
            checkpoints: BTreeMap::new(),
            next_checkpoint: REPLAY_CHECKPOINT_INTERVAL,
            interval: REPLAY_CHECKPOINT_INTERVAL,
            epoch: None,
        })
    }

    fn copy_projection(source: &Connection) -> Result<Connection> {
        let mut dest = Connection::open_in_memory()?;
        rusqlite::backup::Backup::new(source, &mut dest)?.run_to_completion(
            128,
            Duration::ZERO,
            None,
        )?;
        Ok(dest)
    }

    fn restore_before(&mut self, target: Seq) -> Result<()> {
        let nearest = self
            .checkpoints
            .range(..=target)
            .next_back()
            .map(|(seq, _)| *seq);
        if let Some(seq) = nearest {
            self.mem = Self::copy_projection(&self.checkpoints[&seq])?;
            self.cursor = seq;
        } else {
            // Start over from an empty projection but keep the later snapshots.
            let mem = Connection::open_in_memory()?;
            mem.execute_batch(migrations::PROJECTION_SCHEMA)?;
            self.mem = mem;
            self.cursor = Seq::ZERO;
        }
        Ok(())
    }

    fn checkpoint(&mut self) -> Result<()> {
        if self.cursor.get() < self.next_checkpoint {
            return Ok(());
        }
        let snapshot = Self::copy_projection(&self.mem)?;
        self.checkpoints.insert(self.cursor, snapshot);
        if self.checkpoints.len() > MAX_REPLAY_CHECKPOINTS {
            let keys = self.checkpoints.keys().copied().collect::<Vec<_>>();
            let last = keys.len() - 1;
            for (index, key) in keys.into_iter().enumerate() {
                if !index.is_multiple_of(2) && index != last {
                    self.checkpoints.remove(&key);
                }
            }
            self.interval = self.interval.saturating_mul(2);
        }
        self.next_checkpoint = self.cursor.get().saturating_add(self.interval);
        Ok(())
    }

    fn fold_to(&mut self, store: &Store, target: Seq) -> Result<Seq> {
        loop {
            let epoch = store.inner.keys.epoch();
            if self.epoch.is_some_and(|e| e != epoch) {
                *self = ReplaySession::new()?;
            }
            self.epoch = Some(epoch);
            let through = self.fold_once(store, target)?;
            // A shred while folding: some batches were read before it, so fold again.
            if store.inner.keys.epoch() == epoch {
                return Ok(through);
            }
        }
    }

    fn fold_once(&mut self, store: &Store, target: Seq) -> Result<Seq> {
        let through = target.min(store.head()?);
        if through < self.cursor {
            self.restore_before(through)?;
        }
        let all = EventFilter::all();
        while self.cursor < through {
            let after = self.cursor;
            let batch = store.read(|conn| {
                let mut opener = Opener::new(&store.inner.keys);
                query::matching_events(conn, &all, after, through, REPLAY_BATCH, &mut opener)
            })?;
            let Some(last) = batch.last() else {
                break;
            };
            for event in &batch {
                projection::apply(&self.mem, event)?;
            }
            self.cursor = last.seq;
            self.checkpoint()?;
        }
        Ok(through)
    }

    /// Bytes held by this session's snapshots (not counting the live projection).
    pub fn checkpoint_memory_bytes(&self) -> Result<u64> {
        self.checkpoints.values().try_fold(0u64, |total, conn| {
            let pages = conn.query_row("PRAGMA page_count", [], |row| row.get::<_, i64>(0))?;
            let page_size = conn.query_row("PRAGMA page_size", [], |row| row.get::<_, i64>(0))?;
            Ok(total.saturating_add(
                u64::try_from(pages.max(0))
                    .unwrap_or(0)
                    .saturating_mul(u64::try_from(page_size.max(0)).unwrap_or(0)),
            ))
        })
    }

    pub fn checkpoint_count(&self) -> usize {
        self.checkpoints.len()
    }

    /// Drops the oldest snapshot to free memory. Returns false when none is left.
    pub fn evict_checkpoint(&mut self) -> bool {
        let Some(oldest) = self.checkpoints.keys().next().copied() else {
            return false;
        };
        self.checkpoints.remove(&oldest);
        true
    }

    pub fn state_at(&mut self, store: &Store, target: Seq) -> Result<(Snapshot, String)> {
        let through = self.fold_to(store, target)?;
        let snapshot = query::snapshot_at(&self.mem, through, usize::MAX >> 1)?;
        Ok((snapshot, projection::digest(&self.mem)?))
    }

    /// Reads one projected row at `target` without materializing every projection table.
    pub fn projection_at(
        &mut self,
        store: &Store,
        target: Seq,
        aggregate: &str,
        id: &str,
    ) -> Result<(Seq, Option<projection::ProjectionRow>)> {
        let spec = projection::spec_for(aggregate)
            .ok_or_else(|| StoreError::Invalid(format!("unknown projection `{aggregate}`")))?;
        let through = self.fold_to(store, target)?;
        let row = projection::read_row(&self.mem, spec, id)?;
        Ok((through, row))
    }
}

/// One event type's count and payload bytes, then `(events, bytes)` since each cutoff.
type TypeRow = (String, u64, u64, Vec<(u64, u64)>);

impl Store {
    /// Opens the store inside a canonical state root (`tamma.db`, `blobs/`).
    pub fn open(root: &StateRoot, config: StoreConfig) -> Result<Store> {
        Self::open_at(&root.db_path(), &root.blobs_dir(), config)
    }

    /// Opens (creating and migrating) the store at explicit paths.
    pub fn open_at(db_path: &Path, blobs_dir: &Path, config: StoreConfig) -> Result<Store> {
        config.validate()?;
        let mut conn = Connection::open_with_flags(
            db_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        restrict_permissions(db_path);
        configure(&conn, &config, true)?;
        migrations::migrate(&mut conn)?;
        let store_id = ensure_store_id(&conn)?;
        let blobs = BlobFiles::new(blobs_dir)?;
        let reconcile = reconcile_blobs(&conn, &blobs)?;
        let keys = Arc::new(Keyring::load(&conn)?);

        let (tx, rx) = mpsc::sync_channel::<Job>(config.writer_queue);
        let thread = std::thread::Builder::new()
            .name("tamma-store-writer".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    // A panicking job drops its reply channel (the caller sees `Closed`) but
                    // must not take the writer down with it.
                    if std::panic::catch_unwind(AssertUnwindSafe(|| job(&mut conn))).is_err() {
                        tracing::error!("store writer job panicked");
                    }
                }
                let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE)");
            })?;
        let (hints, _) = broadcast::channel(1024);
        Ok(Store {
            inner: Arc::new(Inner {
                db_path: db_path.to_owned(),
                config,
                store_id,
                writer: Mutex::new(Some(tx)),
                writer_thread: Mutex::new(Some(thread)),
                readers: Mutex::new(Vec::new()),
                hints,
                blobs,
                keys,
                reconcile,
                stats: Arc::new(Mutex::new(StatsState::default())),
                last_checkpoint: Mutex::new(None),
            }),
        })
    }

    /// Stable identity of this store's history; cursors are only meaningful against it.
    pub fn store_id(&self) -> &str {
        &self.inner.store_id
    }

    pub fn config(&self) -> &StoreConfig {
        &self.inner.config
    }

    pub fn db_path(&self) -> &Path {
        &self.inner.db_path
    }

    /// What startup blob reconciliation did.
    pub fn reconcile_report(&self) -> &ReconcileReport {
        &self.inner.reconcile
    }

    /// Commit hints: the new head after every successful append.
    pub fn subscribe(&self) -> broadcast::Receiver<Seq> {
        self.inner.hints.subscribe()
    }

    fn submit(&self, job: Job) -> Result<()> {
        let guard = lock(&self.inner.writer);
        let sender = guard.as_ref().ok_or(StoreError::Closed)?;
        sender.try_send(job).map_err(|e| match e {
            TrySendError::Full(_) => StoreError::Overloaded,
            TrySendError::Disconnected(_) => StoreError::Closed,
        })
    }

    /// Runs `f` on the writer thread and waits for its result (blocking).
    fn on_writer<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.submit(Box::new(move |conn| {
            let _ = reply_tx.send(f(conn));
        }))?;
        reply_rx.recv().map_err(|_| StoreError::Closed)?
    }

    /// Runs `f` inside a read transaction on a pooled connection.
    fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let pooled = lock(&self.inner.readers).pop();
        let mut conn = match pooled {
            Some(c) => c,
            None => {
                let c = Connection::open_with_flags(
                    &self.inner.db_path,
                    OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
                )?;
                configure(&c, &self.inner.config, false)?;
                c
            }
        };
        let result = {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
            let out = f(&tx);
            let _ = tx.finish();
            out
        };
        let mut pool = lock(&self.inner.readers);
        if pool.len() < self.inner.config.read_pool {
            pool.push(conn);
        }
        result
    }

    /// Atomically appends events (with DCB check, projections and receipt). Blocking: async
    /// callers should use `spawn_blocking`.
    pub fn append(&self, mut req: AppendRequest) -> Result<AppendOutcome> {
        append::prepare(&mut req)?;
        let hints = self.inner.hints.clone();
        let stats = self.inner.stats.clone();
        let keys = self.inner.keys.clone();
        self.on_writer(move |conn| {
            let started = std::time::Instant::now();
            let outcome = append::commit(conn, &req, &keys)?;
            if !outcome.events.is_empty() {
                lock(&stats).record(outcome.events.len() as u64, started.elapsed());
            }
            if let Some(last) = outcome.events.last() {
                let _ = hints.send(last.seq);
            }
            Ok(outcome)
        })
    }

    pub fn head(&self) -> Result<Seq> {
        self.read(query::head)
    }

    /// Keyset page of matching events (≤ 128, within the page byte budget).
    pub fn read_page(&self, q: &EventQuery) -> Result<EventPage> {
        let budget = self.inner.config.page_byte_budget;
        self.read(|c| query::read_page(c, q, budget, &mut Opener::new(&self.inner.keys)))
    }

    /// Delta-or-snapshot cursor sync.
    pub fn sync(&self, filter: &EventFilter, after_seq: Seq) -> Result<SyncResponse> {
        let budget = self.inner.config.page_byte_budget;
        self.read(|c| {
            query::sync(
                c,
                filter,
                after_seq,
                budget,
                &mut Opener::new(&self.inner.keys),
            )
        })
    }

    /// Current projected state.
    pub fn snapshot(&self) -> Result<Snapshot> {
        self.read(|c| query::snapshot(c, query::SNAPSHOT_ROWS_PER_TABLE))
    }

    /// Single projected workflow row by id (avoids materializing a full snapshot).
    pub fn workflow_row(&self, workflow_id: &str) -> Result<Option<projection::ProjectionRow>> {
        let Some(spec) = projection::spec_for("WORKFLOW") else {
            return Ok(None);
        };
        self.read(|c| projection::read_row(c, spec, workflow_id))
    }

    /// Digest of the live projection tables.
    pub fn projection_digest(&self) -> Result<String> {
        self.read(projection::digest)
    }

    /// Historical state: folds every event through `target` into fresh in-memory projections
    /// using the same reducers as the live writer. Never touches live state or dispatches
    /// effects. Returns the snapshot and its digest.
    pub fn state_at(&self, target: Seq) -> Result<(Snapshot, String)> {
        ReplaySession::new()?.state_at(self, target)
    }

    /// Erases one project's or person's local data for good (crypto-shredding).
    ///
    /// Deletes the scope's data key (so every event sealed under it reads back as an erased
    /// tombstone), its command receipts, the blobs only it referenced (index rows and files),
    /// and every projection row derived from it (the read models are rebuilt from the log
    /// without it). Then truncates the WAL and vacuums with `secure_delete` on, so neither the
    /// key nor erased projection content stays in a free page or WAL frame, and appends a
    /// `STORE.SCOPE.SHREDDED` audit event with the scope hash and counts only. `dcb_events`
    /// itself is never updated or deleted.
    pub fn shred_scope(&self, scope: ShredScope) -> Result<ShredReport> {
        let keys = self.inner.keys.clone();
        let files = self.inner.blobs.clone();
        let hints = self.inner.hints.clone();
        self.on_writer(move |conn| {
            let previous: i64 = conn.query_row("PRAGMA secure_delete", [], |r| r.get(0))?;
            conn.pragma_update(None, "secure_delete", "ON")?;
            let result = (|| {
                let (mut report, victims) = shred::commit(conn, &keys, &scope)?;
                let _ = hints.send(report.audit_seq);
                // Committed: from here on nothing fails the erase; what didn't finish is
                // logged and reported as `compacted: false`.
                let mut files_gone = true;
                for digest in victims {
                    if let Err(e) = files.remove(&digest) {
                        files_gone = false;
                        tracing::warn!(digest = %digest, error = %e, "failed to unlink an erased blob");
                    }
                }
                report.compacted = shred::compact(conn) && files_gone;
                Ok(report)
            })();
            let _ = conn.pragma_update(None, "secure_delete", previous);
            result
        })
    }

    /// Changes whenever an erase starts or ends. A cache of event payloads kept outside the
    /// store compares it to know when to read history again, so it keeps nothing erased.
    pub fn shred_epoch(&self) -> u64 {
        self.inner.keys.epoch()
    }

    /// Erases one project's local data: [`Store::shred_scope`] for `project:<id>`.
    pub fn shred_project(&self, project_id: &str) -> Result<ShredReport> {
        self.shred_scope(ShredScope::project(project_id)?)
    }

    /// Erases one person's local data outside any project: [`Store::shred_scope`] for
    /// `user:<principal>`.
    pub fn shred_user(&self, principal: &PrincipalId) -> Result<ShredReport> {
        self.shred_scope(ShredScope::user(principal.as_str())?)
    }

    pub fn receipt(
        &self,
        principal: &PrincipalId,
        command_id: &CommandId,
    ) -> Result<Option<Receipt>> {
        self.read(|c| append::get_receipt(c, principal, command_id))
    }

    /// Effective writer PRAGMAs.
    pub fn pragmas(&self) -> Result<PragmaReport> {
        self.on_writer(|c| {
            Ok(PragmaReport {
                journal_mode: c.query_row("PRAGMA journal_mode", [], |r| r.get(0))?,
                synchronous: c.query_row("PRAGMA synchronous", [], |r| r.get(0))?,
                foreign_keys: c.query_row("PRAGMA foreign_keys", [], |r| r.get::<_, i64>(0))? == 1,
                busy_timeout_ms: c.query_row("PRAGMA busy_timeout", [], |r| r.get(0))?,
            })
        })
    }

    /// Runs a passive checkpoint and reports WAL health.
    pub fn diagnostics(&self) -> Result<StoreDiagnostics> {
        let (busy, log, ckpt) = self.on_writer(|c| {
            Ok(c.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?)
        })?;
        let head = self.head()?;
        let live_expendable: i64 = self.read(|c| {
            Ok(c.query_row(
                "SELECT COALESCE(SUM(size), 0) FROM blobs
                 WHERE retention_class = 'expendable' AND evicted_at IS NULL",
                [],
                |r| r.get(0),
            )?)
        })?;
        let mut wal = self.inner.db_path.clone().into_os_string();
        wal.push("-wal");
        Ok(StoreDiagnostics {
            store_id: self.inner.store_id.clone(),
            head,
            wal_bytes: std::fs::metadata(PathBuf::from(wal)).map_or(0, |m| m.len()),
            checkpoint_busy: busy,
            checkpoint_log_frames: log,
            checkpoint_checkpointed_frames: ckpt,
            live_expendable_blob_bytes: u64::try_from(live_expendable).unwrap_or(0),
        })
    }

    /// Reads active projects and unfinished workflows from the materialized projection tables so
    /// clients that only replay a bounded tail of the event log never lose older projects or
    /// open runs. Read-only.
    pub fn bootstrap_snapshot(&self) -> Result<BootstrapSnapshot> {
        self.read(|c| {
            let head = Seq::from_sql(c.query_row(
                "SELECT COALESCE(MAX(seq), 0) FROM dcb_events",
                [],
                |r| r.get::<_, i64>(0),
            )?)?;
            let read_rows = |sql: &str| -> Result<Vec<BootstrapRow>> {
                let mut stmt = c.prepare(sql)?;
                let rows = stmt
                    .query_map([], |r| {
                        let state_text: String = r.get(2)?;
                        let state =
                            serde_json::from_str(&state_text).unwrap_or(serde_json::Value::Null);
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            state,
                            r.get::<_, i64>(3)?,
                            r.get::<_, i64>(4)?,
                            r.get::<_, String>(5)?,
                        ))
                    })?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                let mut out = Vec::with_capacity(rows.len());
                for (id, status, state, created_seq, last_seq, updated_at) in rows {
                    out.push(BootstrapRow {
                        id,
                        status,
                        state,
                        created_seq: Seq::from_sql(created_seq)?,
                        last_seq: Seq::from_sql(last_seq)?,
                        updated_at,
                    });
                }
                Ok(out)
            };
            let projects = read_rows(
                "SELECT project_id, status, state, created_seq, last_seq, updated_at
                 FROM projects
                 WHERE status != 'registration_removed'
                 ORDER BY created_seq ASC
                 LIMIT 500",
            )?;
            let workflows = read_rows(
                "SELECT workflow_id, status, state, created_seq, last_seq, updated_at
                 FROM workflows
                 WHERE LOWER(status) NOT IN (
                     'completed', 'done', 'failed', 'cancelled', 'rejected',
                     'run_completed', 'run_failed', 'run_cancelled', 'run_rejected'
                 )
                 ORDER BY last_seq DESC
                 LIMIT 200",
            )?;
            Ok(BootstrapSnapshot {
                head,
                projects,
                workflows,
            })
        })
    }

    /// Event count, growth since each of `cutoffs` (RFC 3339, compared as recorded) and a
    /// breakdown by family, in one read of the history. Read-only.
    pub fn event_stats(&self, cutoffs: &[String]) -> Result<EventStats> {
        let sums: String = (1..=cutoffs.len())
            .map(|i| {
                format!(
                    ", SUM(CASE WHEN recorded_at >= ?{i} THEN 1 ELSE 0 END),
                       SUM(CASE WHEN recorded_at >= ?{i} THEN length(payload) ELSE 0 END)"
                )
            })
            .collect();
        let sql = format!(
            "SELECT type, COUNT(*), SUM(length(payload)){sums} FROM dcb_events GROUP BY type"
        );
        let to_u64 = |v: i64| u64::try_from(v).unwrap_or(0);
        let rows: Vec<TypeRow> = self.read(|c| {
            let mut stmt = c.prepare(&sql)?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(cutoffs.iter()), |r| {
                    let mut since = Vec::with_capacity(cutoffs.len());
                    for i in 0..cutoffs.len() {
                        since.push((
                            to_u64(r.get::<_, Option<i64>>(3 + 2 * i)?.unwrap_or(0)),
                            to_u64(r.get::<_, Option<i64>>(4 + 2 * i)?.unwrap_or(0)),
                        ));
                    }
                    Ok((
                        r.get::<_, String>(0)?,
                        to_u64(r.get(1)?),
                        to_u64(r.get::<_, Option<i64>>(2)?.unwrap_or(0)),
                        since,
                    ))
                })?
                .collect::<std::result::Result<_, _>>()?;
            Ok(rows)
        })?;
        let mut stats = EventStats {
            since: cutoffs
                .iter()
                .map(|c| EventGrowth {
                    cutoff: c.clone(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        let mut families: BTreeMap<String, EventFamily> = BTreeMap::new();
        for (ty, count, bytes, since) in rows {
            stats.event_count += count;
            let family = ty.split('.').next().unwrap_or_default().to_owned();
            let f = families
                .entry(family.clone())
                .or_insert_with(|| EventFamily {
                    family,
                    ..Default::default()
                });
            f.events += count;
            f.payload_bytes += bytes;
            for (g, (events, bytes)) in stats.since.iter_mut().zip(since) {
                g.events += events;
                g.payload_bytes += bytes;
            }
        }
        stats.families = families.into_values().collect();
        stats.families.sort_by(|a, b| {
            b.payload_bytes
                .cmp(&a.payload_bytes)
                .then(b.events.cmp(&a.events))
        });
        Ok(stats)
    }

    fn sidecar_bytes(&self, suffix: &str) -> u64 {
        let mut p = self.inner.db_path.clone().into_os_string();
        p.push(suffix);
        std::fs::metadata(PathBuf::from(p)).map_or(0, |m| m.len())
    }

    /// Current WAL file size in bytes.
    pub fn wal_bytes(&self) -> u64 {
        self.sidecar_bytes("-wal")
    }

    /// Runs a WAL checkpoint on the writer thread (serialized with appends).
    pub fn checkpoint(&self, mode: CheckpointMode) -> Result<CheckpointReport> {
        let before = self.wal_bytes();
        let started = std::time::Instant::now();
        let (busy, log, ckpt): (i64, i64, i64) = self.on_writer(move |c| {
            Ok(c.query_row(mode.pragma(), [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?)
        })?;
        let report = CheckpointReport {
            mode,
            busy: busy != 0,
            log_frames: log,
            checkpointed_frames: ckpt,
            wal_bytes_before: before,
            wal_bytes_after: self.wal_bytes(),
            elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            at: tamma_core::now_rfc3339(),
        };
        *lock(&self.inner.last_checkpoint) = Some(report.clone());
        Ok(report)
    }

    /// `PRAGMA quick_check` on a read connection.
    pub fn quick_check(&self) -> Result<bool> {
        self.read(|c| {
            let v: String = c.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
            Ok(v.eq_ignore_ascii_case("ok"))
        })
    }

    /// Structured resource telemetry (no checkpoint side effects).
    pub fn telemetry(&self) -> Result<StoreTelemetry> {
        let (head, count, page_size, page_count, freelist) = self.read(|c| {
            let head = query::head(c)?;
            let count: i64 = c.query_row("SELECT COUNT(*) FROM dcb_events", [], |r| r.get(0))?;
            let page_size: i64 = c.query_row("PRAGMA page_size", [], |r| r.get(0))?;
            let page_count: i64 = c.query_row("PRAGMA page_count", [], |r| r.get(0))?;
            let freelist: i64 = c.query_row("PRAGMA freelist_count", [], |r| r.get(0))?;
            Ok((head, count, page_size, page_count, freelist))
        })?;
        let to_u64 = |v: i64| u64::try_from(v).unwrap_or(0);
        Ok(StoreTelemetry {
            store_id: self.inner.store_id.clone(),
            head,
            event_count: to_u64(count),
            db_bytes: std::fs::metadata(&self.inner.db_path).map_or(0, |m| m.len()),
            wal_bytes: self.wal_bytes(),
            shm_bytes: self.sidecar_bytes("-shm"),
            page_size: to_u64(page_size),
            page_count: to_u64(page_count),
            freelist_pages: to_u64(freelist),
            appends: lock(&self.inner.stats).snapshot(),
            last_checkpoint: lock(&self.inner.last_checkpoint).clone(),
            writer_queue_capacity: self.inner.config.writer_queue,
        })
    }

    /// Durably stores `data` (content-addressed, deduplicated) and indexes it. The file is
    /// fsynced and published before the index row commits, so SQLite never points at a
    /// missing file. Expendable writes trigger LRU eviction down to the configured cap.
    pub fn put_blob(&self, data: &[u8], retention: Retention) -> Result<BlobRef> {
        let size = data.len() as u64;
        let limit = self.inner.config.max_blob_bytes;
        if size > limit {
            return Err(StoreError::BlobTooLarge { size, limit });
        }
        // Heavy I/O (write + fsync) happens off the writer thread.
        let (digest, _) = self.inner.blobs.write(data)?;
        let files = self.inner.blobs.clone();
        let cap = self.inner.config.expendable_blob_cap;
        let owned = data.to_vec();
        let job_digest = digest.clone();
        let effective = self.on_writer(move |conn| {
            // An eviction queued ahead of us may have unlinked identical content; file
            // operations are serialized here, so re-publish if needed.
            if !files.exists(&job_digest) {
                files.write(&owned)?;
            }
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "INSERT INTO blobs (digest, size, retention_class, ref_count, created_at,
                                    last_access, evicted_at)
                 VALUES (?1, ?2, ?3, 0, ?4, (SELECT COALESCE(MAX(last_access), 0) + 1 FROM blobs),
                         NULL)
                 ON CONFLICT (digest) DO UPDATE SET
                     last_access = excluded.last_access,
                     evicted_at = NULL,
                     retention_class = CASE
                         WHEN blobs.retention_class = 'required'
                           OR excluded.retention_class = 'required' THEN 'required'
                         ELSE 'expendable' END",
                params![
                    job_digest,
                    i64::try_from(size).unwrap_or(i64::MAX),
                    retention.as_str(),
                    tamma_core::now_rfc3339()
                ],
            )?;
            let class: String = tx.query_row(
                "SELECT retention_class FROM blobs WHERE digest = ?1",
                [&job_digest],
                |r| r.get(0),
            )?;
            let evicted = evict_expendable(&tx, cap)?;
            tx.commit()?;
            for victim in evicted {
                if let Err(e) = files.remove(&victim) {
                    tracing::warn!(digest = %victim, error = %e, "failed to unlink evicted blob");
                }
            }
            Retention::parse(&class)
        })?;
        Ok(BlobRef {
            digest,
            size,
            retention: effective,
        })
    }

    /// Reads and verifies a blob, distinguishing evicted (`Expired`) from unknown (`Missing`).
    pub fn get_blob(&self, digest: &str) -> Result<BlobLookup> {
        if !is_valid_digest(digest) {
            return Err(StoreError::Invalid(format!(
                "invalid blob digest `{digest}`"
            )));
        }
        let row: Option<(String, Option<String>)> = self.read(|c| {
            Ok(c.query_row(
                "SELECT retention_class, evicted_at FROM blobs WHERE digest = ?1",
                [digest],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
        })?;
        let Some((class, evicted_at)) = row else {
            return Ok(BlobLookup::Missing);
        };
        if evicted_at.is_some() {
            return Ok(BlobLookup::Expired);
        }
        let owned = digest.to_owned();
        match self.inner.blobs.read_verified(digest)? {
            Some(bytes) => {
                // LRU touch is best-effort; dropping it under load is harmless.
                let _ = self.submit(Box::new(move |c| {
                    let _ = c.execute(
                        "UPDATE blobs SET last_access = (SELECT MAX(last_access) + 1 FROM blobs)
                         WHERE digest = ?1",
                        [owned],
                    );
                }));
                Ok(BlobLookup::Present(bytes))
            }
            None if class == "expendable" => {
                let _ = self.submit(Box::new(move |c| {
                    let _ = c.execute(
                        "UPDATE blobs SET evicted_at = ?2 WHERE digest = ?1",
                        params![owned, tamma_core::now_rfc3339()],
                    );
                }));
                Ok(BlobLookup::Expired)
            }
            None => {
                // An erase may have removed it (row and file) since the lookup above.
                let still_indexed = self.read(|c| {
                    Ok(c.query_row(
                        "SELECT 1 FROM blobs WHERE digest = ?1",
                        [digest],
                        |_| Ok(()),
                    )
                    .optional()?
                    .is_some())
                })?;
                if still_indexed {
                    Err(StoreError::Corrupt(format!(
                        "required blob {digest} is missing from disk"
                    )))
                } else {
                    Ok(BlobLookup::Missing)
                }
            }
        }
    }

    /// Online export of a consistent database plus every live blob into `dest_root`
    /// (`tamma.db`, `blobs/`). The result opens with [`Store::open_at`].
    pub fn backup_to(&self, dest_root: &Path) -> Result<BackupManifest> {
        std::fs::create_dir_all(dest_root)?;
        let dest_db = dest_root.join("tamma.db");
        if dest_db.exists() {
            return Err(StoreError::Invalid(format!(
                "backup destination `{}` already contains a database",
                dest_root.display()
            )));
        }
        {
            let src = Connection::open_with_flags(
                &self.inner.db_path,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            configure(&src, &self.inner.config, false)?;
            let mut dst = Connection::open(&dest_db)?;
            let backup = rusqlite::backup::Backup::new(&src, &mut dst)?;
            backup.run_to_completion(256, Duration::ZERO, None)?;
        }
        restrict_permissions(&dest_db);
        let dst = Connection::open(&dest_db)?;
        let dest_files = BlobFiles::new(dest_root.join("blobs"))?;
        let mut stmt = dst.prepare(
            "SELECT digest, size, retention_class FROM blobs WHERE evicted_at IS NULL
             ORDER BY digest",
        )?;
        let live: Vec<(String, i64, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<Result<_, _>>()?;
        drop(stmt);
        let mut blobs = Vec::with_capacity(live.len());
        for (digest, size, class) in live {
            let retention = Retention::parse(&class)?;
            match self.inner.blobs.read_verified(&digest)? {
                Some(bytes) => {
                    dest_files.write(&bytes)?;
                    blobs.push(BlobRef {
                        digest,
                        size: u64::try_from(size).unwrap_or(0),
                        retention,
                    });
                }
                None if retention == Retention::Expendable => {
                    dst.execute(
                        "UPDATE blobs SET evicted_at = ?2 WHERE digest = ?1",
                        params![digest, tamma_core::now_rfc3339()],
                    )?;
                }
                None => {
                    return Err(StoreError::Corrupt(format!(
                        "required blob {digest} is missing; export aborted"
                    )))
                }
            }
        }
        Ok(BackupManifest {
            store_id: ensure_store_id(&dst)?,
            head: query::head(&dst)?,
            blobs,
        })
    }

    /// Stops admitting writes, drains the writer mailbox and joins the writer thread.
    pub fn shutdown(&self) {
        drop(lock(&self.inner.writer).take());
        if let Some(handle) = lock(&self.inner.writer_thread).take() {
            let _ = handle.join();
        }
        lock(&self.inner.readers).clear();
    }
}

fn ensure_store_id(conn: &Connection) -> Result<String> {
    if let Some(id) = conn
        .query_row(
            "SELECT value FROM store_meta WHERE key = 'store_id'",
            [],
            |r| r.get(0),
        )
        .optional()?
    {
        return Ok(id);
    }
    let id = uuid::Uuid::now_v7().to_string();
    conn.execute(
        "INSERT INTO store_meta (key, value) VALUES ('store_id', ?1)",
        [&id],
    )?;
    Ok(id)
}

/// Marks least-recently-used live expendable blobs evicted until the total fits `cap`.
fn evict_expendable(conn: &Connection, cap: u64) -> Result<Vec<String>> {
    let total: i64 = conn.query_row(
        "SELECT COALESCE(SUM(size), 0) FROM blobs
         WHERE retention_class = 'expendable' AND evicted_at IS NULL",
        [],
        |r| r.get(0),
    )?;
    let mut total = u64::try_from(total).unwrap_or(0);
    if total <= cap {
        return Ok(Vec::new());
    }
    let mut stmt = conn.prepare(
        "SELECT digest, size FROM blobs
         WHERE retention_class = 'expendable' AND evicted_at IS NULL
         ORDER BY last_access ASC",
    )?;
    let candidates: Vec<(String, i64)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let now = tamma_core::now_rfc3339();
    let mut evicted = Vec::new();
    for (digest, size) in candidates {
        if total <= cap {
            break;
        }
        conn.execute(
            "UPDATE blobs SET evicted_at = ?2 WHERE digest = ?1",
            params![digest, now],
        )?;
        total = total.saturating_sub(u64::try_from(size).unwrap_or(0));
        evicted.push(digest);
    }
    Ok(evicted)
}

/// Startup reconciliation between the blob index and the filesystem.
fn reconcile_blobs(conn: &Connection, files: &BlobFiles) -> Result<ReconcileReport> {
    let mut report = ReconcileReport {
        temp_files_removed: files.sweep_tmp()?,
        ..Default::default()
    };
    let mut stmt = conn.prepare("SELECT digest, retention_class, evicted_at FROM blobs")?;
    let rows: Vec<(String, String, Option<String>)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<Result<_, _>>()?;
    drop(stmt);
    let live: HashSet<&str> = rows
        .iter()
        .filter(|(_, _, evicted)| evicted.is_none())
        .map(|(d, _, _)| d.as_str())
        .collect();
    for digest in files.list()? {
        // Published but never committed (crash between publish and index), or evicted but
        // not yet unlinked.
        if !live.contains(digest.as_str()) {
            files.remove(&digest)?;
            report.orphans_removed += 1;
        }
    }
    let now = tamma_core::now_rfc3339();
    for (digest, class, evicted) in &rows {
        if evicted.is_some() || files.exists(digest) {
            continue;
        }
        if class == "expendable" {
            conn.execute(
                "UPDATE blobs SET evicted_at = ?2 WHERE digest = ?1",
                params![digest, now],
            )?;
            report.expendable_marked_expired += 1;
        } else {
            tracing::error!(digest = %digest, "required blob missing from disk");
            report.required_missing.push(digest.clone());
        }
    }
    Ok(report)
}

#[cfg(unix)]
fn restrict_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn restrict_permissions(_path: &Path) {}

#[cfg(test)]
#[path = "../tests/unit/writer_queue.rs"]
mod writer_queue;
