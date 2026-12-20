//! D2-6 performance gates. Each append time is held to work of the same kind timed on the
//! same machine in the same window, not to a clock: a slow or busy runner slows both sides.
//! Enforced, in order:
//! - no constant cost per append: the median append of a batch of 100 within
//!   [`COST_FACTOR`] times + 5 ms of the median plain SQLite insert of the same 100 events
//!   (WAL, `synchronous = NORMAL`, as the store opens its writer), each insert timed right
//!   after an append (catches an added cost of about 15 ms per batch);
//! - append latency that does not grow with the store: the median of the last 50 batches
//!   (15,000 to 20,000 events) within 3x + 5 ms of the median of appends to a small store
//!   (under 2,000 events) timed in the same window, so a load burst slows both alike;
//! - no stall storm: append p95 under 1.5 s, and at most one batch over 3 s.
//!
//! Not enforced: stalls shorter than that, and a single long one. Shared CI runners stall a
//! few percent of appends for about half a second even when this test runs alone (Windows job
//! 150918627984: 2,009 events/s, append p95 528 ms), and once for 10 s (Windows job
//! 156370183936, where the medians were 4.9 ms). So a 600 ms stall on every tenth append, or one
//! stall of any length, cannot be told apart from the runner and passes. Throughput is printed
//! but not held to a floor: one runner stall decides it (529 events/s in that job).
//!
//! Also enforced:
//! - DCB replay that rebuilds the live projections exactly, within 60 s;
//! - query p95 under 250 ms;
//! - a TRUNCATE checkpoint that empties the WAL without losing data.
//!
//! The measured values are printed for release evidence.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::{Duration, Instant};

use common::Fixture;
use serde_json::json;
use tamma_core::{EventFilter, EventType, NewEvent, Seq};
use tamma_store::{AppendRequest, CheckpointMode, EventQuery};

const BATCHES: usize = 200;
const BATCH: usize = 100;
const EVENTS: usize = BATCHES * BATCH;

fn batch(b: usize) -> AppendRequest {
    let ty = EventType::parse("TASK.CREATE.COMPLETED").unwrap();
    let events = (0..BATCH)
        .map(|i| {
            let n = b * BATCH + i;
            NewEvent::new(
                ty.clone(),
                json!({"task_id": format!("task-{}", n % 2_000), "workflow_id": format!("wf-{}", n % 16), "n": n}),
            )
            .with_tag("workflowId", &format!("wf-{}", n % 16))
            .unwrap()
        })
        .collect();
    AppendRequest::events(events)
}

fn p95(v: Vec<Duration>) -> Duration {
    percentile(v, 95)
}

fn percentile(mut v: Vec<Duration>, pct: usize) -> Duration {
    v.sort_unstable();
    let rank = (pct * v.len()).div_ceil(100).max(1);
    v[rank - 1]
}

/// How many times a plain SQLite insert of the same batch the median append may take (plus
/// 5 ms). The store also checks the batch against the log (DCB), tags it, seals it and updates
/// its projections, in Rust that a test build does not optimise, so an append costs 12 to 15
/// plain inserts (scratch run 50678342189: Windows, Linux and macOS runners, ten runs each).
/// An added 20 ms per append fails on all three.
const COST_FACTOR: u32 = 25;

/// Plain SQLite with the store's writer settings: what inserting a batch costs on this machine
/// right now, without the store.
struct PlainSqlite {
    _dir: tempfile::TempDir,
    conn: rusqlite::Connection,
}

impl PlainSqlite {
    fn open() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let conn = rusqlite::Connection::open(dir.path().join("plain.db")).unwrap();
        let mode: String = conn
            .query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))
            .unwrap();
        assert!(mode.eq_ignore_ascii_case("wal"), "{mode}");
        conn.pragma_update(None, "synchronous", "NORMAL").unwrap();
        conn.execute_batch(
            "CREATE TABLE events (seq INTEGER PRIMARY KEY, type TEXT NOT NULL, payload TEXT NOT NULL);
             CREATE TABLE tags (seq INTEGER NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL);
             CREATE INDEX tags_by_value ON tags (key, value, seq);",
        )
        .unwrap();
        Self { _dir: dir, conn }
    }

    /// Inserts batch `b`'s events and tags in one transaction, and returns how long it took.
    fn insert(&mut self, b: usize) -> Duration {
        let rows = (0..BATCH)
            .map(|i| {
                let n = b * BATCH + i;
                let payload = json!({"task_id": format!("task-{}", n % 2_000), "workflow_id": format!("wf-{}", n % 16), "n": n});
                (n, payload.to_string(), format!("wf-{}", n % 16))
            })
            .collect::<Vec<_>>();
        let t = Instant::now();
        let tx = self.conn.transaction().unwrap();
        {
            let mut event = tx
                .prepare_cached("INSERT INTO events (seq, type, payload) VALUES (?1, ?2, ?3)")
                .unwrap();
            let mut tag = tx
                .prepare_cached("INSERT INTO tags (seq, key, value) VALUES (?1, 'workflowId', ?2)")
                .unwrap();
            for (n, payload, wf) in &rows {
                let seq = i64::try_from(*n).unwrap() + 1;
                event
                    .execute(rusqlite::params![seq, "TASK.CREATE.COMPLETED", payload])
                    .unwrap();
                tag.execute(rusqlite::params![seq, wf]).unwrap();
            }
        }
        tx.commit().unwrap();
        t.elapsed()
    }
}

