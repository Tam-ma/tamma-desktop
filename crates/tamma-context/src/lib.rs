//! Store B: the local context store for content.
//!
//! Store A (`tamma-store`, the event log) holds acts and ids and is never deleted or rewritten.
//! Store B holds what those acts said: turn output now, captured context later. It lives in
//! `<state root>/context/`, one folder per project:
//!
//! ```text
//! context/                      0700
//!   .lock                       0600  exclusive while B is open
//!   <project_dir>/              0700  sha256(project_id)[..16]
//!     index.sqlite (+wal, shm)  0600
//!     live/<thread_dir>/<first_seq>.seg
//!     sealed/<thread_dir>/<first_seq>-<last_seq>.zst
//!     blobs/<h0h1>/<sha256>.zst
//!     tmp/
//! ```
//!
//! One writer thread per daemon batches records, appends their frames, calls `fdatasync`, then
//! commits the index. Live segments are sealed with zstd level 3 at 4 MiB or 10 minutes idle.
//! Values of 4 KiB or more after redaction move to deduplicated blobs. Redaction runs inside the
//! writer before a seq, a hash or a byte on disk. This crate never depends on `tamma-store`.

mod error;
mod frame;
mod names;
mod perms;
mod project;
pub mod projections;
mod record;
pub mod search;
mod writer;

#[cfg(test)]
mod tests;

use std::future::Future;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use tokio::sync::oneshot;

pub use error::{ContextError, Result};
pub use names::{project_dir_name, thread_dir_name, ContextRef, ThreadKey, NO_PROJECT};
pub use projections::{
    ContextSnapshot, DecisionsProjection, FilesTouchedProjection, ProjectionKind, RecallChainEntry,
    RecallQuery, RecallResult, SummaryProjection, TimelineProjection, PROJECTION_VERSION,
};
pub use record::{Receipt, Record, TurnOutput, RECORD_VERSION, TURN_OUTPUT};
pub use search::{ReindexReport, SearchHit, SearchQuery, ThreadSummary};

use perms::Owner;
use project::{now_ms, Project};
use writer::{run_search_worker, Control, Draft, Msg, SearchMsg, Writer};

/// Store B's limits. The defaults are the design's; tests shrink them.
#[derive(Debug, Clone)]
pub struct ContextConfig {
    /// A live segment past this many bytes is sealed (4 MiB).
    pub seal_bytes: u64,
    /// A live segment whose thread had no write for this long is sealed (10 minutes).
    pub idle_seal: Duration,
    /// At most this many queued messages per batch (256).
    pub max_batch: usize,
    /// At most this long gathering one batch (100 ms).
    pub batch_window: Duration,
    /// The submit queue; a full queue answers `Busy` (1,024).
    pub queue_capacity: usize,
    /// The content the queue may hold, in bytes; past it a submit answers `Busy` (256 MiB). A
    /// single larger value is still taken when the queue is empty.
    pub queue_bytes: usize,
    /// Project indexes kept open, least recently used closed first (8).
    pub max_open_projects: usize,
    /// The uid that must own everything under `context/` (Unix; `None` is this process's
    /// effective uid). Windows relies on the profile's access list instead.
    pub owner_uid: Option<u32>,
}

impl Default for ContextConfig {
    fn default() -> Self {
        ContextConfig {
            seal_bytes: 4 << 20,
            idle_seal: Duration::from_secs(600),
            max_batch: 256,
            batch_window: Duration::from_millis(100),
            queue_capacity: 1024,
            queue_bytes: 256 << 20,
            max_open_projects: 8,
            owner_uid: None,
        }
    }
}

const STOPPED: &str = "the context writer has stopped";

/// An open store B. [`ContextStore::shutdown`] (or dropping it) stops the writer after the
/// batch in hand and frees the lock.
#[derive(Debug)]
pub struct ContextStore {
    tx: SyncSender<Msg>,
    writer: Mutex<Option<JoinHandle<()>>>,
    search_tx: SyncSender<SearchMsg>,
    search_worker: Mutex<Option<JoinHandle<()>>>,
    /// Bytes of content queued and not yet taken by the writer.
    queued: Arc<AtomicUsize>,
    queue_bytes: usize,
}

