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
//! - no stall storm: append p95 under 1.5 s and at most one batch of 3 s or more, each append
//!   counted without the host's stall inside it (below);
//! - stalls that recur: all appends but the longest within [`TOTAL_FACTOR`] times +
//!   [`TOTAL_SLACK`] of all plain inserts but the longest, so they add up and fail however short
//!   each one is (the appends' whole times, the host's stalls included);
//! - not too many appends with the host's stall taken off: at most [`MAX_EXCUSED`] in a burst.
//!
//! No checkpoint in the timed burst: with `synchronous = NORMAL` an append flushes nothing to disk,
//! except when its commit takes the WAL past [`AUTOCHECKPOINT_FRAMES`] pages. SQLite then runs a
//! checkpoint before the append returns: it flushes about 4 MB of WAL, writes the pages back to
//! the database and flushes that. In this burst that is 14 of the 200 appends, more than the p95
//! leaves out, and how long they take depends on how fast the disk flushes. On a Windows runner with
//! a slow disk two took 16.4 s and 11.2 s (job 159663189618), or 8.2 s and 5.3 s (job
//! 159700057682), while the canary, whose one-row commits never reach a checkpoint, saw gaps of 0.8
//! to 1.7 s. So a reader ([`CheckpointHold`]) keeps checkpoints out of the burst, and
//! `an_append_does_a_bounded_amount_of_disk_work` holds what the store writes and how often it
//! checkpoints to counts, with no clock: one commit per append, a bounded number of pages, and no
//! checkpoint before the WAL has [`AUTOCHECKPOINT_FRAMES`] pages.
//!
//! **No gate times a checkpoint.** In production it still runs inside the append, about 1 append of
//! this size in 14, and makes that append wait for the disk. Moving it off the append path is issue
//! #1207.
//!
//! The host's stall: a canary, plain SQLite committing on its own thread, runs through the burst.
//! It writes as an append does: to the WAL, with no flush and no checkpoint. When it finished
//! nothing for [`HOST_GAP_FLOOR`] or more inside an append of [`STALL`] or more, the disk or the
//! machine stopped, not the store: the storm checks count that append as its time less that gap,
//! never less than the median append. The plain inserts timed beside the appends can't show it:
//! they cover about a twentieth of the burst, so a host stall almost always lands on an append. A
//! store stall the canary does not share (a lock, CPU work, a slow projection, or a scanner holding
//! only the store's own files) leaves it finishing, and counts in full.
//!
//! Not enforced: a few stalls shorter than that, and a single long one. One stall of any length
//! cannot be told apart from the runner and passes. One flush to disk per append, outside SQLite,
//! isn't caught either: it costs a few milliseconds, less than the cost check notices, and is not
//! in the WAL's counts (one per event is caught, and so is `synchronous = FULL`). Throughput is printed but not held to a floor:
//! one runner stall decides it.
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

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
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

/// An append this long or longer may have the host's stall taken off. Under the p95 limit
/// (1.5 s), so every append the storm checks could count is looked at. Shorter appends are left
/// whole: one of 10 ms usually has no canary insert inside it at all.
const STALL: Duration = Duration::from_secs(1);
/// How long the canary waits between its inserts. Short enough that a host stall of a second
/// shows as a gap many times its usual one, and long enough not to load the disk it watches.
const CANARY_PAUSE: Duration = Duration::from_millis(50);
/// A canary gap this long or longer is the host's. Shorter ones are the canary's own rhythm, its
/// pause and insert: up to 315 ms in ten Windows runs of a canary that also flushed (scratch run
/// 50706802578). Taking those off too would forgive every store stall about 300 ms of its time.
const HOST_GAP_FLOOR: Duration = Duration::from_millis(500);
/// The share of the batches, in percent, that may have the host's stall taken off in one burst.
const MAX_EXCUSED_PERCENT: usize = 5;
/// At most this many appends may have the host's stall taken off in one burst. More fails: a
/// store that blocks the whole disk again and again would otherwise hide behind the canary.
const MAX_EXCUSED: usize = BATCHES * MAX_EXCUSED_PERCENT / 100;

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
        // No checkpoint, like the store's burst.
        conn.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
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