/// Whether the median append stays within [`COST_FACTOR`] times + 5 ms of the median plain
/// insert of the same batch, timed alongside it. A cost added to every append moves the median
/// however busy the machine is; stalls do not.
fn append_cost_ok(appends: &[Duration], plain: &[Duration]) -> (bool, Duration, Duration) {
    let append = percentile(appends.to_vec(), 50);
    let plain = percentile(plain.to_vec(), 50);
    (
        append < plain * COST_FACTOR + Duration::from_millis(5),
        append,
        plain,
    )
}

/// Batches at the end of the burst (15,000 to 20,000 events in the store) whose median is
/// checked against appends to a small store timed alongside them.
const LATE: usize = 50;
/// A small store is replaced after this many batches, so it never holds 2,000 events.
const SMALL: usize = 19;
const _: () = assert!(SMALL * BATCH < 2_000, "the small store must stay small");

/// Whether appends to a large store stay within a constant factor of appends to a small
/// store measured in the same time window. A cost that grows with the store (a scan, a lost
/// index) slows every late batch and fails; load that comes and goes slows both alike, and a
/// few stalls do not move a median.
fn append_growth_ok(large: &[Duration], small: &[Duration]) -> (bool, Duration, Duration) {
    let small = percentile(small.to_vec(), 50);
    let large = percentile(large.to_vec(), 50);
    (large < small * 3 + Duration::from_millis(5), small, large)
}

/// Whether the burst had no stall storm: see the module comment for why shorter stalls, and a
/// single long one, pass. Returns the p95, and the second longest batch.
fn append_tail_ok(latencies: &[Duration]) -> (bool, Duration, Duration) {
    let p95 = p95(latencies.to_vec());
    let mut longest = latencies.to_vec();
    longest.sort_unstable_by(|a, b| b.cmp(a));
    let second = longest.get(1).copied().unwrap_or_default();
    (
        p95 < Duration::from_millis(1_500) && second < Duration::from_secs(3),
        p95,
        second,
    )
}

/// The gates' own rules, on made-up times: what passes and what fails without a store.
#[test]
fn the_gates_hold_work_to_work_and_forgive_one_stall() {
    let ms = Duration::from_millis;
    // A constant 100 ms on every append fails, however fast plain SQLite is.
    let plain = vec![ms(1); 200];
    assert!(append_cost_ok(&vec![ms(5); 200], &plain).0);
    assert!(!append_cost_ok(&vec![ms(105); 200], &plain).0);
    // A slow machine slows both sides alike and passes.
    assert!(append_cost_ok(&vec![ms(50); 200], &vec![ms(10); 200]).0);
    // Stalls in a few appends do not move the median.
    let mut stalled = vec![ms(5); 200];
    for s in stalled.iter_mut().step_by(10) {
        *s = ms(600);
    }
    assert!(append_cost_ok(&stalled, &plain).0);
    // One stall of any length passes; two over 3 s, or over 5% over 1.5 s, fail.
    let mut one = vec![ms(5); 200];
    one[100] = Duration::from_secs(10);
    assert!(append_tail_ok(&one).0);
    let mut two = one.clone();
    two[150] = ms(3_500);
    assert!(!append_tail_ok(&two).0);
    let mut storm = vec![ms(5); 200];
    for s in storm.iter_mut().take(11) {
        *s = ms(1_550);
    }
    assert!(!append_tail_ok(&storm).0);
}