/// A draft's share of the queue's byte budget, given back when the draft is dropped: written,
/// refused, or discarded with a stopped writer.
#[derive(Debug)]
pub(crate) struct Charge {
    bytes: usize,
    pool: Arc<AtomicUsize>,
}

impl Drop for Charge {
    fn drop(&mut self) {
        self.pool.fetch_sub(self.bytes, Ordering::SeqCst);
    }
}

/// About how many bytes a JSON value holds in memory.
fn approx_bytes(value: &serde_json::Value) -> usize {
    use serde_json::Value;
    match value {
        Value::String(s) => s.len() + 8,
        Value::Array(items) => items.iter().map(approx_bytes).sum::<usize>() + 8,
        Value::Object(map) => {
            map.iter()
                .map(|(k, v)| k.len() + approx_bytes(v))
                .sum::<usize>()
                + 8
        }
        _ => 8,
    }
}

impl ContextStore {
    /// Opens B at `dir` (`StateRoot::context_dir()`) with the default limits.
    pub fn open(dir: &Path) -> Result<Self> {
        Self::open_with(dir, ContextConfig::default())
    }

    /// Opens B: secures `dir`, takes `dir/.lock`, recovers every project, starts the writer.
    pub fn open_with(dir: &Path, config: ContextConfig) -> Result<Self> {
        let owner = Owner::new(config.owner_uid);
        perms::ensure_dir(dir, owner)?;
        let lock_path = dir.join(".lock");
        let lock = perms::private_options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)?;
        perms::check(&lock_path, owner, false)?;
        lock.try_lock().map_err(|e| match e {
            std::fs::TryLockError::WouldBlock => ContextError::Locked,
            std::fs::TryLockError::Error(e) => e.into(),
        })?;
        perms::check_tree(dir, owner)?;
        let mut writer = Writer::new(dir.to_path_buf(), config.clone(), owner);
        for entry in std::fs::read_dir(dir)? {
            let path = entry?.path();
            if !path.is_dir() {
                continue;
            }
            // One damaged project does not take the others down: it answers its own writes
            // with the error until it opens again.
            match Project::open_existing(path.clone(), owner) {
                Ok(Some(project)) => writer.adopt(project),
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!(project = %path.display(), error = %e, "context: a project did not open; it stays closed");
                }
            }
        }
        let (tx, rx) = sync_channel(config.queue_capacity);
        let handle = std::thread::Builder::new()
            .name("tamma-context-writer".into())
            .spawn(move || {
                let _lock = lock;
                writer.run(rx);
            })?;
        let (search_tx, search_rx) = sync_channel(64);
        let search_dir = dir.to_path_buf();
        let search_handle = std::thread::Builder::new()
            .name("tamma-context-search".into())
            .spawn(move || run_search_worker(search_dir, search_rx))?;
        Ok(ContextStore {
            tx,
            writer: Mutex::new(Some(handle)),
            search_tx,
            search_worker: Mutex::new(Some(search_handle)),
            queued: Arc::new(AtomicUsize::new(0)),
            queue_bytes: config.queue_bytes,
        })
    }

    /// Queues `msg` now (so a full queue is `Busy` at once, and nothing waits on B), and returns
    /// the answer as a future.
    fn request<T: Send + 'static>(
        &self,
        make: impl FnOnce(oneshot::Sender<Result<T>>) -> Result<Msg>,
    ) -> impl Future<Output = Result<T>> + Send + 'static {
        let (reply, answer) = oneshot::channel();
        let queued = make(reply).and_then(|msg| {
            self.tx.try_send(msg).map_err(|e| match e {
                TrySendError::Full(_) => ContextError::Busy,
                TrySendError::Disconnected(_) => ContextError::Unavailable(STOPPED.into()),
            })
        });
        async move {
            queued?;
            answer
                .await
                .unwrap_or_else(|_| Err(ContextError::Unavailable(STOPPED.into())))
        }
    }

    /// Submits a finished turn's output. The record is redacted, numbered and durable on disk
    /// before the receipt resolves; its [`Receipt::context_ref`] goes on the A event.
    pub fn submit_turn_output(
        &self,
        out: TurnOutput,
    ) -> impl Future<Output = Result<Receipt>> + Send + 'static {
        let bytes = approx_bytes(&out.data);
        let earlier = self.queued.fetch_add(bytes, Ordering::SeqCst);
        let charge = Charge {
            bytes,
            pool: self.queued.clone(),
        };
        let over = earlier > 0 && earlier + bytes > self.queue_bytes;
        self.request(move |reply| {
            if over {
                return Err(ContextError::Busy);
            }
            let record = Record {
                v: RECORD_VERSION,
                seq: 0,
                at_ms: now_ms(),
                kind: TURN_OUTPUT.to_owned(),
                project_id: names::project_id(out.project_id.as_deref())?,
                thread_key: out.thread_key,
                workflow_id: out.workflow_id,
                thread_id: out.thread_id,
                stage_id: out.stage_id,
                turn_id: out.turn_id,
                attempt_id: out.attempt_id,
                call_id: None,
                provider_instance_id: out.provider_instance_id,
                model: out.model,
                native_session_id: out.native_session_id,
                data: out.data,
            };
            Ok(Msg::Write(Box::new(Draft {
                record,
                worktree: out.worktree.map(|w| w.to_string_lossy().into_owned()),
                reply,
                _charge: charge,
            })))
        })
    }

    /// Reads one record back by its `contextRef`, as stored (large values are blob stubs).
    pub fn read(&self, r: &ContextRef) -> impl Future<Output = Result<Record>> + Send + 'static {
        let r = r.clone();
        self.request(move |reply| Ok(Msg::Control(Control::Read(r, reply))))
    }

    /// A blob's bytes by its `sha256:<hex>` reference, checked against the hash.
    pub fn blob(
        &self,
        project_id: &str,
        hash: &str,
    ) -> impl Future<Output = Result<Vec<u8>>> + Send + 'static {
        let project = names::project_id(Some(project_id));
        let hash = hash.to_owned();
        self.request(move |reply| Ok(Msg::Control(Control::Blob(project?, hash, reply))))
    }

    /// Full-text FTS5 search across one project (or all projects when `project_id` is `None`).
    ///
    /// Runs on the dedicated read-only search worker via SQLite WAL so searches never block
    /// turn writes or handoff recalls on the writer thread.
    pub fn search(
        &self,
        query: SearchQuery,
    ) -> impl Future<Output = Result<Vec<SearchHit>>> + Send + 'static {
        let (reply, answer) = oneshot::channel();
        let queued = self
            .search_tx
            .try_send(SearchMsg::Query(query, reply))
            .map_err(|e| match e {
                TrySendError::Full(_) => ContextError::Busy,
                TrySendError::Disconnected(_) => ContextError::Unavailable(STOPPED.into()),
            });
        async move {
            queued?;
            answer
                .await
                .unwrap_or_else(|_| Err(ContextError::Unavailable(STOPPED.into())))
        }
    }

    /// Rebuilds the SQLite FTS5 search index directly from Store B's immutable segment files.
    pub fn reindex(
        &self,
        project_id: Option<&str>,
    ) -> impl Future<Output = Result<ReindexReport>> + Send + 'static {
        let pid = project_id.map(str::to_owned);
        self.request(move |reply| Ok(Msg::Control(Control::Reindex(pid, reply))))
    }

    /// Lists threads recorded in `project_id`, most recently active first.
    pub fn list_threads(
        &self,
        project_id: &str,
        limit: usize,
    ) -> impl Future<Output = Result<Vec<ThreadSummary>>> + Send + 'static {
        let project = names::project_id(Some(project_id));
        self.request(move |reply| Ok(Msg::Control(Control::ListThreads(project?, limit, reply))))
    }

    /// Builds or incrementally updates one materialized projection (`context-snapshot`,
    /// `decisions`, `files-touched`, `timeline`, or `summary`) for `(project_id, thread_key)`.
    pub fn project(
        &self,
        project_id: &str,
        thread_key: ThreadKey,
        kind: ProjectionKind,
        rebuild: bool,
    ) -> impl Future<Output = Result<serde_json::Value>> + Send + 'static {
        let project = names::project_id(Some(project_id));
        self.request(move |reply| {
            Ok(Msg::Control(Control::Project {
                project_id: project?,
                thread_key,
                kind,
                rebuild,
                reply,
            }))
        })
    }

    /// Recalls structured multi-provider context for a thread (or the latest thread in
    /// `project_id`), optionally following parent/preceding threads with tiered compression.
    pub fn recall(
        &self,
        query: RecallQuery,
    ) -> impl Future<Output = Result<RecallResult>> + Send + 'static {
        self.request(move |reply| Ok(Msg::Control(Control::Recall(query, reply))))
    }
}

