//! How long Layer 1 takes on the 69 asks of benchmark run v0.1.54 `gridcalc-sort`: splitting
//! each line into its parts and looking each up in the action catalogue, in process with no
//! model. A binary of its own, so that no other test runs beside it while it is timed.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/gridcalc_v0154.rs"]
mod gridcalc;
use gridcalc::{all_69, layout};

/// Layer 1: splitting each of the 69 lines into its parts and looking each up in the action
/// catalogue runs in process with no model. The owner's bar is a 95th percentile within 10 ms,
/// cold and warm, timed in a release build (`cargo test --release -p tamma-decide --test
/// gridcalc_v0154_latency -- --nocapture`); a debug build only reports the numbers.
///
/// Each line is one decision, as an approval classifies it: a fresh context and its own view
/// of the disk ([`tamma_core::paths::DiskScope`]). Cold is each line's first classification in
/// this process (after one unrelated line has loaded the catalogue and the map, which a
/// process does once); warm is three more of each. On an M-series Mac (release) both come to
/// p50 ~2 ms and p95 ~7 ms; the three slowest lines (asks 22, 42 and 58, a loop over 30 to 45
/// strings, each read as a path) ~12-15 ms.
#[test]
fn all_69_asks_classify_within_10_ms_at_p95() {
    let l = layout();
    let lines: Vec<String> = all_69().into_iter().map(|(_, a)| l.line(a)).collect();
    let decide = |line: &str| {
        let ctx = l.live_ctx(line);
        let t = std::time::Instant::now();
        {
            let _disk = tamma_core::paths::DiskScope::open();
            l.classify_in(&ctx, line);
        }
        t.elapsed()
    };
    // The catalogue and the map load once per process, on the first classification.
    decide("true");
    let cold: Vec<_> = lines.iter().map(|x| decide(x)).collect();
    let warm: Vec<_> = (0..3)
        .flat_map(|_| lines.iter().map(|x| decide(x)).collect::<Vec<_>>())
        .collect();
    let report = |name: &str, mut times: Vec<std::time::Duration>| {
        times.sort();
        let p95 = times[times.len() * 95 / 100];
        let p50 = times[times.len() / 2];
        eprintln!(
            "gridcalc v0.1.54 layer 1 {name}: p50 {p50:?}, p95 {p95:?}, max {:?} ({} classifications)",
            times[times.len() - 1],
            times.len()
        );
        p95
    };
    let cold_p95 = report("cold", cold);
    let warm_p95 = report("warm", warm);
    if !cfg!(debug_assertions) {
        let bar = std::time::Duration::from_millis(10);
        assert!(cold_p95 <= bar, "cold p95 {cold_p95:?}");
        assert!(warm_p95 <= bar, "warm p95 {warm_p95:?}");
    }
}
