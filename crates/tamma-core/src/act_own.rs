//! Tamma's own acts: what Tamma itself does outside an agent's turn (runs a program, and in
//! later families writes a file, calls out, writes its own state), recorded as `ACT.*` events in
//! the event store. The contract is `docs/spec/ACT-EVENTS.md` ("Tamma's own acts").
//!
//! Every recording goes through [`record`]. The shared helpers call it (the git runner and
//! [`crate::process::Cmd`] for every program Tamma starts), so a call site never records by hand.
//!
//! How an act reaches the store:
//!
//! 1. [`record`] returns at once when it runs on the writer thread (see below), and counts the
//!    act as dropped when no sink is installed (a tool without a store, a daemon that hasn't
//!    opened its store yet).
//! 2. Coalescing is opt-in and fails closed. Only an act whose action id has a known level of at
//!    most [`COALESCE_MAX_LEVEL`] (a read, a fetch) or that its site marks as foldable (`ps`,
//!    `lsof`, a project's test runs, `git add`) goes through the per-key limit; every other act, and every act whose id has no
//!    level, is its own event. The limit lets acts through one by one ([`BURST`] per
//!    [`WINDOW`]) and folds a storm (a poll loop, a burst of `git rev-parse`) into one event per
//!    window that carries `coalesced: n`. While the storm lasts each window is twice as long as
//!    the last, up to [`MAX_WINDOW`]; a quiet window ends it. Past [`MAX_KEYS`] keys, acts are
//!    recorded one by one, never folded into nothing.
//! 3. The finished event goes on a bounded queue ([`QUEUE`]). When it is full, an act at or
//!    above [`URGENT_LEVEL`] waits up to [`URGENT_WAIT`] for room, once per burst: after one
//!    wait in vain, the next urgent acts don't wait until the queue takes an event again. Any act
//!    the queue can't take is counted as dropped.
//! 4. One writer thread hands queued events to the installed sink, in batches. A batch the sink
//!    fails to append, or panics on, is counted as dropped; the writer carries on.
//!
//! No drop is silent: every act dropped for want of a sink, queue room or a working append is
//! counted, and the first batch the sink takes after that starts with one
//! [`act::ACTS_DROPPED`] event carrying the counts by reason. [`flush`] and closing the sink
//! write out every coalesced count still waiting for its window to end; closing reports, rather
//! than hides, acts it couldn't write in time ([`SinkGuard::close`]).
//!
//! No recursion: the sink (the event store's append) runs only on the writer thread, and
//! [`record`] on that thread returns without recording. Whatever the store's own write path does
//! (its SQLite writes, its blob files) is never recorded, so recording can never feed itself.
//! [`record`] never blocks on the store either (at most [`URGENT_WAIT`] for queue room): a caller
//! holding a lock the store needs can't deadlock against it.

use std::cell::Cell;
use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use crate::act_events as act;

/// Events per key let through one by one in a window; the rest of the window is coalesced.
pub const BURST: u32 = 10;
/// The rate limit's first window.
pub const WINDOW: Duration = Duration::from_secs(10 * 60);
/// The longest window a storm grows to.
pub const MAX_WINDOW: Duration = Duration::from_secs(24 * 60 * 60);
/// Keys tracked at once. Acts on a new key past this are recorded one by one.
pub const MAX_KEYS: usize = 4096;
/// Events waiting for the writer thread. Past this, events are dropped and counted.
pub const QUEUE: usize = 8192;
/// Most events the writer hands the sink at once.
pub const BATCH: usize = 256;
/// The highest level an act may have and still be coalesced (reads and fetches).
pub const COALESCE_MAX_LEVEL: u8 = 3;
/// Acts at or above this level wait for queue room ([`URGENT_WAIT`]) before they count as
/// dropped.
pub const URGENT_LEVEL: u8 = 40;
/// How long an urgent act waits for room on a full queue.
pub const URGENT_WAIT: Duration = Duration::from_millis(100);
/// How long [`flush`] waits for the writer.
pub const FLUSH_WAIT: Duration = Duration::from_secs(10);
/// How often the writer flushes the counts of coalesced storms whose window has ended.
const TICK: Duration = Duration::from_secs(5);

/// One act event ready for the store: its type and payload. It has no tags: Tamma's own acts
/// happen outside any run, so there is no thread to tag.
#[derive(Debug, Clone, PartialEq)]
pub struct OwnEvent {
    pub event_type: &'static str,
    pub payload: Value,
}

/// What a sink does with a batch of events: append them to the event store. An `Err` means the
/// batch wasn't kept; its events are counted as dropped.
pub type Sink = Arc<dyn Fn(Vec<OwnEvent>) -> Result<(), String> + Send + Sync>;
/// An action id's level in the shipped matrix (`None` when the matrix doesn't know it).
pub type Levels = fn(&str) -> Option<u8>;

/// One of Tamma's own acts, before it is limited and queued.
#[derive(Debug, Clone)]
pub struct OwnAct {
    /// An `ACT.*` type Tamma's own acts use ([`act::PROCESS_STARTED`], ...).
    pub event_type: &'static str,
    /// The action id from the shipped matrix.
    pub action_id: &'static str,
    /// What the rate limit counts by: the same act on the same target.
    pub key: String,
    /// The act's own fields (never content).
    pub body: Map<String, Value>,
    /// The site marks this act as foldable (a process listing, a port check, a repeated test run
    /// or `git add` in one folder): it may be coalesced whatever its action id's level.
    pub fold: bool,
}

/// How one request Tamma itself sent ended, for [`OwnAct::web_requested`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WebOutcome {
    /// `ok`, `unchanged` (a conditional request, and nothing new), `failed` or `cut_off`.
    pub status: &'static str,
    /// The answer's HTTP status, when one came.
    pub http_status: Option<u16>,
    /// Why it failed: a fixed code, never the client's own text, which holds the address.
    pub reason: Option<&'static str>,
    /// How many bytes were taken.
    pub bytes: Option<usize>,
}

impl OwnAct {
    /// [`act::STATE_WRITTEN`]: one write of one of Tamma's own state files, all or nothing.
    /// Repeated successful writes of one file fold into a count. A failed one is never folded
    /// into a success: it has its own key, and it is not marked foldable, so at its level in
    /// the shipped matrix each failure is its own event.
    pub fn state_written(path: &std::path::Path, bytes: usize, ok: bool) -> OwnAct {
        let mut act = OwnAct::on_state_file(act::STATE_WRITTEN, "fs.write", path, ok);
        act.body.insert("bytes".into(), json!(bytes));
        act.fold = ok;
        act
    }