impl ContextStore {
    /// Stops the writer once the batch in hand is written, and releases `context/.lock`. Later
    /// calls answer [`ContextError::Unavailable`].
    pub fn shutdown(&self) {
        let _ = self.search_tx.send(SearchMsg::Shutdown);
        let search_worker = self
            .search_worker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        if let Some(worker) = search_worker {
            let _ = worker.join();
        }
        let _ = self.tx.send(Msg::Control(Control::Shutdown));
        let writer = self.writer.lock().unwrap_or_else(|p| p.into_inner()).take();
        if let Some(writer) = writer {
            let _ = writer.join();
        }
    }
}

impl Drop for ContextStore {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Store B as the daemon holds it: open, or unavailable with the reason. A daemon whose B did
/// not open still runs; its writes answer [`ContextError::Unavailable`] and health warns.
#[derive(Debug)]
pub struct ContextHandle {
    store: std::result::Result<ContextStore, String>,
}

impl ContextHandle {
    /// B as unavailable from the start, for a daemon whose open of B itself failed.
    pub fn unavailable(reason: String) -> Self {
        ContextHandle { store: Err(reason) }
    }

    /// Opens B, keeping the failure instead of returning it.
    pub fn open(dir: &Path, config: ContextConfig) -> Self {
        let store = ContextStore::open_with(dir, config).map_err(|e| {
            tracing::warn!(error = %e, "context store unavailable; the daemon runs without it");
            e.to_string()
        });
        ContextHandle { store }
    }

