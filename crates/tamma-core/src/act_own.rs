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
//!    act as dropped when no sink is installed (tests, tools without a store, a daemon that
//!    hasn't opened its store yet).
//! 2. A per-key limit lets ordinary acts through one by one ([`BURST`] per [`WINDOW`]) and
//!    folds a storm (a poll loop, a burst of `git rev-parse`) into one event per window that
//!    carries `coalesced: n`. While the storm lasts each window is twice as long as the last, up
//!    to [`MAX_WINDOW`], so a poller that never stops writes about one event a day; a quiet
//!    window ends the storm. Memory is bounded by [`MAX_KEYS`].
//! 3. The finished event goes on a bounded queue ([`QUEUE`]); a full queue drops it and counts
//!    the drop.
//! 4. One writer thread hands queued events to the installed sink, in batches. A batch the sink
//!    fails to append is counted as dropped too.
//!
//! No drop is silent: every act dropped for want of a sink, queue room or a working append is
//! counted, and the first batch the sink takes after that starts with one
//! [`act::ACTS_DROPPED`] event carrying the counts by reason.
//!
//! No recursion: the sink (the event store's append) runs only on the writer thread, and
//! [`record`] on that thread returns without recording. Whatever the store's own write path does
//! (its SQLite writes, its blob files) is never recorded, so recording can never feed itself.
//! [`record`] never blocks on the store either: a caller holding a lock the store needs can't
//! deadlock against it.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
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
/// Keys tracked at once. A new key past this is coalesced into one overflow count.
pub const MAX_KEYS: usize = 4096;
/// Events waiting for the writer thread. Past this, events are dropped and counted.
pub const QUEUE: usize = 8192;
/// Most events the writer hands the sink at once.
pub const BATCH: usize = 256;
/// Acts above this level are never coalesced: each one is its own event.
pub const COALESCE_MAX_LEVEL: u8 = 40;
/// How often the writer flushes the counts of coalesced storms whose window has ended.
const TICK: Duration = Duration::from_secs(5);

/// One act event ready for the store: its type, payload and tags.
#[derive(Debug, Clone, PartialEq)]
pub struct OwnEvent {
    pub event_type: &'static str,
    pub payload: Value,
    pub tags: Vec<(String, String)>,
}

/// What a sink does with a batch of events: append them to the event store. An `Err` means the
/// batch wasn't kept; its events are counted as dropped.
pub type Sink = Arc<dyn Fn(Vec<OwnEvent>) -> Result<(), String> + Send + Sync>;
/// An action id's level in the shipped matrix (`None` when the matrix doesn't know it).
pub type Levels = fn(&str) -> Option<u8>;

/// One of Tamma's own acts, before it is limited and queued.
#[derive(Debug, Clone)]
pub struct OwnAct {
    /// An `ACT.*` type from [`act::OWN_TYPES`].
    pub event_type: &'static str,
    /// The action id from the shipped matrix.
    pub action_id: &'static str,
    /// What the rate limit counts by: the same act on the same target.
    pub key: String,
    /// The act's own fields (never content).
    pub body: Map<String, Value>,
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
    tx: OnceLock<SyncSender<Msg>>,
}

/// Acts dropped since the last [`act::ACTS_DROPPED`] event, by reason.
#[derive(Default)]
struct Drops {
    /// Recorded while no sink was installed, or queued when the sink went away.
    no_sink: AtomicU64,
    /// Not taken by the queue: it was full, or the writer thread never started.
    queue_full: AtomicU64,
    /// In a batch the sink failed to append.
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
        tx: OnceLock::new(),
    })
}

thread_local! {
    /// Set on the writer thread: whatever the sink does there is never recorded.
    static ON_WRITER: Cell<bool> = const { Cell::new(false) };
    /// The run this thread is working for ([`scope`]).
    static SCOPE: RefCell<Vec<Scope>> = const { RefCell::new(Vec::new()) };
}

/// Installs the sink every own act goes to, and the level lookup. Replaces an earlier one. The
/// returned guard uninstalls it when dropped (unless another install replaced it since).
#[must_use = "dropping the guard uninstalls the sink"]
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
    SinkGuard { id }
}