    /// [`act::STATE_REMOVED`]: one of Tamma's own state files removed, or not.
    pub fn state_removed(path: &std::path::Path, ok: bool) -> OwnAct {
        OwnAct::on_state_file(act::STATE_REMOVED, "fs.delete", path, ok)
    }

    /// [`act::STATE_REMOVED`] for a sweep: the leftovers in one of Tamma's own folders
    /// removed at once, as one event with counts (`removed`, and `kept`: those still there).
    /// `status` is `ok` when none was kept. It names the folder, never what was in it.
    pub fn state_swept(folder: &std::path::Path, removed: usize, kept: usize) -> OwnAct {
        let mut act = OwnAct::on_state_file(act::STATE_REMOVED, "fs.delete", folder, kept == 0);
        act.body.insert("removed".into(), json!(removed));
        act.body.insert("kept".into(), json!(kept));
        act
    }

    fn on_state_file(
        event_type: &'static str,
        action_id: &'static str,
        path: &std::path::Path,
        ok: bool,
    ) -> OwnAct {
        let path = path.to_string_lossy();
        let status = if ok { "ok" } else { "failed" };
        let mut body = Map::new();
        body.insert("path".into(), json!(act::shown_path(&path, None)));
        body.insert("status".into(), json!(status));
        OwnAct {
            event_type,
            action_id,
            // Per file and status: the key stays in memory, never in the event.
            key: format!("{path}\0{status}"),
            body,
            fold: false,
        }
    }

    /// [`act::WEB_REQUESTED`]: one request Tamma itself sent to `host`, recorded when it is
    /// over. `purpose` is a fixed code for what was asked. No path, query or header: an address
    /// can hold a secret. Requests with the same end fold once they come in a burst; a new end
    /// is never folded into another.
    pub fn web_requested(host: &str, purpose: &'static str, end: WebOutcome) -> OwnAct {
        let mut body = Map::new();
        body.insert("host".into(), json!(act::clip(host, act::MAX_NAME_CHARS)));
        body.insert("purpose".into(), json!(purpose));
        body.insert("status".into(), json!(end.status));
        body.insert("httpStatus".into(), json!(end.http_status));
        body.insert("reason".into(), json!(end.reason));
        body.insert("bytes".into(), json!(end.bytes));
        let WebOutcome {
            status,
            http_status,
            reason,
            ..
        } = end;
        OwnAct {
            event_type: act::WEB_REQUESTED,
            action_id: "web.fetch",
            key: format!("{host}\0{purpose}\0{status}\0{http_status:?}\0{reason:?}"),
            body,
            fold: true,
        }
    }
}

struct Installed {
    id: u64,
    sink: Sink,
    levels: Levels,
    tx: SyncSender<Msg>,
}

struct Shared {
    installed: Mutex<Option<Arc<Installed>>>,
    any: AtomicBool,
    next_id: AtomicU64,
    limiter: Mutex<Limiter>,
    drops: Drops,
    /// Events on the queue, not yet handed to a sink.
    queued: AtomicU64,
    /// An urgent act waited for queue room in vain, and the queue hasn't taken one since.
    stalled: AtomicBool,
    tx: OnceLock<SyncSender<Msg>>,
}

/// Acts dropped since the last [`act::ACTS_DROPPED`] event, by reason.
#[derive(Default)]
struct Drops {
    /// Recorded while no sink was installed, or queued when the sink went away.
    no_sink: AtomicU64,
    /// Not taken by the queue: it was full, or the writer thread never started.
    queue_full: AtomicU64,
    /// In a batch the sink failed to append, or panicked on.
    sink_failed: AtomicU64,
}

impl Drops {
    /// Takes the counts (`[no_sink, queue_full, sink_failed]`), leaving zeros.
    fn take(&self) -> [u64; 3] {
        [&self.no_sink, &self.queue_full, &self.sink_failed].map(|c| c.swap(0, Ordering::Relaxed))
    }

    /// Puts counts taken by [`Drops::take`] back.
    fn restore(&self, counts: [u64; 3]) {
        for (c, n) in [&self.no_sink, &self.queue_full, &self.sink_failed]
            .into_iter()
            .zip(counts)
        {
            c.fetch_add(n, Ordering::Relaxed);
        }
    }
}

enum Msg {
    Event(OwnEvent),
    /// A sink came in: report earlier drops now, not at the next act.
    Wake,
    /// Every event queued before this one has been handed to the sink.
    Flush(mpsc::Sender<()>),
}

fn shared() -> &'static Shared {
    static SHARED: OnceLock<Shared> = OnceLock::new();
    SHARED.get_or_init(|| Shared {
        installed: Mutex::new(None),
        any: AtomicBool::new(false),
        next_id: AtomicU64::new(1),
        limiter: Mutex::new(Limiter::default()),
        drops: Drops::default(),
        queued: AtomicU64::new(0),
        stalled: AtomicBool::new(false),
        tx: OnceLock::new(),
    })
}

thread_local! {
    /// Set on the writer thread: whatever the sink does there is never recorded.
    static ON_WRITER: Cell<bool> = const { Cell::new(false) };
}

/// Installs the sink every own act goes to, and the level lookup. Replaces an earlier one. The
/// returned guard closes it ([`SinkGuard::close`]) when dropped, unless another install
/// replaced it since.
#[must_use = "dropping the guard closes the sink"]
pub fn install(sink: Sink, levels: Levels) -> SinkGuard {
    let s = shared();
    let id = s.next_id.fetch_add(1, Ordering::Relaxed);
    let tx = s.tx.get_or_init(start_writer).clone();
    *lock(&s.installed) = Some(Arc::new(Installed {
        id,
        sink,
        levels,
        tx: tx.clone(),
    }));
    s.any.store(true, Ordering::Release);
    // Wakes the writer to report acts dropped before this sink came in. A full queue needs no
    // wake: the writer reports them with its next batch.
    let _ = tx.try_send(Msg::Wake);
    SinkGuard { id, closed: false }
}

/// Closes its sink when dropped or [closed](SinkGuard::close).
#[derive(Debug)]
pub struct SinkGuard {
    id: u64,
    closed: bool,
}