/// Plain SQLite with the store writer's journal and sync settings, on its own thread in its own
/// folder, inserting a row every [`CANARY_PAUSE`] through the whole burst: when the host stalls (the
/// disk or the machine stops), it stops too. Like the burst's appends it never flushes: a canary
/// that did would excuse a store stall for a slow flush no append was waiting on.
struct Canary {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<Vec<Instant>>>,
}

impl Canary {
    /// Starts the canary, and returns once it has finished its first insert.
    fn start() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let (ready, started) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let dir = tempfile::tempdir().unwrap();
            let conn = rusqlite::Connection::open(dir.path().join("canary.db")).unwrap();
            let mode: String = conn
                .query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))
                .unwrap();
            assert!(mode.eq_ignore_ascii_case("wal"), "{mode}");
            conn.pragma_update(None, "synchronous", "NORMAL").unwrap();
            conn.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
            conn.execute_batch("CREATE TABLE beats (n INTEGER NOT NULL)")
                .unwrap();
            let mut beats = Vec::new();
            while !flag.load(Ordering::Relaxed) {
                let n = i64::try_from(beats.len()).unwrap();
                conn.execute("INSERT INTO beats (n) VALUES (?1)", [n])
                    .unwrap();
                beats.push(Instant::now());
                if beats.len() == 1 {
                    ready.send(()).unwrap();
                }
                std::thread::sleep(CANARY_PAUSE);
            }
            beats
        });
        started
            .recv()
            .expect("the canary finishes its first insert");
        Self {
            stop,
            thread: Some(thread),
        }
    }

    /// Stops the canary, and returns when each of its inserts finished.
    fn finish(mut self) -> Vec<Instant> {
        self.stop.store(true, Ordering::Relaxed);
        let thread = self.thread.take().expect("finished once");
        thread.join().unwrap()
    }
}

/// A test that fails before [`Canary::finish`] still stops the canary.
impl Drop for Canary {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// An append's time without the host's stall inside it: less the canary's gap when the append
/// is a [`STALL`] and the gap is the host's ([`HOST_GAP_FLOOR`] or more), never less than the
/// median append. `None` when nothing is taken off.
fn without_host(append: Duration, gap: Duration, median: Duration) -> Option<Duration> {
    if append >= STALL && gap >= HOST_GAP_FLOOR {
        Some(append.saturating_sub(gap).max(median))
    } else {
        None
    }
}

/// The longest time inside `from..to` in which the canary finished no insert.
fn host_gap(beats: &[Instant], from: Instant, to: Instant) -> Duration {
    let mut last = from;
    let mut longest = Duration::ZERO;
    for &beat in beats.iter().filter(|&&b| b > from && b < to) {
        longest = longest.max(beat - last);
        last = beat;
    }
    longest.max(to - last)
}

/// Batches at the end of the burst (15,000 to 20,000 events in the store) whose median is
/// checked against appends to a small store timed alongside them.
const LATE: usize = 50;
/// A small store is replaced after this many batches, so it never holds 2,000 events.
const SMALL: usize = 19;
const _: () = assert!(SMALL * BATCH < 2_000, "the small store must stay small");

/// One burst's times: each append, the plain insert of the same batch timed next to it, the
/// appends to a small store timed during the last [`LATE`] batches, and for each append the
/// canary's longest gap inside it ([`host_gap`]).
struct Burst<'a> {
    appends: &'a [Duration],
    plain: &'a [Duration],
    small: &'a [Duration],
    host_gap: &'a [Duration],
}