/// Uninstalls its sink when dropped.
#[derive(Debug)]
pub struct SinkGuard {
    id: u64,
}

impl Drop for SinkGuard {
    fn drop(&mut self) {
        let s = shared();
        let mut installed = lock(&s.installed);
        if installed.as_ref().is_some_and(|i| i.id == self.id) {
            *installed = None;
            s.any.store(false, Ordering::Release);
        }
    }
}

/// Waits until every act recorded so far on any thread has reached the sink (tests, shutdown).
pub fn flush() {
    let Some(tx) = shared().tx.get() else {
        return;
    };
    let (done, wait) = mpsc::channel();
    if tx.send(Msg::Flush(done)).is_ok() {
        let _ = wait.recv_timeout(Duration::from_secs(10));
    }
}

/// The run a thread works for: its acts carry these ids and tags until the guard drops.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Scope {
    pub workflow_id: Option<String>,
    pub thread_id: Option<String>,
    pub project_id: Option<String>,
}

/// Attributes the acts this thread records to `scope` until the guard drops (scopes nest).
#[must_use = "the scope ends when the guard drops"]
pub fn scope(scope: Scope) -> ScopeGuard {
    SCOPE.with(|s| s.borrow_mut().push(scope));
    ScopeGuard {
        _not_send: std::marker::PhantomData,
    }
}

/// Ends a [`scope`] when dropped.
#[derive(Debug)]
pub struct ScopeGuard {
    _not_send: std::marker::PhantomData<*const ()>,
}

impl Drop for ScopeGuard {
    fn drop(&mut self) {
        SCOPE.with(|s| {
            s.borrow_mut().pop();
        });
    }
}