impl SinkGuard {
    /// Writes out every act recorded so far, coalesced counts included ([`flush`]), then
    /// uninstalls the sink. `Err(n)`: the writer didn't finish in [`FLUSH_WAIT`], and `n`
    /// events still queued are lost (the caller logs it). A guard another install replaced
    /// does nothing.
    pub fn close(mut self) -> Result<(), u64> {
        self.closed = true;
        close(self.id)
    }
}

impl Drop for SinkGuard {
    fn drop(&mut self) {
        if !self.closed {
            if let Err(lost) = close(self.id) {
                eprintln!("tamma: {lost} act events were still queued when their sink closed");
            }
        }
    }
}

fn close(id: u64) -> Result<(), u64> {
    let s = shared();
    let mine = lock(&s.installed).as_ref().is_some_and(|i| i.id == id);
    if !mine {
        return Ok(());
    }
    let complete = flush();
    let mut installed = lock(&s.installed);
    if installed.as_ref().is_some_and(|i| i.id == id) {
        *installed = None;
        s.any.store(false, Ordering::Release);
        // A test's filter goes with its sink, never into a later one.
        #[cfg(any(test, feature = "test-fixtures"))]
        {
            *lock(test_keep()) = None;
        }
    }
    drop(installed);
    if complete {
        Ok(())
    } else {
        Err(s.queued.load(Ordering::Relaxed))
    }
}

/// Writes out every coalesced count still waiting for its window to end, then waits until every
/// act recorded so far on any thread has reached the sink (tests, shutdown). `false` when the
/// writer didn't finish within [`FLUSH_WAIT`]; what it hasn't written yet stays queued.
pub fn flush() -> bool {
    flush_within(FLUSH_WAIT)
}

/// [`flush`] with its time limit.
fn flush_within(limit: Duration) -> bool {
    let s = shared();
    let installed = lock(&s.installed).clone();
    if let Some(installed) = &installed {
        let waiting = lock(&s.limiter).drain();
        for (act, n) in waiting {
            enqueue(s, installed, act, n);
        }
    }
    let Some(tx) = s.tx.get() else {
        return true;
    };
    let deadline = Instant::now() + limit;
    let (done, wait) = mpsc::channel();
    // Never a blocking send: a writer stuck on a hung store can't hold shutdown past the limit.
    let mut msg = Msg::Flush(done);
    loop {
        match tx.try_send(msg) {
            Ok(()) => break,
            Err(TrySendError::Full(m)) if Instant::now() < deadline => {
                msg = m;
                std::thread::sleep(Duration::from_millis(5));
            }
            // Out of time, or a writer that never started: what is queued stays unwritten.
            Err(_) => return false,
        }
    }
    wait.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .is_ok()
}

/// Records one of Tamma's own acts. Never fails, and never blocks except an urgent act's short
/// wait for queue room: an act on the writer thread is skipped (see the module docs), and one
/// that can't be recorded (no sink, a full queue) is counted and reported later in an
/// [`act::ACTS_DROPPED`] event.
pub fn record(act: OwnAct) {
    if ON_WRITER.with(Cell::get) {
        return;
    }
    #[cfg(any(test, feature = "test-fixtures"))]
    if !kept_by_test(&act) {
        return;
    }
    let s = shared();
    let installed = if s.any.load(Ordering::Acquire) {
        lock(&s.installed).clone()
    } else {
        None
    };
    let Some(installed) = installed else {
        s.drops.no_sink.fetch_add(1, Ordering::Relaxed);
        return;
    };
    let coalesce = coalescable(&act, installed.levels);
    let now = Instant::now();
    let mut out = Vec::new();
    {
        let mut limiter = lock(&s.limiter);
        out.extend(limiter.take_expired(now));
        if !coalesce {
            out.push((act, 0));
        } else if let Some(pending) = limiter.admit(act, now) {
            out.push((pending, 0));
        }
    }
    for (act, coalesced) in out {
        enqueue(s, &installed, act, coalesced);
    }
}

/// Whether `act` may be folded into a count: one its site marks, or an act whose id has a known level of at
/// most [`COALESCE_MAX_LEVEL`]. An id with no level never is.
fn coalescable(act: &OwnAct, levels: Levels) -> bool {
    act.fold || levels(act.action_id).is_some_and(|l| l <= COALESCE_MAX_LEVEL)
}