#[test]
fn burst_append_replay_query_and_checkpoint_gates() {
    let fx = Fixture::new();
    let store = fx.open();

    // 1. Sustained burst append throughput, growth with the store, and stall storms.
    let mut small_fx = Fixture::new();
    let mut small_store = small_fx.open();
    let mut small_batches = 0;
    let mut small = Vec::with_capacity(LATE);
    let mut latencies = Vec::with_capacity(BATCHES);
    let mut plain_sqlite = PlainSqlite::open();
    let mut plain = Vec::with_capacity(BATCHES);
    for b in 0..BATCHES {
        let t = Instant::now();
        store.append(batch(b)).unwrap();
        latencies.push(t.elapsed());
        plain.push(plain_sqlite.insert(b));
        if b >= BATCHES - LATE {
            if small_batches == SMALL {
                drop(small_store);
                small_fx = Fixture::new();
                small_store = small_fx.open();
                small_batches = 0;
            }
            let t = Instant::now();
            small_store.append(batch(small_batches)).unwrap();
            small.push(t.elapsed());
            small_batches += 1;
            assert!(small_store.head().unwrap().get() < 2_000);
        }
    }
    drop(small_store);
    let elapsed: Duration = latencies.iter().sum();
    let eps = EVENTS as f64 / elapsed.as_secs_f64();
    let (growth_ok, small_median, late_median) =
        append_growth_ok(&latencies[BATCHES - LATE..], &small);
    let (cost_ok, append_median, plain_median) = append_cost_ok(&latencies, &plain);
    let (tail_ok, append_p95, append_second) = append_tail_ok(&latencies);
    let append_max = latencies.iter().max().copied().unwrap_or_default();
    let plain_p95 = p95(plain.clone());
    let plain_max = plain.iter().max().copied().unwrap_or_default();
    println!(
        "perf: burst {EVENTS} events in {elapsed:?} ({eps:.0} ev/s), append median \
         {append_median:?}, p95 {append_p95:?}, second longest {append_second:?}, max \
         {append_max:?}; plain SQLite median {plain_median:?}, p95 {plain_p95:?}, max \
         {plain_max:?}; last {LATE} batches median {late_median:?}, small store median \
         {small_median:?}"
    );
    assert!(
        cost_ok,
        "every append costs more: median {append_median:?} against plain SQLite median \
         {plain_median:?} for the same batch (limit {COST_FACTOR}x + 5 ms)"
    );
    assert!(
        growth_ok,
        "append latency grows with the store: last {LATE} batches median {late_median:?} \
         against small store median {small_median:?}"
    );
    assert!(
        tail_ok,
        "append stall storm: p95 {append_p95:?}, second longest {append_second:?}"
    );

    let tel = store.telemetry().unwrap();
    assert_eq!(tel.event_count, EVENTS as u64);
    assert_eq!(tel.head, Seq::new(EVENTS as u64).unwrap());
    assert_eq!(tel.appends.events_total, EVENTS as u64);
    assert_eq!(tel.appends.appends_total, BATCHES as u64);
    assert!(tel.appends.recent_events_per_sec > 0.0);
    assert!(tel.wal_bytes > 0 && tel.db_bytes > 0);

    // 2. DCB replay: a full rebuild matches incremental ingestion, within budget.
    let live = store.projection_digest().unwrap();
    let t = Instant::now();
    let (_, rebuilt) = store.state_at(tel.head).unwrap();
    let replay = t.elapsed();
    let replay_eps = EVENTS as f64 / replay.as_secs_f64();
    println!("perf: replay {EVENTS} events in {replay:?} ({replay_eps:.0} ev/s)");
    assert_eq!(
        live, rebuilt,
        "replay integrity: rebuilt projections differ from live state"
    );
    assert!(
        replay < Duration::from_secs(60),
        "replay regressed: {replay:?}"
    );

    // 3. Bounded query latency (tag-filtered keyset pages and cursor sync).
    let mut q = Vec::new();
    for i in 0..200u64 {
        let mut query = EventQuery::after(Seq::new((i * 97) % EVENTS as u64).unwrap());
        query.filter = EventFilter::tagged("workflowId", &format!("wf-{}", i % 16)).unwrap();
        let t = Instant::now();
        let page = store.read_page(&query).unwrap();
        q.push(t.elapsed());
        assert!(page.events.len() <= 128);
    }
    let t = Instant::now();
    store
        .sync(&EventFilter::all(), Seq::new(EVENTS as u64 - 50).unwrap())
        .unwrap();
    q.push(t.elapsed());
    let query_p95 = p95(q);
    println!("perf: query p95 {query_p95:?}");
    assert!(
        query_p95 < Duration::from_millis(250),
        "query p95 regressed: {query_p95:?}"
    );

    // 4. Self-healing checkpoint: TRUNCATE empties the WAL without losing data.
    let passive = store.checkpoint(CheckpointMode::Passive).unwrap();
    assert!(passive.log_frames >= passive.checkpointed_frames);
    let truncated = store.checkpoint(CheckpointMode::Truncate).unwrap();
    assert!(!truncated.busy, "no reader should block an idle truncate");
    assert_eq!(truncated.wal_bytes_after, 0);
    assert_eq!(
        store.telemetry().unwrap().last_checkpoint.unwrap().mode,
        CheckpointMode::Truncate
    );
    assert!(store.quick_check().unwrap());
    assert_eq!(store.projection_digest().unwrap(), live);
    drop(store);
    let reopened = fx.open();
    assert_eq!(reopened.head().unwrap(), Seq::new(EVENTS as u64).unwrap());
}
