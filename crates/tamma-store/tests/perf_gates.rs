//! D2-6 performance gates. Each append time is held to work of the same kind timed on the
//! same machine in the same window, not to a clock: a slow or busy runner slows both sides.
//! Enforced, in order:
//! - no constant cost per append: the median append of a batch of 100 within
//!   [`COST_FACTOR`] times + 5 ms of the median plain SQLite insert of the same 100 events,
//!   with the store writer's journal and sync settings (WAL, `synchronous = NORMAL`), each
//!   insert timed next to an append (catches an added cost of about 13 ms per batch on Windows
//!   and Linux runners, 11 ms on macOS);
//! - append latency that does not grow with the store: the median of the last 50 batches
//!   (15,000 to 20,000 events) within 3x + 5 ms of the median of appends to a small store
//!   (under 2,000 events) timed in the same window, so a load burst slows both alike;
//! - no stall storm: append p95 under 1.5 s, at most one batch of 3 s or more, and all appends
//!   but the longest within [`TOTAL_FACTOR`] times + [`TOTAL_SLACK`] of all plain inserts but the
//!   longest, so stalls that recur add up and fail however short each one is.
//!
//! Not enforced: a few stalls shorter than that, and a single long one. Shared CI runners stall a
//! few percent of appends for about half a second even when this test runs alone (Windows job
//! 150918627984: 2,009 events/s, append p95 528 ms), and once for 10 s (Windows job
//! 156370183936, where the medians were 4.9 ms). One stall of any length cannot be told apart
//! from the runner and passes. A 600 ms stall on every tenth append passes only where the plain
//! inserts add up to about a second, as on Windows runners. Throughput is printed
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

/// How many times the plain inserts' total all appends but the longest may take, plus
/// [`TOTAL_SLACK`]. Measured: 6 to 7 times on Windows runners (whose plain inserts stall too),
/// 8 to 9 on Linux, 10 to 13 on macOS (scratch run 50679883241, ten runs each). Nine stalls of
/// 2.9 s, which pass the p95 and the second-longest checks, add 26 s and fail on all three.
const TOTAL_FACTOR: u32 = 15;
/// What the appends' total may take beyond [`TOTAL_FACTOR`] times the plain inserts'.
const TOTAL_SLACK: Duration = Duration::from_secs(5);

/// Plain SQLite with the store writer's journal and sync settings: what inserting a batch costs
/// on this machine right now, without the store.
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

/// Batches at the end of the burst (15,000 to 20,000 events in the store) whose median is
/// checked against appends to a small store timed alongside them.
const LATE: usize = 50;
/// A small store is replaced after this many batches, so it never holds 2,000 events.
const SMALL: usize = 19;
const _: () = assert!(SMALL * BATCH < 2_000, "the small store must stay small");

/// One burst's times: each append, the plain insert of the same batch timed next to it, and
/// the appends to a small store timed during the last [`LATE`] batches.
struct Burst<'a> {
    appends: &'a [Duration],
    plain: &'a [Duration],
    small: &'a [Duration],
}

/// What a burst measured, and which gates it failed.
#[derive(Debug)]
struct Verdict {
    append_median: Duration,
    plain_median: Duration,
    late_median: Duration,
    small_median: Duration,
    append_p95: Duration,
    append_second: Duration,
    append_rest: Duration,
    plain_rest: Duration,
    failed: Vec<String>,
}

/// The sum of `times` without its longest one.
fn all_but_longest(times: &[Duration]) -> Duration {
    let longest = times.iter().max().copied().expect("a burst has batches");
    times.iter().sum::<Duration>() - longest
}