fn enqueue(s: &Shared, installed: &Installed, act: OwnAct, coalesced: u64) {
    // One wait budget for a burst: once an urgent act has waited [`URGENT_WAIT`] in vain, the
    // next ones don't wait until the queue takes an event again.
    let wait = (installed.levels)(act.action_id).is_some_and(|l| l >= URGENT_LEVEL)
        && !s.stalled.load(Ordering::Relaxed);
    let deadline = Instant::now() + URGENT_WAIT;
    let mut msg = Msg::Event(finish(act, installed.levels, coalesced));
    s.queued.fetch_add(1, Ordering::Relaxed);
    loop {
        match installed.tx.try_send(msg) {
            Ok(()) => {
                s.stalled.store(false, Ordering::Relaxed);
                return;
            }
            Err(TrySendError::Full(m)) if wait && Instant::now() < deadline => {
                msg = m;
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(_) => {
                if wait {
                    s.stalled.store(true, Ordering::Relaxed);
                }
                s.queued.fetch_sub(1, Ordering::Relaxed);
                s.drops.queue_full.fetch_add(1, Ordering::Relaxed);
                return;
            }
        }
    }
}

/// The event as the store keeps it: the act's fields plus the ones every act event carries,
/// less any field its type doesn't allow ([`act::sanitize`]; their names go in `dropped`), in
/// the slim stored form ([`act::slim`]).
fn finish(act: OwnAct, levels: Levels, coalesced: u64) -> OwnEvent {
    let OwnAct {
        event_type,
        action_id,
        mut body,
        ..
    } = act;
    body.insert("actionId".into(), json!(action_id));
    body.insert("level".into(), json!(levels(action_id)));
    body.insert("decision".into(), json!(act::Decision::Auto.as_str()));
    body.insert("decidedBy".into(), json!("tamma"));
    body.insert("actor".into(), json!("tamma"));
    // Outside any run: no workflow, turn or tool call, and no thread to tag.
    body.insert("workflowId".into(), Value::Null);
    body.insert("turnId".into(), Value::Null);
    body.insert("toolCallId".into(), Value::Null);
    if coalesced > 0 {
        body.insert("coalesced".into(), json!(coalesced));
    }
    let removed = act::sanitize(event_type, &mut body);
    if !removed.is_empty() {
        body.insert("dropped".into(), json!(removed));
    }
    // Stored small: nulls and defaults are left out ([`act::full`] restores them).
    act::slim(event_type, &mut body, None);
    OwnEvent {
        event_type,
        payload: Value::Object(body),
    }
}

fn start_writer() -> SyncSender<Msg> {
    let (tx, rx) = mpsc::sync_channel(QUEUE);
    let spawned = std::thread::Builder::new()
        .name("tamma-act-writer".into())
        .spawn(move || writer(&rx));
    if let Err(e) = spawned {
        // The queue's receiver went with the closure: every send now fails and is counted
        // (as `queueFull`); with no writer there is no sink to report the count to.
        eprintln!("tamma: act events are off, the writer thread didn't start: {e}");
    }
    tx
}

fn writer(rx: &Receiver<Msg>) {
    ON_WRITER.with(|w| w.set(true));
    let s = shared();
    loop {
        // The sender lives in a static, so the queue never disconnects: an error is a tick.
        let first = rx.recv_timeout(TICK).ok();
        let mut batch = Vec::new();
        let mut flushed = Vec::new();
        let mut next = first;
        while let Some(m) = next.take() {
            match m {
                Msg::Event(e) => batch.push(e),
                Msg::Wake => {}
                Msg::Flush(done) => flushed.push(done),
            }
            if batch.len() < BATCH {
                next = rx.try_recv().ok();
            }
        }
        let queued = batch.len() as u64;
        let installed = lock(&s.installed).clone();
        match &installed {
            Some(installed) => write(s, installed, batch),
            // The sink went away while these waited: they are dropped, and counted.
            None => {
                s.drops
                    .no_sink
                    .fetch_add(batch.len() as u64, Ordering::Relaxed);
            }
        }
        s.queued.fetch_sub(queued, Ordering::Relaxed);
        for done in flushed {
            let _ = done.send(());
        }
    }
}

/// Hands `batch` to the sink, after the counts of storms whose window ended with no later act to
/// carry them, and first an [`act::ACTS_DROPPED`] event when acts were dropped since the last.
fn write(s: &Shared, installed: &Installed, mut batch: Vec<OwnEvent>) {
    let expired = lock(&s.limiter).take_expired(Instant::now());
    for (act, n) in expired {
        batch.push(finish(act, installed.levels, n));
    }
    let drops = s.drops.take();
    let acts = batch.len() as u64;
    if drops.iter().any(|&n| n > 0) {
        batch.insert(0, finish(dropped_act(drops), installed.levels, 0));
    }
    if batch.is_empty() {
        return;
    }
    // A panicking sink is a failed append: counted, and the writer carries on.
    let appended = std::panic::catch_unwind(AssertUnwindSafe(|| (installed.sink)(batch)));
    if !matches!(appended, Ok(Ok(()))) {
        // Reported with the next batch the sink takes.
        s.drops.restore(drops);
        s.drops.sink_failed.fetch_add(acts, Ordering::Relaxed);
    }
}

/// The act that reports drops: `[no_sink, queue_full, sink_failed]` and their sum.
fn dropped_act([no_sink, queue_full, sink_failed]: [u64; 3]) -> OwnAct {
    let mut body = Map::new();
    body.insert("count".into(), json!(no_sink + queue_full + sink_failed));
    body.insert("noSink".into(), json!(no_sink));
    body.insert("queueFull".into(), json!(queue_full));
    body.insert("sinkFailed".into(), json!(sink_failed));
    OwnAct {
        event_type: act::ACTS_DROPPED,
        action_id: "plumbing.events",
        key: String::new(),
        body,
        fold: false,
    }
}

/// The per-key rate limit.
#[derive(Default)]
struct Limiter {
    keys: HashMap<String, Bucket>,
}

struct Bucket {
    window_start: Instant,
    window: Duration,
    sent: u32,
    suppressed: u64,
    /// The latest suppressed act: written with the count when the window ends.
    sample: Option<OwnAct>,
}

impl Limiter {
    /// Lets `act` through (returning it) or folds it into its key's count. Past [`MAX_KEYS`]
    /// keys a new key isn't tracked: its acts go through one by one.
    fn admit(&mut self, act: OwnAct, now: Instant) -> Option<OwnAct> {
        if !self.keys.contains_key(&act.key) && self.keys.len() >= MAX_KEYS {
            return Some(act);
        }
        let bucket = self.keys.entry(act.key.clone()).or_insert(Bucket {
            window_start: now,
            window: WINDOW,
            sent: 0,
            suppressed: 0,
            sample: None,
        });
        if bucket.sent < BURST {
            bucket.sent += 1;
            Some(act)
        } else {
            bucket.suppressed += 1;
            bucket.sample = Some(act);
            None
        }
    }

    /// Ends every window that has run out. A storm comes back with its count and goes on in a
    /// window twice as long, with no burst; a quiet key is forgotten.
    fn take_expired(&mut self, now: Instant) -> Vec<(OwnAct, u64)> {
        let mut out = Vec::new();
        self.keys.retain(|_, b| {
            if now.duration_since(b.window_start) < b.window {
                return true;
            }
            let Some(sample) = b.sample.take() else {
                return false;
            };
            out.push((sample, b.suppressed));
            b.window_start = now;
            b.window = (b.window * 2).min(MAX_WINDOW);
            b.sent = BURST;
            b.suppressed = 0;
            true
        });
        out
    }
}

impl Limiter {
    /// Takes every count still waiting for its window to end (shutdown, [`flush`]). The windows
    /// go on: a storm stays a storm.
    fn drain(&mut self) -> Vec<(OwnAct, u64)> {
        self.keys
            .values_mut()
            .filter_map(|b| {
                let sample = b.sample.take()?;
                Some((sample, std::mem::take(&mut b.suppressed)))
            })
            .collect()
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Serializes tests that install the process-wide sink.
#[cfg(any(test, feature = "test-fixtures"))]
pub fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    lock(&LOCK)
}

/// Installs a sink that collects every event, for tests. Hold [`test_lock`] while using it.
/// Every action id has level 1 here, so every act may be coalesced: a test of folding (or of
/// an act that must not fold) uses [`collect_with_levels`] with the shipped matrix's level.
#[cfg(any(test, feature = "test-fixtures"))]
pub fn collect() -> (SinkGuard, Arc<Mutex<Vec<OwnEvent>>>) {
    collect_with_levels(|_| Some(1))
}

/// [`collect`] with the action ids' levels given by `levels` (for example the shipped
/// matrix's level for the one id a test records), so coalescing behaves as it does for real.
#[cfg(any(test, feature = "test-fixtures"))]
pub fn collect_with_levels(levels: Levels) -> (SinkGuard, Arc<Mutex<Vec<OwnEvent>>>) {
    *lock(test_keep()) = None;
    collect_installing(levels)
}

/// Which acts a test's sink takes: `None` takes them all.
#[cfg(any(test, feature = "test-fixtures"))]
type TestKeep = Arc<dyn Fn(&OwnAct) -> bool + Send + Sync>;

#[cfg(any(test, feature = "test-fixtures"))]
fn test_keep() -> &'static Mutex<Option<TestKeep>> {
    static KEEP: Mutex<Option<TestKeep>> = Mutex::new(None);
    &KEEP
}

#[cfg(any(test, feature = "test-fixtures"))]
fn kept_by_test(act: &OwnAct) -> bool {
    lock(test_keep()).as_ref().is_none_or(|keep| keep(act))
}

/// [`collect_with_levels`] that takes only the acts `keep` accepts, by their rate-limit key
/// (which names the file or program exactly, where an event's shown path may not). Another
/// test's acts are never seen, even with no [`test_lock`] held around them: every temp folder
/// shows as the same redacted path, so an event's payload cannot tell two tests apart.
#[cfg(any(test, feature = "test-fixtures"))]
pub fn collect_where(
    levels: Levels,
    keep: impl Fn(&OwnAct) -> bool + Send + Sync + 'static,
) -> (SinkGuard, Arc<Mutex<Vec<OwnEvent>>>) {
    *lock(test_keep()) = Some(Arc::new(keep));
    collect_installing(levels)
}

#[cfg(any(test, feature = "test-fixtures"))]
fn collect_installing(levels: Levels) -> (SinkGuard, Arc<Mutex<Vec<OwnEvent>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let into = seen.clone();
    lock(&shared().limiter).keys.clear();
    // Acts other tests ran with no sink in: not this test's to see.
    shared().drops.take();
    let guard = install(
        Arc::new(move |batch: Vec<OwnEvent>| {
            lock(&into).extend(batch);
            Ok(())
        }),
        levels,
    );
    (guard, seen)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_state_file_and_a_web_request_are_stored_small_and_without_an_address() {
        let levels: Levels = |id| match id {
            "fs.write" => Some(25),
            "web.fetch" | "fs.delete" => Some(30),
            _ => None,
        };
        let file = std::path::Path::new("state/index.json");
        for (act, ty, stored) in [
            (
                OwnAct::state_written(file, 7, true),
                act::STATE_WRITTEN,
                json!({"actionId": "fs.write", "level": 25, "path": "state/index.json",
                       "bytes": 7, "status": "ok"}),
            ),
            (
                OwnAct::state_removed(file, false),
                act::STATE_REMOVED,
                json!({"actionId": "fs.delete", "level": 30, "path": "state/index.json",
                       "status": "failed"}),
            ),
            (
                OwnAct::state_swept(std::path::Path::new("state/turn-scratch"), 2, 1),
                act::STATE_REMOVED,
                json!({"actionId": "fs.delete", "level": 30, "path": "state/turn-scratch",
                       "status": "failed", "removed": 2, "kept": 1}),
            ),
            (
                OwnAct::web_requested(
                    "flows.example",
                    "flows.index",
                    WebOutcome {
                        status: "unchanged",
                        http_status: Some(304),
                        ..Default::default()
                    },
                ),
                act::WEB_REQUESTED,
                json!({"actionId": "web.fetch", "level": 30, "host": "flows.example",
                       "purpose": "flows.index", "status": "unchanged", "httpStatus": 304}),
            ),
        ] {
            let event = finish(act, levels, 0);
            assert_eq!((event.event_type, &event.payload), (ty, &stored));
            let full = act::full(ty, &event.payload);
            assert_eq!(full["actor"], "tamma");
            assert_eq!(full["decidedBy"], "tamma");
            assert!(act::missing_fields(ty, &full).is_empty());
            assert!(act::content_keys(&event.payload).is_empty());
        }
    }

    #[test]
    fn only_the_same_end_of_the_same_request_or_write_folds() {
        let none: Levels = |_| Some(30);
        let end = |status, reason| WebOutcome {
            status,
            reason,
            ..Default::default()
        };
        let asked = |host: &str, purpose, end| OwnAct::web_requested(host, purpose, end);
        let one = asked("a", "x", end("failed", Some("dns")));
        assert!(coalescable(&one, none));
        assert_eq!(one.key, asked("a", "x", end("failed", Some("dns"))).key);
        for other in [
            asked("b", "x", end("failed", Some("dns"))),
            asked("a", "y", end("failed", Some("dns"))),
            asked("a", "x", end("failed", Some("tls"))),
            asked("a", "x", end("ok", None)),
        ] {
            assert_ne!(one.key, other.key);
        }
        let file = std::path::Path::new("state/index.json");
        let written = |ok| OwnAct::state_written(file, 1, ok);
        assert!(coalescable(&written(true), none) && !coalescable(&written(false), none));
        assert_ne!(written(true).key, written(false).key);
        assert!(!coalescable(&OwnAct::state_removed(file, true), none));
    }

    /// A test that collects only its own acts never sees another's, though both are recorded
    /// while its sink is in.
    #[test]
    fn collect_where_takes_only_the_acts_it_keeps() {
        let _l = test_lock();
        let (sink, seen) = collect_where(|_| Some(1), |a| a.key.starts_with("mine/"));
        record(act("theirs/a"));
        record(act("mine/a"));
        assert!(flush());
        drop(sink);
        // A sink installed without `collect` (as the daemon's is) takes every act: the
        // filter went with the test's sink.
        let everything = Arc::new(Mutex::new(Vec::new()));
        let into = everything.clone();
        let all = install(
            Arc::new(move |batch: Vec<OwnEvent>| {
                lock(&into).extend(batch);
                Ok(())
            }),
            |_| Some(1),
        );
        record(act("theirs/b"));
        assert!(flush());
        drop(all);
        let marked = |v: &Arc<Mutex<Vec<OwnEvent>>>| {
            lock(v)
                .iter()
                .filter(|e| e.payload["program"] == MARK)
                .count()
        };
        assert_eq!(marked(&seen), 1, "only its own act");
        assert_eq!(
            marked(&everything),
            1,
            "a plain collect takes every act again"
        );
    }

    /// Marks this module's acts: other tests in the crate start programs while a sink is in.
    const MARK: &str = "act-own-test";

    fn act(key: &str) -> OwnAct {
        let mut body = Map::new();
        body.insert("program".into(), json!(MARK));
        OwnAct {
            event_type: act::PROCESS_STARTED,
            action_id: "git.read",
            key: key.into(),
            body,
            fold: false,
        }
    }

    /// The reader's form of a stored event ([`act::full`]).
    fn full(e: &OwnEvent) -> Value {
        act::full(e.event_type, &e.payload)
    }

    fn mine(seen: &Mutex<Vec<OwnEvent>>) -> Vec<OwnEvent> {
        lock(seen)
            .iter()
            .filter(|e| e.payload["program"] == MARK)
            .cloned()
            .collect()
    }

    #[test]
    fn nothing_is_recorded_without_a_sink() {
        let _l = test_lock();
        record(act("a"));
        let (_g, seen) = collect();
        flush();
        assert!(mine(&seen).is_empty());
    }

    #[test]
    fn an_act_reaches_the_sink_with_the_fields_every_act_event_carries() {
        let _l = test_lock();
        let (_g, seen) = collect();
        record(act("b"));
        flush();
        let seen = mine(&seen);
        assert_eq!(seen.len(), 1);
        let e = &seen[0];
        assert_eq!(e.event_type, "ACT.PROCESS.STARTED");
        let full = full(e);
        assert!(
            act::missing_fields(e.event_type, &full).is_empty(),
            "{full}"
        );
        assert!(act::content_keys(&e.payload).is_empty(), "{}", e.payload);
        assert_eq!(full["actionId"], "git.read");
        assert_eq!(full["level"], 1);
        assert_eq!(full["decidedBy"], "tamma");
        assert_eq!(full["actor"], "tamma");
        assert_eq!(full["workflowId"], Value::Null);
        assert_eq!(full["turnId"], Value::Null);
        // Stored small: nulls and defaults are left out.
        for left_out in [
            "workflowId",
            "threadId",
            "turnId",
            "toolCallId",
            "decision",
            "decidedBy",
            "actor",
        ] {
            assert!(
                e.payload.get(left_out).is_none(),
                "{left_out}: {}",
                e.payload
            );
        }
    }

    /// Lets `n` acts on `key` through the limiter; returns how many passed.
    fn admit_n(l: &mut Limiter, key: &str, n: usize, now: Instant) -> usize {
        (0..n).filter(|_| l.admit(act(key), now).is_some()).count()
    }

    #[test]
    fn a_storm_is_coalesced_into_a_count_in_ever_longer_windows() {
        let mut l = Limiter::default();
        let t0 = Instant::now();
        assert_eq!(
            admit_n(&mut l, "storm", BURST as usize + 30, t0),
            BURST as usize
        );
        assert!(
            l.take_expired(t0 + WINDOW / 2).is_empty(),
            "the window is still open"
        );
        // The window ends: the storm's count comes back on its latest act.
        let t1 = t0 + WINDOW;
        let ended = l.take_expired(t1);
        assert_eq!(ended.len(), 1);
        assert_eq!(ended[0].1, 30);
        // The storm goes on: no new burst, and the next window is twice as long.
        assert_eq!(admit_n(&mut l, "storm", 5, t1), 0);
        assert_eq!(l.keys["storm"].window, WINDOW * 2);
        assert!(l.take_expired(t1 + WINDOW).is_empty());
        let t2 = t1 + WINDOW * 2;
        assert_eq!(l.take_expired(t2)[0].1, 5);
        // A quiet window ends the storm: the key starts over with a fresh burst.
        assert!(l.take_expired(t2 + WINDOW * 4).is_empty());
        assert!(!l.keys.contains_key("storm"));
        let t3 = t2 + WINDOW * 4;
        assert_eq!(admit_n(&mut l, "storm", 3, t3), 3);
        // Ordinary acts on other keys pass one by one all along.
        assert_eq!(admit_n(&mut l, "other", 3, t3), 3);
    }

    #[test]
    fn a_storm_window_never_grows_past_a_day() {
        let mut l = Limiter::default();
        let mut now = Instant::now();
        admit_n(&mut l, "poller", BURST as usize + 1, now);
        for _ in 0..20 {
            now += l.keys["poller"].window;
            l.take_expired(now);
            admit_n(&mut l, "poller", 2, now);
        }
        assert_eq!(l.keys["poller"].window, MAX_WINDOW);
    }

    #[test]
    fn acts_above_the_coalescing_level_are_each_recorded() {
        let _l = test_lock();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let into = seen.clone();
        lock(&shared().limiter).keys.clear();
        let _g = install(
            Arc::new(move |batch: Vec<OwnEvent>| {
                lock(&into).extend(batch);
                Ok(())
            }),
            |_| Some(COALESCE_MAX_LEVEL + 1),
        );
        for _ in 0..(BURST + 5) {
            record(act("destructive"));
        }
        flush();
        assert_eq!(mine(&seen).len(), BURST as usize + 5);
    }

    #[test]
    fn keys_past_the_limit_are_recorded_one_by_one() {
        let mut l = Limiter::default();
        let now = Instant::now();
        for i in 0..MAX_KEYS {
            admit_n(&mut l, &format!("k{i}"), 1, now);
        }
        assert_eq!(
            admit_n(&mut l, "one too many", BURST as usize + 5, now),
            BURST as usize + 5
        );
        assert_eq!(l.keys.len(), MAX_KEYS);
    }

    #[test]
    fn only_marked_and_known_low_level_acts_are_coalesced() {
        let low = act("x");
        assert!(coalescable(&low, |_| Some(COALESCE_MAX_LEVEL)));
        assert!(!coalescable(&low, |_| Some(COALESCE_MAX_LEVEL + 1)));
        assert!(!coalescable(&low, |_| Some(40)));
        assert!(!coalescable(&low, |_| None), "an id with no level never is");
        let probe = OwnAct {
            fold: true,
            ..act("ps")
        };
        assert!(coalescable(&probe, |_| Some(40)));
        assert!(coalescable(&probe, |_| None));
    }

    #[test]
    fn acts_with_no_level_are_each_recorded() {
        let _l = test_lock();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let into = seen.clone();
        lock(&shared().limiter).keys.clear();
        let _g = install(
            Arc::new(move |batch: Vec<OwnEvent>| {
                lock(&into).extend(batch);
                Ok(())
            }),
            |_| None,
        );
        for _ in 0..(BURST + 5) {
            record(act("unknown"));
        }
        flush();
        assert_eq!(mine(&seen).len(), BURST as usize + 5);
    }

    #[test]
    fn flush_and_close_write_out_counts_still_waiting_for_their_window() {
        let _l = test_lock();
        let (g, seen) = collect();
        for _ in 0..(BURST + 7) {
            record(act("storm"));
        }
        assert!(flush());
        let got = mine(&seen);
        assert_eq!(got.len(), BURST as usize + 1, "the burst, then one count");
        assert_eq!(got.last().unwrap().payload["coalesced"], 7);
        // The storm goes on; closing the sink writes out what it folded since.
        for _ in 0..3 {
            record(act("storm"));
        }
        assert_eq!(g.close(), Ok(()));
        let got = mine(&seen);
        assert_eq!(got.last().unwrap().payload["coalesced"], 3);
    }

    #[test]
    fn a_panicking_sink_is_counted_and_the_writer_carries_on() {
        let _l = test_lock();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let into = seen.clone();
        let panics = Arc::new(AtomicBool::new(true));
        let once = panics.clone();
        lock(&shared().limiter).keys.clear();
        shared().drops.take();
        let _g = install(
            Arc::new(move |batch: Vec<OwnEvent>| {
                if once.swap(false, Ordering::SeqCst) {
                    panic!("the sink broke");
                }
                lock(&into).extend(batch);
                Ok(())
            }),
            |_| None,
        );
        flush();
        panics.store(true, Ordering::SeqCst);
        record(act("lost to a panic"));
        flush();
        record(act("after"));
        assert!(flush(), "the writer is still running");
        assert_eq!(mine(&seen).len(), 1);
        let r = reports(&seen);
        assert!(
            r.iter().any(|r| r["sinkFailed"].as_u64() >= Some(1)),
            "{r:?}"
        );
    }

    #[test]
    fn the_writer_thread_never_records_what_the_sink_does() {
        let _l = test_lock();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let into = seen.clone();
        lock(&shared().limiter).keys.clear();
        let _g = install(
            Arc::new(move |batch: Vec<OwnEvent>| {
                // The store's own write path running a program, writing a file, …
                record(act("inside the sink"));
                lock(&into).extend(batch);
                Ok(())
            }),
            |_| None,
        );
        record(act("outside"));
        flush();
        flush();
        let seen = mine(&seen);
        assert_eq!(seen.len(), 1, "only the outside act: {seen:?}");
        assert_eq!(full(&seen[0])["level"], Value::Null);
    }

    #[test]
    fn a_dropped_guard_uninstalls_only_its_own_sink() {
        let _l = test_lock();
        let (first, _) = collect();
        let (_second, seen) = collect();
        drop(first);
        record(act("c"));
        flush();
        assert_eq!(mine(&seen).len(), 1);
    }

    /// Installs a sink that collects into the returned list, failing while `fail` is set.
    fn failing_sink(fail: Arc<AtomicBool>) -> (SinkGuard, Arc<Mutex<Vec<OwnEvent>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let into = seen.clone();
        lock(&shared().limiter).keys.clear();
        let guard = install(
            Arc::new(move |batch: Vec<OwnEvent>| {
                if fail.load(Ordering::SeqCst) {
                    return Err("the store is gone".into());
                }
                lock(&into).extend(batch);
                Ok(())
            }),
            |_| None,
        );
        (guard, seen)
    }

    fn reports(seen: &Mutex<Vec<OwnEvent>>) -> Vec<Value> {
        lock(seen)
            .iter()
            .filter(|e| e.event_type == act::ACTS_DROPPED)
            .map(|e| e.payload.clone())
            .collect()
    }

    #[test]
    fn acts_dropped_with_no_sink_are_reported_once_a_sink_comes_in() {
        let _l = test_lock();
        shared().drops.take();
        for _ in 0..3 {
            record(act("before the store"));
        }
        let (_g, seen) = failing_sink(Arc::new(AtomicBool::new(false)));
        flush();
        let r = reports(&seen);
        assert_eq!(r.len(), 1, "{r:?}");
        let r = &r[0];
        assert!(r["noSink"].as_u64().unwrap() >= 3, "{r}");
        assert_eq!(
            r["count"].as_u64().unwrap(),
            ["noSink", "queueFull", "sinkFailed"]
                .iter()
                .map(|k| r[k].as_u64().unwrap())
                .sum::<u64>()
        );
        assert_eq!(r["actionId"], "plumbing.events");
        assert!(
            act::missing_fields(act::ACTS_DROPPED, &act::full(act::ACTS_DROPPED, r)).is_empty(),
            "{r}"
        );
        assert!(r.get("dropped").is_none(), "every field is allowed: {r}");
        // Reported once: the next act brings no second report.
        record(act("after"));
        flush();
        assert_eq!(reports(&seen).len(), 1);
        assert!(mine(&seen).is_empty() || mine(&seen).len() == 1);
    }

    #[test]
    fn a_batch_the_sink_fails_to_append_is_reported_with_the_next_one() {
        let _l = test_lock();
        let fail = Arc::new(AtomicBool::new(false));
        let (_g, seen) = failing_sink(fail.clone());
        flush();
        fail.store(true, Ordering::SeqCst);
        record(act("lost"));
        flush();
        fail.store(false, Ordering::SeqCst);
        record(act("kept"));
        flush();
        assert_eq!(mine(&seen).len(), 1, "only the kept act");
        let r = reports(&seen);
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(r[0]["sinkFailed"].as_u64().unwrap() >= 1, "{}", r[0]);
    }

    #[test]
    fn an_act_the_queue_cant_take_is_counted() {
        let _l = test_lock();
        // A queue of one that nothing drains.
        let (tx, _rx) = mpsc::sync_channel(1);
        let installed = Installed {
            id: 0,
            sink: Arc::new(|_| Ok(())),
            levels: |_| None,
            tx,
        };
        let s = shared();
        let before = s.drops.queue_full.load(Ordering::Relaxed);
        enqueue(s, &installed, act("q"), 0);
        enqueue(s, &installed, act("q"), 0);
        assert_eq!(s.drops.queue_full.load(Ordering::Relaxed) - before, 1);
        s.drops.take();
        // The one that fit never reaches a writer: not this test's to leave queued.
        s.queued.fetch_sub(1, Ordering::Relaxed);
    }

    /// Bytes of type and payload a benchmark-like run may add to the event store through
    /// Tamma's own process acts: 150 events of about 130 bytes, stored slim ([`act::slim`]),
    /// with the git reads, `git add` and the marked check runs folded into counts. The store's
    /// own row (seq, ids, time; about 130 bytes an event) comes on top. Raise it only on
    /// purpose: growth here is growth in every run's history.
    const RUN_BUDGET_BYTES: usize = 21 * 1024;

    /// One workflow run over 30 minutes, as a benchmark task drives Tamma: hundreds of git
    /// reads in its worktree, a few writes, test and install runs, and one-off helpers.
    #[test]
    fn a_benchmark_like_run_stays_within_its_byte_budget() {
        use crate::process::started;
        // A home-folder worktree, built at run time: no user path literal in the source.
        let wt = std::path::Path::new("/")
            .join("Users")
            .join("someone")
            .join("Code/project/.tamma/worktrees/run-1");
        let s = |a: &[&str]| a.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
        let mut plan: Vec<OwnAct> = Vec::new();
        for i in 0..400 {
            let args = match i % 4 {
                0 => s(&["status", "--porcelain=v2"]),
                1 => s(&["rev-parse", "HEAD"]),
                2 => s(&["diff", "--stat"]),
                _ => s(&["log", "-1", "--format=%H"]),
            };
            plan.push(started("git", &args, Some(&wt), None));
        }
        for _ in 0..20 {
            plan.push(started("git", &s(&["add", "-A"]), Some(&wt), None));
            plan.push(started(
                "git",
                &s(&["commit", "-q", "-m", "x"]),
                Some(&wt),
                None,
            ));
        }
        for _ in 0..30 {
            // The workflow's checks mark their runs foldable, as `ports.rs` does.
            let mut check = started("cargo", &s(&["test", "-q"]), Some(&wt), Some("test.run"));
            check.fold = true;
            plan.push(check);
        }
        for _ in 0..10 {
            plan.push(started(
                "npm",
                &s(&["install"]),
                Some(&wt),
                Some("deps.install"),
            ));
        }
        for i in 0..50 {
            plan.push(started(
                &format!("helper-{i}"),
                &s(&["--version"]),
                None,
                None,
            ));
        }
        // The shipped matrix's levels for the ids above.
        let levels: Levels = |id| match id {
            "git.read" => Some(1),
            "fs.write" => Some(25),
            "git.commit" | "test.run" => Some(30),
            _ => Some(40),
        };
        let mut l = Limiter::default();
        let t0 = Instant::now();
        let step = Duration::from_secs(30 * 60) / plan.len() as u32;
        let mut written = Vec::new();
        for (i, a) in plan.into_iter().enumerate() {
            let now = t0 + step * i as u32;
            written.extend(l.take_expired(now));
            if coalescable(&a, levels) {
                written.extend(l.admit(a, now).map(|p| (p, 0)));
            } else {
                written.push((a, 0));
            }
        }
        written.extend(l.take_expired(t0 + MAX_WINDOW * 2));
        let events: Vec<OwnEvent> = written
            .into_iter()
            .map(|(a, n)| finish(a, levels, n))
            .collect();
        let bytes: usize = events
            .iter()
            .map(|e| e.event_type.len() + serde_json::to_vec(&e.payload).unwrap().len())
            .sum();
        println!("{} events, {bytes} bytes", events.len());
        assert!(
            bytes <= RUN_BUDGET_BYTES,
            "{} events, {bytes} bytes, over the {RUN_BUDGET_BYTES} budget",
            events.len()
        );
        // The storm of git reads is coalesced; every other act is its own event.
        assert!(events.len() < 200, "{}", events.len());
    }

    /// A writer stuck on a hung store, with its queue full: `flush` gives up at its limit and
    /// says so, instead of holding shutdown.
    #[test]
    fn flush_gives_up_at_its_limit_when_the_writer_is_stuck_and_the_queue_full() {
        let _l = test_lock();
        lock(&shared().limiter).keys.clear();
        let (release, gate) = mpsc::channel::<()>();
        let gate = Mutex::new(gate);
        let g = install(
            Arc::new(move |_batch: Vec<OwnEvent>| {
                // Blocks until the test lets go (the sender drops).
                let _ = lock(&gate).recv();
                Ok(())
            }),
            |_| Some(COALESCE_MAX_LEVEL + 1),
        );
        for _ in 0..QUEUE + BATCH + 100 {
            record(act("stuck"));
        }
        let started = Instant::now();
        assert!(
            !flush_within(Duration::from_millis(200)),
            "the writer is stuck"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        assert!(shared().drops.queue_full.load(Ordering::Relaxed) > 0);
        drop(release);
        assert_eq!(g.close(), Ok(()));
        shared().drops.take();
    }

    #[test]
    fn a_burst_of_urgent_acts_on_a_full_queue_waits_once_not_per_act() {
        let _l = test_lock();
        // A queue of one that nothing drains.
        let (tx, _rx) = mpsc::sync_channel(1);
        let installed = Installed {
            id: 0,
            sink: Arc::new(|_| Ok(())),
            levels: |_| Some(URGENT_LEVEL),
            tx,
        };
        let s = shared();
        let before = s.drops.queue_full.load(Ordering::Relaxed);
        enqueue(s, &installed, act("fits"), 0);
        let started = Instant::now();
        for _ in 0..20 {
            enqueue(s, &installed, act("urgent"), 0);
        }
        let took = started.elapsed();
        assert!(took >= URGENT_WAIT, "the first one waits: {took:?}");
        assert!(took < URGENT_WAIT * 4, "the rest don't: {took:?}");
        assert_eq!(s.drops.queue_full.load(Ordering::Relaxed) - before, 20);
        s.drops.take();
        s.queued.fetch_sub(1, Ordering::Relaxed);
        s.stalled.store(false, Ordering::Relaxed);
    }
}