/// Records one of Tamma's own acts. Never blocks, never fails: an act on the writer thread is
/// skipped (see the module docs), and one that can't be recorded (no sink, a full queue) is
/// counted and reported later in an [`act::ACTS_DROPPED`] event.
pub fn record(act: OwnAct) {
    if ON_WRITER.with(Cell::get) {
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
    let scope = SCOPE
        .with(|sc| sc.borrow().last().cloned())
        .unwrap_or_default();
    let now = Instant::now();
    let mut out = Vec::new();
    {
        let mut limiter = lock(&s.limiter);
        for (expired, n) in limiter.take_expired(now) {
            out.push((expired, n));
        }
        if (installed.levels)(act.action_id).is_some_and(|l| l > COALESCE_MAX_LEVEL) {
            out.push(((act, scope.clone()), 0));
        } else if let Some(pending) = limiter.admit(act, &scope, now) {
            out.push((pending, 0));
        }
    }
    for ((act, scope), coalesced) in out {
        enqueue(s, &installed, act, &scope, coalesced);
    }
}

fn enqueue(s: &Shared, installed: &Installed, act: OwnAct, scope: &Scope, coalesced: u64) {
    let event = finish(act, scope, installed.levels, coalesced);
    if installed.tx.try_send(Msg::Event(event)).is_err() {
        s.drops.queue_full.fetch_add(1, Ordering::Relaxed);
    }
}

/// The event as the store keeps it: the act's fields plus the ones every act event carries,
/// less any field its type doesn't allow ([`act::sanitize`]; their names go in `dropped`).
fn finish(act: OwnAct, scope: &Scope, levels: Levels, coalesced: u64) -> OwnEvent {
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
    body.insert("workflowId".into(), json!(scope.workflow_id));
    body.insert(
        "threadId".into(),
        json!(scope.thread_id.as_ref().or(scope.workflow_id.as_ref())),
    );
    body.insert("turnId".into(), Value::Null);
    body.insert("toolCallId".into(), Value::Null);
    if coalesced > 0 {
        body.insert("coalesced".into(), json!(coalesced));
    }
    let removed = act::sanitize(event_type, &mut body);
    if !removed.is_empty() {
        body.insert("dropped".into(), json!(removed));
    }
    let mut tags = Vec::new();
    if let Some(w) = &scope.workflow_id {
        tags.push((act::TAG_WORKFLOW.to_owned(), w.clone()));
    }
    if let Some(t) = scope.thread_id.as_ref().or(scope.workflow_id.as_ref()) {
        tags.push((act::TAG_THREAD.to_owned(), t.clone()));
    }
    if let Some(p) = &scope.project_id {
        tags.push((act::TAG_PROJECT.to_owned(), p.clone()));
    }
    OwnEvent {
        event_type,
        payload: Value::Object(body),
        tags,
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
        let first = match rx.recv_timeout(TICK) {
            Ok(m) => Some(m),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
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
        for done in flushed {
            let _ = done.send(());
        }
    }
}

/// Hands `batch` to the sink, after the counts of storms whose window ended with no later act to
/// carry them, and first an [`act::ACTS_DROPPED`] event when acts were dropped since the last.
fn write(s: &Shared, installed: &Installed, mut batch: Vec<OwnEvent>) {
    let expired = lock(&s.limiter).take_expired(Instant::now());
    for ((act, scope), n) in expired {
        batch.push(finish(act, &scope, installed.levels, n));
    }
    let drops = s.drops.take();
    let acts = batch.len() as u64;
    if drops.iter().any(|&n| n > 0) {
        batch.insert(
            0,
            finish(dropped_act(drops), &Scope::default(), installed.levels, 0),
        );
    }
    if batch.is_empty() {
        return;
    }
    if (installed.sink)(batch).is_err() {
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
    }
}

/// The per-key rate limit.
#[derive(Default)]
struct Limiter {
    keys: HashMap<String, Bucket>,
    /// Acts past [`MAX_KEYS`] new keys, folded into the next admitted act's `coalesced`.
    overflow: u64,
}

struct Bucket {
    window_start: Instant,
    window: Duration,
    sent: u32,
    suppressed: u64,
    /// The latest suppressed act: written with the count when the window ends.
    sample: Option<(OwnAct, Scope)>,
}

impl Limiter {
    /// Lets `act` through (returning it) or folds it into its key's count. The key is the act's
    /// own plus the run it belongs to, so one run's storm never hides another run's acts.
    fn admit(&mut self, mut act: OwnAct, scope: &Scope, now: Instant) -> Option<(OwnAct, Scope)> {
        if let Some(w) = &scope.workflow_id {
            act.key = format!("{} {w}", act.key);
        }
        if !self.keys.contains_key(&act.key) && self.keys.len() >= MAX_KEYS {
            self.overflow += 1;
            return None;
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
            if self.overflow > 0 {
                act.body.insert("overflow".into(), json!(self.overflow));
                self.overflow = 0;
            }
            Some((act, scope.clone()))
        } else {
            bucket.suppressed += 1;
            bucket.sample = Some((act, scope.clone()));
            None
        }
    }

    /// Ends every window that has run out. A storm comes back with its count and goes on in a
    /// window twice as long, with no burst; a quiet key is forgotten.
    fn take_expired(&mut self, now: Instant) -> Vec<((OwnAct, Scope), u64)> {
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
#[cfg(any(test, feature = "test-fixtures"))]
pub fn collect() -> (SinkGuard, Arc<Mutex<Vec<OwnEvent>>>) {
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
        |_| Some(1),
    );
    (guard, seen)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        }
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
        {
            let _s = scope(Scope {
                workflow_id: Some("wf-1".into()),
                thread_id: None,
                project_id: Some("p-1".into()),
            });
            record(act("b"));
        }
        flush();
        let seen = mine(&seen);
        assert_eq!(seen.len(), 1);
        let e = &seen[0];
        assert_eq!(e.event_type, "ACT.PROCESS.STARTED");
        assert!(act::missing_fields(&e.payload).is_empty(), "{}", e.payload);
        assert!(act::content_keys(&e.payload).is_empty(), "{}", e.payload);
        assert_eq!(e.payload["actionId"], "git.read");
        assert_eq!(e.payload["level"], 1);
        assert_eq!(e.payload["decidedBy"], "tamma");
        assert_eq!(e.payload["workflowId"], "wf-1");
        assert_eq!(e.payload["threadId"], "wf-1");
        assert!(e.tags.contains(&("projectId".into(), "p-1".into())));
    }

    /// Lets `n` acts on `key` through the limiter; returns how many passed.
    fn admit_n(l: &mut Limiter, key: &str, n: usize, now: Instant) -> usize {
        (0..n)
            .filter(|_| l.admit(act(key), &Scope::default(), now).is_some())
            .count()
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
    fn one_runs_storm_never_hides_another_runs_acts() {
        let mut l = Limiter::default();
        let now = Instant::now();
        let run = |w: &str| Scope {
            workflow_id: Some(w.into()),
            ..Scope::default()
        };
        let passed = |l: &mut Limiter, w: &str| {
            (0..BURST + 5)
                .filter(|_| l.admit(act("k"), &run(w), now).is_some())
                .count()
        };
        assert_eq!(passed(&mut l, "wf-a"), BURST as usize);
        assert_eq!(passed(&mut l, "wf-b"), BURST as usize);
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
    fn keys_past_the_limit_are_counted_on_the_next_act() {
        let mut l = Limiter::default();
        let now = Instant::now();
        for i in 0..MAX_KEYS {
            admit_n(&mut l, &format!("k{i}"), 1, now);
        }
        assert_eq!(admit_n(&mut l, "one too many", 1, now), 0);
        let (next, _) = l.admit(act("k0"), &Scope::default(), now).unwrap();
        assert_eq!(next.body["overflow"], 1);
        let (after, _) = l.admit(act("k1"), &Scope::default(), now).unwrap();
        assert!(after.body.get("overflow").is_none(), "counted once");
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
        assert_eq!(seen[0].payload["level"], Value::Null);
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
        assert!(act::missing_fields(r).is_empty(), "{r}");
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
        enqueue(s, &installed, act("q"), &Scope::default(), 0);
        enqueue(s, &installed, act("q"), &Scope::default(), 0);
        assert_eq!(s.drops.queue_full.load(Ordering::Relaxed) - before, 1);
        s.drops.take();
    }

    /// Bytes a benchmark-like run may add to the event store through Tamma's own process acts
    /// (about 141 events of about 375 bytes, mostly the fields every act event carries). Raise it
    /// only on purpose: growth here is growth in every run's history.
    const RUN_BUDGET_BYTES: usize = 56 * 1024;

    /// One workflow run over 30 minutes, as a benchmark task drives Tamma: hundreds of git
    /// reads in its worktree, a few writes, test and install runs, and one-off helpers.
    #[test]
    fn a_benchmark_like_run_stays_within_its_byte_budget() {
        use crate::process::started;
        let wt = std::path::PathBuf::from("/Users/someone/Code/project/.tamma/worktrees/run-1");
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
            plan.push(started(
                "cargo",
                &s(&["test", "-q"]),
                Some(&wt),
                Some("test.run"),
            ));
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
        let scope = Scope {
            workflow_id: Some("wf-0123456789abcdef".into()),
            thread_id: None,
            project_id: Some("p-0123456789abcdef".into()),
        };
        let mut l = Limiter::default();
        let t0 = Instant::now();
        let step = Duration::from_secs(30 * 60) / plan.len() as u32;
        let mut written = Vec::new();
        for (i, a) in plan.into_iter().enumerate() {
            let now = t0 + step * i as u32;
            written.extend(l.take_expired(now));
            written.extend(l.admit(a, &scope, now).map(|p| (p, 0)));
        }
        written.extend(l.take_expired(t0 + MAX_WINDOW * 2));
        let events: Vec<OwnEvent> = written
            .into_iter()
            .map(|((a, sc), n)| finish(a, &sc, |_| Some(1), n))
            .collect();
        let bytes: usize = events
            .iter()
            .map(|e| {
                e.event_type.len()
                    + serde_json::to_vec(&e.payload).unwrap().len()
                    + e.tags.iter().map(|(k, v)| k.len() + v.len()).sum::<usize>()
            })
            .sum();
        println!("{} events, {bytes} bytes", events.len());
        assert!(
            bytes <= RUN_BUDGET_BYTES,
            "{} events, {bytes} bytes, over the {RUN_BUDGET_BYTES} budget",
            events.len()
        );
        // The storm of git reads is coalesced, not written act by act.
        assert!(events.len() < 200, "{}", events.len());
    }
}
