//! How long `git diff` takes to classify when the git index is large. The check has no clock,
//! so its caps are what bounds it: this prints what they come to. A binary of its own, so that
//! no other test runs beside it while it is timed:
//! `cargo test --release -p tamma-decide --test git_index_latency -- --nocapture`
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/git_index.rs"]
mod git_index;
#[path = "support/gridcalc_v0154.rs"]
mod gridcalc;
use git_index::{index_v2, index_v2_of_size, index_v4, names, MAX_BYTES, MAX_ENTRIES};
use gridcalc::layout;

#[test]
fn a_git_diff_with_a_large_index_prints_its_time() {
    let l = layout();
    let time = |what: &str, index: Option<Vec<u8>>| {
        let bytes = index.as_ref().map_or(0, Vec::len);
        if let Some(index) = index {
            std::fs::write(l.wt.join(".git/index"), index).unwrap();
        }
        let mut times: Vec<_> = (0..21)
            .map(|_| {
                let ctx = l.git_ctx(true);
                let t = std::time::Instant::now();
                let c = {
                    let _disk = tamma_core::paths::DiskScope::open();
                    l.classify_in(&ctx, "git diff")
                };
                let took = t.elapsed();
                assert_eq!((c.action_id.as_str(), c.level), ("git.read", 0), "{what}");
                took
            })
            .collect();
        times.sort();
        eprintln!(
            "git diff, {what} ({bytes} bytes): p50 {:?}, p95 {:?}, max {:?}",
            times[10], times[19], times[20]
        );
    };
    time("the layout's own index", None);
    for n in [1_000, 10_000, 50_000, 100_000] {
        time(&format!("{n} files"), Some(index_v2(&names(n))));
    }
    time(
        "both caps: 200,000 files in 32 MiB",
        Some(index_v2_of_size(&names(MAX_ENTRIES), MAX_BYTES)),
    );
    // Names of one-letter folders: the most path parts the name cap allows.
    let name = "d/".repeat(2048);
    time(
        "version 4, 32 MiB of names",
        Some(index_v4(&name, MAX_BYTES / name.len())),
    );
}