/// The append gates, in order:
/// - cost: a cost added to every append moves the median however busy the machine is, and
///   stalls do not;
/// - growth: a cost that grows with the store (a scan, a lost index) slows every late batch,
///   while load that comes and goes slows the small store alike;
/// - stalls: see the module comment for why a few shorter stalls, and a single long one, pass.
fn verdict(b: &Burst<'_>) -> Verdict {
    let ms = Duration::from_millis;
    let append_median = percentile(b.appends.to_vec(), 50);
    let plain_median = percentile(b.plain.to_vec(), 50);
    let late_median = percentile(b.appends[b.appends.len() - LATE..].to_vec(), 50);
    let small_median = percentile(b.small.to_vec(), 50);
    let append_p95 = p95(b.appends.to_vec());
    let mut longest = b.appends.to_vec();
    longest.sort_unstable_by(|x, y| y.cmp(x));
    let append_second = longest[1];
    let append_rest = all_but_longest(b.appends);
    let plain_rest = all_but_longest(b.plain);
    let mut failed = Vec::new();
    if append_median >= plain_median * COST_FACTOR + ms(5) {
        failed.push(format!(
            "every append costs more: median {append_median:?} against plain SQLite median \
             {plain_median:?} for the same batch (limit {COST_FACTOR}x + 5 ms)"
        ));
    }
    if late_median >= small_median * 3 + ms(5) {
        failed.push(format!(
            "append latency grows with the store: last {LATE} batches median {late_median:?} \
             against small store median {small_median:?}"
        ));
    }
    if append_p95 >= ms(1_500) || append_second >= ms(3_000) {
        failed.push(format!(
            "append stall storm: p95 {append_p95:?}, second longest {append_second:?}"
        ));
    }
    if append_rest > plain_rest * TOTAL_FACTOR + TOTAL_SLACK {
        failed.push(format!(
            "appends stall again and again: {append_rest:?} in all but the longest, against \
             {plain_rest:?} for the plain inserts (limit {TOTAL_FACTOR}x + {TOTAL_SLACK:?})"
        ));
    }
    Verdict {
        append_median,
        plain_median,
        late_median,
        small_median,
        append_p95,
        append_second,
        append_rest,
        plain_rest,
        failed,
    }
}

