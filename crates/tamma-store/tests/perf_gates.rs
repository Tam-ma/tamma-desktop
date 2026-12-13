//! D2-6 performance gates: sustained burst append throughput, DCB replay integrity and speed,
//! bounded query latency, and WAL checkpoint self-healing. Thresholds are deliberately
//! generous so unoptimized CI builds on shared runners stay deterministic; the measured
//! values are printed for release evidence. Append latency is judged by growth against the
//! same run's early batches, not a wall-clock limit: a slow runner slows both alike.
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

/// Batches at the start of the burst (a store of under 2,000 events) that set the baseline,
/// and at the end (15,000 to 20,000 events) that are checked against it. A cost linear in
/// the store size is about fifteen times the baseline by the end.
const EARLY: usize = 20;
const LATE: usize = 50;

/// Whether appends to a large store stay within a constant factor of appends to a small one,
/// comparing the typical (median) batch at each end of the same burst. An append whose cost
/// grows with the store (a scan, a lost index) slows every late batch and fails; a uniformly
/// slow runner slows both ends alike, and a few fsync stalls do not move a median.
fn append_growth_ok(latencies: &[Duration]) -> (bool, Duration, Duration) {
    let early = percentile(latencies[..EARLY].to_vec(), 50);
    let late = percentile(latencies[latencies.len() - LATE..].to_vec(), 50);
    (late < early * 4 + Duration::from_millis(25), early, late)
}

#[test]
fn burst_append_replay_query_and_checkpoint_gates() {
    let fx = Fixture::new();
    let store = fx.open();

    // 1. Sustained burst append throughput.
    let started = Instant::now();
    let mut latencies = Vec::with_capacity(BATCHES);
    for b in 0..BATCHES {
        let t = Instant::now();
        store.append(batch(b)).unwrap();
        latencies.push(t.elapsed());
    }
    let elapsed = started.elapsed();
    let eps = EVENTS as f64 / elapsed.as_secs_f64();
    let (growth_ok, early, late) = append_growth_ok(&latencies);
    let append_p95 = p95(latencies);
    println!(
        "perf: burst {EVENTS} events in {elapsed:?} ({eps:.0} ev/s), append p95 {append_p95:?}, \
         first {EARLY} batches median {early:?}, last {LATE} batches median {late:?}"
    );
    assert!(
        eps >= 1_000.0,
        "burst append throughput regressed: {eps:.0} ev/s"
    );
    assert!(
        growth_ok,
        "append latency grows with the store: last {LATE} batches median {late:?} \
         against first {EARLY} batches median {early:?}"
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
