//! A check that work grows no faster than its input, independent of how fast the machine is.
//!
//! An absolute bound ("must finish in 500 ms") fails on a loaded CI runner or under coverage
//! instrumentation while catching nothing more than a ratio does. Here `run(n)` and `run(8n)`
//! are timed in alternating samples of about the same length (the small run repeated to match
//! the large one), and the fastest large sample is compared with the fastest small one, per
//! run. Samples are timed by the CPU this thread used, so other processes taking the core do
//! not count; and the fastest of several equal-length samples sheds what is left (cache and
//! scheduler effects). Linear work gives about 8, capped work about 1, and quadratic work up
//! to 64.

use std::time::Duration;

/// The input grows by this factor between the two sizes.
pub const GROWTH: usize = 8;

/// The largest ratio of large to small time per run that still passes: one and a half times
/// linear growth. In 100 clean runs of each test under heavy load the highest ratios were 8.2
/// (r6), 8.0 (r2) and 5.0 (r5): linear work gives about 8, and a fixed cost per call pulls it
/// lower. So this leaves about 1.5x headroom over the worst clean run, and a quadratic term
/// shows only once it outgrows the linear work, which that fixed cost hides at small sizes.
pub const MAX_RATIO: f64 = 12.0;

/// How many samples of each size are timed.
const SAMPLES: usize = 3;
/// Each large sample repeats the large run until it takes at least this long, so that timer
/// resolution and scheduler noise are small next to it.
const MIN_SAMPLE: Duration = Duration::from_millis(50);
const MAX_REPEATS: u32 = 1_000;

/// The CPU time this thread has used. Classification runs on the calling thread.
#[cfg(unix)]
fn thread_time() -> Duration {
    nix::time::clock_gettime(nix::time::ClockId::CLOCK_THREAD_CPUTIME_ID)
        .expect("the thread CPU clock is readable")
        .into()
}

/// Elsewhere, the wall clock: equal-length samples still meet the same load.
#[cfg(not(unix))]
fn thread_time() -> Duration {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed()
}

/// Under nextest, a scaling check must run in the `scaling` test group, which
/// `.config/nextest.toml` runs alone: beside other test processes the Windows wall clock times
/// their load too. Plain `cargo test` sets no `NEXTEST`, and is not checked.
fn assert_runs_alone() {
    if std::env::var_os("NEXTEST").is_none() {
        return;
    }
    let group = std::env::var("NEXTEST_TEST_GROUP").unwrap_or_default();
    assert_eq!(
        group, "scaling",
        "this test binary uses the scaling harness but nextest ran it outside the `scaling` \
         test group: add the binary to that override in .config/nextest.toml"
    );
}

fn timed(repeats: u32, run: &mut dyn FnMut()) -> Duration {
    let t0 = thread_time();
    for _ in 0..repeats {
        run();
    }
    thread_time() - t0
}

/// Runs of `once` that make a sample of at least `MIN_SAMPLE`, at most `MAX_REPEATS`: a run too
/// fast to time (a zero reading included) takes all of them.
fn repeats_for(once: Duration) -> u32 {
    let per = once.as_nanos().max(1);
    let runs = MIN_SAMPLE
        .as_nanos()
        .div_ceil(per)
        .min(u128::from(MAX_REPEATS));
    u32::try_from(runs).expect("capped at MAX_REPEATS")
}

/// Panics if `run(GROWTH * n)` takes more than `MAX_RATIO` times as long as `run(n)`.
pub fn assert_no_blowup(label: &str, n: usize, mut run: impl FnMut(usize)) {
    assert_runs_alone();
    let large = n * GROWTH;
    // One untimed run warms caches and lazy statics; timed runs then size the samples. The small
    // run is timed twice and the faster kept: noise can only make it look slower, which would
    // leave its samples short.
    run(n);
    let small_once = timed(1, &mut || run(n)).min(timed(1, &mut || run(n)));
    let large_once = timed(1, &mut || run(large));
    let large_repeats = repeats_for(large_once);
    // The small run repeats as many times more as it is faster, up to GROWTH, so that a small
    // sample lasts about as long as a large one.
    let catch_up = (large_once.as_secs_f64() / small_once.as_secs_f64().max(f64::MIN_POSITIVE))
        .round()
        .clamp(1.0, GROWTH as f64) as u32;
    let small_repeats = large_repeats * catch_up;

    let mut small = Vec::with_capacity(SAMPLES);
    let mut large_samples = Vec::with_capacity(SAMPLES);
    for _ in 0..SAMPLES {
        small.push(timed(small_repeats, &mut || run(n)));
        large_samples.push(timed(large_repeats, &mut || run(large)));
    }
    let small_t = *small.iter().min().expect("SAMPLES > 0") / small_repeats;
    let large_t = *large_samples.iter().min().expect("SAMPLES > 0") / large_repeats;
    let ratio = large_t.as_secs_f64() / small_t.as_secs_f64().max(f64::MIN_POSITIVE);
    eprintln!(
        "{label}: n={n} took {small_t:?} (x{small_repeats}), n={large} took {large_t:?} \
         (x{large_repeats}), fastest of {SAMPLES}, ratio {ratio:.1}"
    );
    assert!(
        ratio <= MAX_RATIO,
        "{label}: growing the input {GROWTH}x (n={n} -> {large}) made each run {ratio:.1}x \
         slower ({small_t:?} -> {large_t:?}, fastest of {SAMPLES}); linear work would be about \
         {GROWTH}x, so this is superlinear"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sample_is_sized_to_last_the_minimum_and_never_more_than_the_cap() {
        // Slower than a sample: one run is a sample.
        assert_eq!(repeats_for(MIN_SAMPLE), 1);
        assert_eq!(repeats_for(MIN_SAMPLE * 3), 1);
        // Faster: enough runs to fill it, rounded up.
        assert_eq!(repeats_for(MIN_SAMPLE / 4), 4);
        assert_eq!(repeats_for(MIN_SAMPLE / 3 + Duration::from_nanos(1)), 3);
        // Too fast to time, or read as zero: the cap.
        assert_eq!(repeats_for(Duration::from_nanos(1)), MAX_REPEATS);
        assert_eq!(repeats_for(Duration::ZERO), MAX_REPEATS);
    }
}