/// What a burst measured, and which gates it failed.
#[derive(Debug)]
struct Verdict {
    append_median: Duration,
    plain_median: Duration,
    late_median: Duration,
    small_median: Duration,
    /// The p95 and second longest append, each counted without the host's stall inside it.
    append_p95: Duration,
    append_second: Duration,
    append_rest: Duration,
    plain_rest: Duration,
    /// Appends that had the host's stall taken off.
    excused: usize,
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
/// - stalls: see the module comment for why a few shorter stalls, and a single long one, pass,
///   and how the host's stall is taken off;
/// - stalls that recur, on whole times;
/// - the host's stalls taken off: at most [`MAX_EXCUSED`].
fn verdict(b: &Burst<'_>) -> Verdict {
    let ms = Duration::from_millis;
    let append_median = percentile(b.appends.to_vec(), 50);
    let plain_median = percentile(b.plain.to_vec(), 50);
    let late_median = percentile(b.appends[b.appends.len() - LATE..].to_vec(), 50);
    let small_median = percentile(b.small.to_vec(), 50);
    assert_eq!(b.appends.len(), b.host_gap.len(), "a host gap per append");
    assert_eq!(b.appends.len(), b.plain.len(), "a plain insert per append");
    let own = b
        .appends
        .iter()
        .zip(b.host_gap)
        .map(|(&a, &gap)| without_host(a, gap, append_median))
        .collect::<Vec<_>>();
    let excused = own.iter().flatten().count();
    let storm = own
        .iter()
        .zip(b.appends)
        .map(|(own, &a)| own.unwrap_or(a))
        .collect::<Vec<_>>();
    let append_p95 = p95(storm.clone());
    let mut longest = storm;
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
            "append stall storm: p95 {append_p95:?}, second longest {append_second:?}, \
             without the host's stalls ({excused} appends had one taken off)"
        ));
    }
    if append_rest > plain_rest * TOTAL_FACTOR + TOTAL_SLACK {
        failed.push(format!(
            "appends stall again and again: {append_rest:?} in all but the longest, against \
             {plain_rest:?} for the plain inserts (limit {TOTAL_FACTOR}x + {TOTAL_SLACK:?})"
        ));
    }
    if excused > MAX_EXCUSED {
        failed.push(format!(
            "host stalled through most of the burst: {excused} appends had the host's stall \
             taken off; at most {MAX_EXCUSED} ({MAX_EXCUSED_PERCENT}% of {BATCHES} batches) may"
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
        excused,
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
            host_gap: &vec![Duration::ZERO; appends.len()],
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

/// The host's stall taken off, on made-up times: an append counts its time less the canary's
/// gap inside it when that gap is the host's, so a stall it shared only in part still counts the
/// rest; one it did not share counts in full; and more than [`MAX_EXCUSED`] appends with the
/// host's stall taken off fail the burst.
#[test]
fn the_hosts_stall_is_taken_off_an_append_up_to_a_bound() {
    let ms = Duration::from_millis;
    let us = Duration::from_micros;
    let small = vec![ms(5); LATE];
    let run = |plain: Duration, stalls: &[(usize, Duration, Duration)]| {
        let mut appends = vec![ms(5); BATCHES];
        let mut gaps = vec![Duration::ZERO; BATCHES];
        for &(i, t, gap) in stalls {
            appends[i] = t;
            gaps[i] = gap;
        }
        verdict(&Burst {
            appends: &appends,
            plain: &vec![plain; BATCHES],
            small: &small,
            host_gap: &gaps,
        })
    };
    // The two failed Windows jobs' shape, the host stalled through nearly all of each: passes.
    let host = run(
        ms(1),
        &[(100, ms(11_000), ms(10_900)), (150, ms(4_400), ms(4_300))],
    );
    assert!(host.failed.is_empty(), "{:?}", host.failed);
    assert_eq!(host.excused, 2);
    // The same without the canary stalling: a storm, nothing taken off.
    let alone = run(
        ms(1),
        &[(100, ms(11_000), ms(100)), (150, ms(4_400), ms(100))],
    );
    assert_eq!(alone.failed.len(), 1, "{:?}", alone.failed);
    assert!(alone.failed[0].contains("storm"), "{:?}", alone.failed);
    assert!(
        alone.failed[0].contains("(0 appends had one taken off)"),
        "{:?}",
        alone.failed
    );
    // Shared in part: 14 s with 7 s of host, 8 s with 4 s, leaves 7 s and 4 s of the store's
    // own; the second longest is over 3 s and fails.
    let part = run(
        ms(1),
        &[(100, ms(14_000), ms(7_000)), (150, ms(8_000), ms(4_000))],
    );
    assert!(part.failed[0].contains("storm"), "{:?}", part.failed);
    assert_eq!(part.append_second, ms(4_000));
    assert_eq!(part.excused, 2);
    // A gap under HOST_GAP_FLOOR is the canary's own rhythm: nothing is taken off.
    let rhythm = run(
        ms(1),
        &[
            (100, ms(11_000), HOST_GAP_FLOOR - us(1)),
            (150, ms(4_400), HOST_GAP_FLOOR - us(1)),
        ],
    );
    assert!(rhythm.failed[0].contains("storm"), "{:?}", rhythm.failed);
    assert_eq!(rhythm.excused, 0);
    // At most MAX_EXCUSED: ten stalls of a second the host shared pass, eleven fail, with the
    // count and the bound (plain inserts of 3 ms, so the total stays within its limit).
    let every = |n: usize| (0..n).map(|i| (i * 18, STALL, STALL)).collect::<Vec<_>>();
    let ten = run(ms(3), &every(MAX_EXCUSED));
    assert!(ten.failed.is_empty(), "{:?}", ten.failed);
    assert_eq!(ten.excused, MAX_EXCUSED);
    let eleven = run(ms(3), &every(MAX_EXCUSED + 1));
    assert_eq!(
        eleven.failed,
        [format!(
            "host stalled through most of the burst: {} appends had the host's stall taken off; \
             at most {MAX_EXCUSED} ({MAX_EXCUSED_PERCENT}% of {BATCHES} batches) may",
            MAX_EXCUSED + 1
        )]
    );
}

/// What is taken off one append: the host's gap, only from a stall, only a gap of
/// [`HOST_GAP_FLOOR`] or more, and never below the median.
#[test]
fn an_append_without_the_hosts_stall() {
    let ms = Duration::from_millis;
    let us = Duration::from_micros;
    let median = ms(8);
    assert_eq!(without_host(ms(14_000), ms(7_000), median), Some(ms(7_000)));
    assert_eq!(without_host(ms(14_000), ms(14_000), median), Some(median));
    assert_eq!(
        without_host(STALL, HOST_GAP_FLOOR, median),
        Some(STALL - HOST_GAP_FLOOR)
    );
    assert_eq!(without_host(STALL - us(1), STALL, median), None);
    assert_eq!(
        without_host(ms(14_000), HOST_GAP_FLOOR - us(1), median),
        None
    );
}

/// The canary inserts from start to finish, about every [`CANARY_PAUSE`], and its thread ends.
#[test]
fn the_canary_beats_until_it_is_finished() {
    let canary = Canary::start();
    std::thread::sleep(CANARY_PAUSE * 6);
    let beats = canary.finish();
    assert!(beats.len() >= 2, "{} beats", beats.len());
    assert!(beats.windows(2).all(|w| w[1] - w[0] >= CANARY_PAUSE));
}

/// The canary's gap inside an append: the longest time with no finished insert, from the
/// append's start to its end, the inserts outside it ignored.
#[test]
fn the_host_gap_is_the_longest_time_without_a_finished_insert() {
    let ms = Duration::from_millis;
    let t0 = Instant::now();
    let at = |n: u64| t0 + ms(n);
    let beats = [at(0), at(10), at(20), at(900), at(910), at(2_000)];
    assert_eq!(host_gap(&beats, at(5), at(25)), ms(10));
    assert_eq!(host_gap(&beats, at(15), at(950)), ms(880));
    assert_eq!(host_gap(&beats, at(915), at(1_915)), ms(1_000));
    assert_eq!(host_gap(&[], at(0), at(300)), ms(300));
}

/// WAL pages at which SQLite checkpoints before a commit returns (its default, which the store
/// keeps).
const AUTOCHECKPOINT_FRAMES: u64 = 1_000;

/// Keeps checkpoints out of a store's appends while it lives: a reader whose snapshot is older than
/// every append, so SQLite's automatic checkpoint finds nothing it may write back and returns
/// without writing or flushing.
struct CheckpointHold {
    _reader: rusqlite::Connection,
    db: std::path::PathBuf,
    db_bytes: u64,
}

impl CheckpointHold {
    fn new(store: &tamma_store::Store) -> Self {
        // An empty WAL first, so the reader's snapshot is the database file alone.
        assert!(!store.checkpoint(CheckpointMode::Truncate).unwrap().busy);
        let db = store.db_path().to_owned();
        let reader = rusqlite::Connection::open(&db).unwrap();
        reader.execute_batch("BEGIN").unwrap();
        reader
            .query_row("SELECT count(*) FROM sqlite_master", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap();
        let db_bytes = std::fs::metadata(&db).unwrap().len();
        Self {
            _reader: reader,
            db,
            db_bytes,
        }
    }

    /// Ends the hold, and fails if a checkpoint wrote to the database during it. Appends of new
    /// rows only reach the database file in a checkpoint, and make it longer.
    fn release(self) {
        assert_eq!(
            std::fs::metadata(&self.db).unwrap().len(),
            self.db_bytes,
            "a checkpoint ran inside the timed appends, so they were timed waiting for the disk"
        );
    }
}

/// How much a store's WAL holds, read from the file (<https://www.sqlite.org/fileformat2.html#walformat>).
/// Only the WAL is opened: closing any handle on the database or its `-shm` file would drop this
/// process's locks on it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Wal {
    /// Counts up each time a commit starts the WAL over, which it can only do after a checkpoint.
    generation: u32,
    /// Pages written since the WAL last started over.
    frames: u64,
    /// Transactions committed since the WAL last started over.
    commits: u64,
}

impl Wal {
    /// `None` when a checkpoint emptied the WAL.
    fn read(path: &std::path::Path) -> Option<Self> {
        let bytes = std::fs::read(path).unwrap();
        let word = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
        if bytes.len() < 32 {
            return None;
        }
        let page = word(8) as usize;
        let mut wal = Wal {
            generation: word(12),
            ..Wal::default()
        };
        // Frames after the last one of this generation carry an older generation's salt.
        let mut at = 32;
        while at + 24 + page <= bytes.len() && bytes[at + 8..at + 16] == bytes[16..24] {
            wal.frames += 1;
            // The frame that ends a transaction holds the database's size.
            wal.commits += u64::from(word(at + 4) != 0);
            at += 24 + page;
        }
        Some(wal)
    }
}

/// Batches in the disk work check: enough for the WAL to pass [`AUTOCHECKPOINT_FRAMES`] several
/// times.
const WORK_BATCHES: usize = 60;
/// The most pages an append of [`BATCH`] events may write on average: about twice what one writes,
/// 65 in this check's [`WORK_BATCHES`] appends and 75 over the burst's [`BATCHES`], as the indexes
/// grow.
const MAX_FRAMES_PER_APPEND: u64 = 150;

/// What an append makes the disk do, in counts read from the WAL after each append, so a slow disk
/// changes nothing: the timed burst below leaves checkpoints out, and this holds them.
#[test]
fn an_append_does_a_bounded_amount_of_disk_work() {
    let fx = Fixture::new();
    let store = fx.open();
    assert_eq!(
        store.pragmas().unwrap().synchronous,
        1,
        "synchronous = NORMAL: a commit does not flush the WAL"
    );
    assert!(!store.checkpoint(CheckpointMode::Truncate).unwrap().busy);
    let wal_path = fx.db().with_extension("db-wal");
    let mut last: Option<Wal> = None;
    let mut frames = 0;
    let mut checkpoints = 0;
    for b in 0..WORK_BATCHES {
        store.append(batch(b)).unwrap();
        let wal = Wal::read(&wal_path)
            .unwrap_or_else(|| panic!("append {b} emptied the WAL with a checkpoint"));
        let before = match last {
            Some(l) if l.generation == wal.generation => l,
            Some(l) => {
                checkpoints += 1;
                assert_eq!(wal.generation, l.generation + 1, "append {b}");
                assert!(
                    l.frames >= AUTOCHECKPOINT_FRAMES,
                    "checkpoint on the append path: the WAL was checkpointed at {} pages, before \
                     SQLite's own {AUTOCHECKPOINT_FRAMES} (append {b}, checkpoint {checkpoints})",
                    l.frames
                );
                assert!(
                    l.frames < AUTOCHECKPOINT_FRAMES + MAX_FRAMES_PER_APPEND,
                    "the WAL reached {} pages before a checkpoint (append {b}): one is due in the \
                     append that passes {AUTOCHECKPOINT_FRAMES}",
                    l.frames
                );
                Wal::default()
            }
            None => Wal::default(),
        };
        assert_eq!(
            wal.commits - before.commits,
            1,
            "append {b} of {BATCH} events must be one transaction"
        );
        frames += wal.frames - before.frames;
        last = Some(wal);
    }
    println!(
        "perf: {WORK_BATCHES} appends of {BATCH} events wrote {frames} WAL pages in \
         {WORK_BATCHES} commits, with {checkpoints} checkpoints"
    );
    assert!(checkpoints >= 1, "the check never saw a checkpoint");
    let limit = MAX_FRAMES_PER_APPEND * WORK_BATCHES as u64;
    assert!(
        frames <= limit,
        "an append writes too much: {frames} WAL pages in {WORK_BATCHES} appends (limit {limit})"
    );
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
    let mut spans = Vec::with_capacity(BATCHES);
    let hold = CheckpointHold::new(&store);
    let canary = Canary::start();
    for b in 0..BATCHES {
        // Each side goes first every other batch, so neither alone runs into what the other
        // left running.
        let first = (b % 2 == 1).then(|| plain_sqlite.insert(b));
        let t = Instant::now();
        store.append(batch(b)).unwrap();
        latencies.push(t.elapsed());
        spans.push((t, Instant::now()));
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
    let beats = canary.finish();
    hold.release();
    let host_gaps = spans
        .iter()
        .map(|&(from, to)| host_gap(&beats, from, to))
        .collect::<Vec<_>>();
    let canary_longest = beats
        .windows(2)
        .map(|w| w[1] - w[0])
        .max()
        .unwrap_or_default();
    let elapsed: Duration = latencies.iter().sum();
    let eps = EVENTS as f64 / elapsed.as_secs_f64();
    let v = verdict(&Burst {
        appends: &latencies,
        plain: &plain,
        small: &small,
        host_gap: &host_gaps,
    });
    let append_max = latencies.iter().max().copied().expect("200 batches");
    // Who stalled: the canary's gap inside each of the two longest appends, and its share.
    let mut by_length = (0..BATCHES).collect::<Vec<_>>();
    by_length.sort_unstable_by(|&x, &y| latencies[y].cmp(&latencies[x]));
    let inside = |i: usize| {
        let share = host_gaps[i].as_secs_f64() / latencies[i].as_secs_f64() * 100.0;
        format!(
            "{:?} with a canary gap of {:?} ({share:.0}%)",
            latencies[i], host_gaps[i]
        )
    };
    let host_note = format!(
        "longest append {}, second {}; canary {} inserts, longest gap {canary_longest:?}, {} \
         appends had the host's stall taken off",
        inside(by_length[0]),
        inside(by_length[1]),
        beats.len(),
        v.excused,
    );
    let plain_p95 = p95(plain.clone());
    let plain_max = plain.iter().max().copied().expect("200 batches");
    println!(
        "perf: burst {EVENTS} events in {elapsed:?} ({eps:.0} ev/s), append median {:?}, p95 \
         {:?}, second longest {:?}, max {append_max:?}, all but the longest {:?}; plain SQLite \
         median {:?}, p95 {plain_p95:?}, max {plain_max:?}, all but the longest {:?}; last \
         {LATE} batches median {:?}, small store median {:?}; the storm checks' p95 and second \
         longest are without the host's stalls; {host_note}",
        v.append_median,
        v.append_p95,
        v.append_second,
        v.append_rest,
        v.plain_median,
        v.plain_rest,
        v.late_median,
        v.small_median,
    );
    assert!(v.failed.is_empty(), "{} ({host_note})", v.failed.join("; "));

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
