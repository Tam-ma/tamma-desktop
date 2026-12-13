//! D2-6 performance gates. Enforced, in order:
//! - burst append throughput of at least 1,000 events/s (catches a constant per-append cost of
//!   about 100 ms per batch of 100);
//! - append latency that does not grow with the store: the median of the last 50 batches
//!   (15,000 to 20,000 events) within 3x + 5 ms of the median of appends to a small store
//!   (under 2,000 events) timed in the same window, so a load burst slows both alike;
//! - no stall storm: append p95 under 1.5 s and no single batch over 3 s.
//!
//! Not enforced: stalls shorter than that. Shared CI runners stall a few percent of appends
//! for about half a second even when this test runs alone (Windows job 150918627984: 2,009
//! events/s, append p95 528 ms), so a 600 ms stall on every tenth append cannot be told apart
//! from the runner and passes.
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

/// Whether the burst had no stall storm: see the module comment for why shorter stalls pass.
fn append_tail_ok(latencies: &[Duration]) -> (bool, Duration, Duration) {
    let p95 = p95(latencies.to_vec());
    let max = latencies
        .iter()
        .copied()
        .fold(Duration::ZERO, Duration::max);
    (
        p95 < Duration::from_millis(1_500) && max < Duration::from_secs(3),
        p95,
        max,
    )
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
    for b in 0..BATCHES {
        let t = Instant::now();
        store.append(batch(b)).unwrap();
        latencies.push(t.elapsed());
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
    let (tail_ok, append_p95, append_max) = append_tail_ok(&latencies);
    println!(
        "perf: burst {EVENTS} events in {elapsed:?} ({eps:.0} ev/s), append p95 {append_p95:?}, \
         max {append_max:?}, last {LATE} batches median {late_median:?}, small store median \
         {small_median:?}"
    );
    assert!(
        eps >= 1_000.0,
        "burst append throughput regressed: {eps:.0} ev/s"
    );
    assert!(
        growth_ok,
        "append latency grows with the store: last {LATE} batches median {late_median:?} \
         against small store median {small_median:?}"
    );
    assert!(
        tail_ok,
        "append stall storm: p95 {append_p95:?}, max {append_max:?}"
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