    pub fn store(&self) -> Result<&ContextStore> {
        self.store
            .as_ref()
            .map_err(|e| ContextError::Unavailable(e.clone()))
    }

    /// Why B is unavailable, for daemon health.
    pub fn warning(&self) -> Option<&str> {
        self.store.as_ref().err().map(String::as_str)
    }

    /// Closes B when the daemon drains (nothing to do when it never opened).
    pub fn shutdown(&self) {
        if let Ok(store) = &self.store {
            store.shutdown();
        }
    }

    /// [`ContextStore::submit_turn_output`], or `Unavailable` when B did not open.
    pub fn submit_turn_output(
        &self,
        out: TurnOutput,
    ) -> impl Future<Output = Result<Receipt>> + Send + 'static {
        let submitted = self.store().map(|s| s.submit_turn_output(out));
        async move { submitted?.await }
    }

    pub fn search(
        &self,
        query: SearchQuery,
    ) -> impl Future<Output = Result<Vec<SearchHit>>> + Send + 'static {
        let fut = self.store().map(|s| s.search(query));
        async move { fut?.await }
    }

    pub fn reindex(
        &self,
        project_id: Option<&str>,
    ) -> impl Future<Output = Result<ReindexReport>> + Send + 'static {
        let fut = self.store().map(|s| s.reindex(project_id));
        async move { fut?.await }
    }

    pub fn list_threads(
        &self,
        project_id: &str,
        limit: usize,
    ) -> impl Future<Output = Result<Vec<ThreadSummary>>> + Send + 'static {
        let fut = self.store().map(|s| s.list_threads(project_id, limit));
        async move { fut?.await }
    }

    pub fn project(
        &self,
        project_id: &str,
        thread_key: ThreadKey,
        kind: ProjectionKind,
        rebuild: bool,
    ) -> impl Future<Output = Result<serde_json::Value>> + Send + 'static {
        let fut = self
            .store()
            .map(|s| s.project(project_id, thread_key, kind, rebuild));
        async move { fut?.await }
    }

    pub fn recall(
        &self,
        query: RecallQuery,
    ) -> impl Future<Output = Result<RecallResult>> + Send + 'static {
        let fut = self.store().map(|s| s.recall(query));
        async move { fut?.await }
    }
}