/// The gates' own rules, on made-up times: what passes and what fails without a store, with
/// each limit tried just under and at its edge.
#[test]
fn the_gates_hold_work_to_work_and_forgive_one_stall() {
    let ms = Duration::from_millis;
    let us = Duration::from_micros;
    let failed = |appends: &[Duration], plain: &[Duration], small: &[Duration]| {
        verdict(&Burst {
            appends,
            plain,
            small,
        })
        .failed
    };
    let plain = vec![ms(1); BATCHES];
    let small = vec![ms(5); LATE];
    let steady = |t: Duration| vec![t; BATCHES];
    assert_eq!(failed(&steady(ms(5)), &plain, &small), Vec::<String>::new());

    // Cost: the median append must stay under 25x + 5 ms of the plain median (30 ms here).
    let edge = ms(1) * COST_FACTOR + ms(5);
    let cost = |a: Duration| failed(&steady(a), &plain, &vec![a; LATE]);
    assert!(cost(edge - us(1)).is_empty(), "just under the limit");
    assert!(cost(edge)[0].contains("costs more"), "at the limit");
    assert!(
        cost(ms(105))[0].contains("costs more"),
        "100 ms on every append"
    );
    // A slow machine slows both sides alike, and the median ignores stalls in a few appends.
    assert!(failed(&steady(ms(50)), &steady(ms(10)), &vec![ms(50); LATE]).is_empty());
    let mut tenth = steady(ms(5));
    for t in tenth.iter_mut().step_by(10) {
        *t = ms(600);
    }
    let tenth_failed = failed(&tenth, &plain, &small);
    assert!(
        !tenth_failed.iter().any(|f| f.contains("costs more")),
        "{tenth_failed:?}"
    );
    // The arguments are not interchangeable: plain inserts 40 times slower than appends pass,
    // appends 40 times slower than plain inserts fail.
    assert!(failed(&plain, &steady(ms(40)), &vec![ms(1); LATE]).is_empty());
    assert!(!failed(&steady(ms(40)), &plain, &vec![ms(40); LATE]).is_empty());

    // Growth: the last 50 batches' median under 3x + 5 ms of the small store's (20 ms here).
    let late = |t: Duration| {
        let mut a = steady(ms(5));
        for x in &mut a[BATCHES - LATE..] {
            *x = t;
        }
        failed(&a, &plain, &small)
    };
    assert!(late(ms(20) - us(1)).is_empty());
    assert!(late(ms(20))[0].contains("grows with the store"));

    // Stalls: one of any length passes; a second of 3 s or more fails, just under 3 s passes.
    let with = |stalls: &[(usize, Duration)]| {
        let mut a = steady(ms(5));
        for (i, t) in stalls {
            a[*i] = *t;
        }
        failed(&a, &plain, &small)
    };
    assert!(with(&[(100, Duration::from_secs(10))]).is_empty());
    assert!(with(&[(100, Duration::from_secs(10)), (150, ms(3_000) - us(1))]).is_empty());
    assert!(with(&[(100, Duration::from_secs(10)), (150, ms(3_000))])[0].contains("storm"));
    // p95 is the 190th of 200: eleven stalls of 1.5 s fail it, ten do not.
    let at = |n: usize, t: Duration| (0..n).map(|i| (i * 18, t)).collect::<Vec<_>>();
    assert!(with(&at(11, ms(1_500)))[0].contains("storm"));
    assert!(!with(&at(10, ms(1_500))).iter().any(|f| f.contains("storm")));
    // Nine stalls just under 3 s pass p95 and the second-longest check: the total fails them.
    // The total: all but the longest within 15x + 5 s of the plain inserts' (about 14 s with
    // plain inserts of 3 ms), spread evenly so no other gate fires.
    let plain3 = vec![ms(3); BATCHES];
    let others = BATCHES as u32 - 1;
    let total_edge = ms(3) * others * TOTAL_FACTOR + TOTAL_SLACK;
    let spread = |rest: Duration| {
        let mut a = vec![rest / others; BATCHES];
        a[0] += ms(1);
        failed(&a, &plain3, &vec![a[1]; LATE])
    };
    assert!(spread(total_edge).is_empty(), "at the limit");
    assert!(spread(total_edge + ms(1))[0].contains("again and again"));
    let nine = with(&at(9, ms(2_900)));
    assert_eq!(nine.len(), 1, "{nine:?}");
    assert!(nine[0].contains("again and again"), "{nine:?}");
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
        // Each side goes first every other batch, so neither alone runs into what the other
        // left running.
        let first = (b % 2 == 1).then(|| plain_sqlite.insert(b));
        let t = Instant::now();
        store.append(batch(b)).unwrap();
        latencies.push(t.elapsed());
        plain.push(first.unwrap_or_else(|| plain_sqlite.insert(b)));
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
    let v = verdict(&Burst {
        appends: &latencies,
        plain: &plain,
        small: &small,
    });
    let append_max = latencies.iter().max().copied().expect("200 batches");
    let plain_p95 = p95(plain.clone());
    let plain_max = plain.iter().max().copied().expect("200 batches");
    println!(
        "perf: burst {EVENTS} events in {elapsed:?} ({eps:.0} ev/s), append median {:?}, p95 \
         {:?}, second longest {:?}, max {append_max:?}, all but the longest {:?}; plain SQLite \
         median {:?}, p95 {plain_p95:?}, max {plain_max:?}, all but the longest {:?}; last \
         {LATE} batches median {:?}, small store median {:?}",
        v.append_median,
        v.append_p95,
        v.append_second,
        v.append_rest,
        v.plain_median,
        v.plain_rest,
        v.late_median,
        v.small_median,
    );
    assert!(v.failed.is_empty(), "{}", v.failed.join("; "));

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
