//! A check that work grows no faster than its input, independent of how fast the machine is.
//!
//! An absolute bound ("must finish in 500 ms") fails on a loaded CI runner or under coverage
//! instrumentation while catching nothing more than a ratio does. Here `run(n)` and `run(8n)`
//! are timed back to back, and the fastest of several runs of each is compared: load and
//! instrumentation slow both sizes alike, so the ratio stays near the code's growth rate.
//! Linear work gives about 8 at most, capped work about 1, and quadratic work up to 64.

use std::time::{Duration, Instant};

/// The input grows by this factor between the two sizes.
pub const GROWTH: usize = 8;

/// The largest ratio of large to small time that still passes: one and a half times linear
/// growth. Clean runs stay under 5 (small inputs carry fixed costs), and an accidental
/// quadratic over the command's bytes measured 17 to 61 on these tests.
pub const MAX_RATIO: f64 = 12.0;

const ROUNDS: usize = 3;
/// Each sample repeats the small run until it takes at least this long, so that timer
/// resolution and scheduler noise are small next to it.
const MIN_SAMPLE: Duration = Duration::from_millis(5);
const MAX_REPEATS: u32 = 1_000;

fn fastest(repeats: u32, run: &mut dyn FnMut()) -> Duration {
    (0..ROUNDS)
        .map(|_| {
            let t0 = Instant::now();
            for _ in 0..repeats {
                run();
            }
            t0.elapsed()
        })
        .min()
        .expect("ROUNDS > 0")
}

/// Panics if `run(GROWTH * n)` takes more than `MAX_RATIO` times as long as `run(n)`.
pub fn assert_no_blowup(label: &str, n: usize, mut run: impl FnMut(usize)) {
    let large = n * GROWTH;
    // The first run warms caches and lazy statics, and says how many runs make a sample.
    let once = {
        let t0 = Instant::now();
        run(n);
        t0.elapsed()
    };
    let repeats = if once >= MIN_SAMPLE {
        1
    } else {
        let per = once.as_nanos().max(1);
        u32::try_from(MIN_SAMPLE.as_nanos().div_ceil(per))
            .unwrap_or(MAX_REPEATS)
            .min(MAX_REPEATS)
    };

    let small_t = fastest(repeats, &mut || run(n));
    let large_t = fastest(repeats, &mut || run(large));
    let ratio = large_t.as_secs_f64() / small_t.as_secs_f64().max(f64::MIN_POSITIVE);
    eprintln!(
        "{label}: n={n} took {small_t:?}, n={large} took {large_t:?} (x{repeats}), ratio {ratio:.1}"
    );
    assert!(
        ratio <= MAX_RATIO,
        "{label}: growing the input {GROWTH}x (n={n} -> {large}) made it {ratio:.1}x slower \
         ({small_t:?} -> {large_t:?}); linear work would be about {GROWTH}x, so this is \
         superlinear"
    );
}
