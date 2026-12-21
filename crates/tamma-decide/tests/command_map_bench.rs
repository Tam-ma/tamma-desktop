//! Latency benchmark for the CommandMap checker covering fast-path hits, misses, and worst-case
//! stress inputs (4096-byte path, 12 KiB / 2000-component path, 256-segment compound command,
//! and 16 KiB command string).
#![allow(clippy::disallowed_types)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[path = "support/scaling.rs"]
mod scaling;

use tamma_decide::matrix::command_map_fixtures::everyday_fixture_map;
use tamma_decide::matrix::{check_shell_command, shipped_matrix, MatchContext};

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let id = N.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "tamma-decide-bench-{tag}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).expect("mkdir tmp");
        Self(p)
    }
    fn p(&self) -> &Path {
        &self.0
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn measure_samples<F: FnMut()>(iters: usize, mut f: F) -> (Duration, Duration) {
    let mut times = Vec::with_capacity(iters);
    for _ in 0..iters {
        let t0 = Instant::now();
        f();
        times.push(t0.elapsed());
    }
    times.sort();
    let median = times[iters / 2];
    let p99 = times[((iters * 99) / 100).min(iters - 1)];
    (median, p99)
}

#[test]
fn command_map_latency_benchmark() {
    let matrix = shipped_matrix();
    let map = everyday_fixture_map(matrix);

    let tmp = Tmp::new("bench");
    let repo = tmp.p().join("run-1");
    let home = tmp.p().join("home");
    std::fs::create_dir_all(repo.join("src")).expect("mkdir src");
    std::fs::create_dir_all(&home).expect("mkdir home");
    std::fs::write(repo.join("src/lib.rs"), "pub fn f() {}\n").expect("write lib.rs");

    let st = Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(&repo)
        .status()
        .expect("git init");
    assert!(st.success());

    let ctx = MatchContext::for_run(&repo)
        .with_inherited_env(tamma_decide::matrix::InheritedEnv::empty_known())
        .with_project_root(&repo)
        .with_home_dir(&home)
        .with_log_fallbacks(false);

    // 1. Typical fast-path hits.
    let hits = [
        "git status",
        "git diff --stat",
        "git log --oneline -n 20",
        "ls -la",
        "cat src/lib.rs",
        "rg fn src",
    ];
    let (hit_med, hit_p99) = measure_samples(60, || {
        for cmd in &hits {
            let res = check_shell_command(matrix, &map, &ctx, cmd);
            assert_eq!(res.classification.level, 0, "hit {cmd:?}");
        }
    });
    let per_hit_med = hit_med / hits.len() as u32;
    let per_hit_p99 = hit_p99 / hits.len() as u32;

    // 2. Typical misses.
    let misses = [
        "python3 script.py",
        "git log --unknown-flag",
        "ls $(whoami)",
    ];
    let (miss_med, miss_p99) = measure_samples(60, || {
        for cmd in &misses {
            let res = check_shell_command(matrix, &map, &ctx, cmd);
            assert!(res.classification.level >= 85, "miss {cmd:?}");
        }
    });
    let per_miss_med = miss_med / misses.len() as u32;
    let per_miss_p99 = miss_p99 / misses.len() as u32;

    // 3. Worst-case stress inputs (4096-byte path, 12 KiB / 2000-component path, 256 segments, 16 KiB cmd).
    let deep_path = |components: usize| format!("cat {}", vec!["a1234"; components].join("/"));
    let long_echo = |bytes: usize| format!("echo {}", "x".repeat(bytes));
    let path_4k = format!(
        "cat {}",
        vec!["a1234567890123456789012345678901"; 125].join("/")
    );
    let path_12k = deep_path(2000);
    let segs_256 = vec!["ls"; 256].join(" && ");
    let cmd_16k = long_echo(16 * 1024);

    let t_4k = Instant::now();
    let r_4k = check_shell_command(matrix, &map, &ctx, &path_4k);
    let d_4k = t_4k.elapsed();
    assert!(r_4k.classification.level >= 85);

    let t_12k = Instant::now();
    let r_12k = check_shell_command(matrix, &map, &ctx, &path_12k);
    let d_12k = t_12k.elapsed();
    assert!(r_12k.classification.level >= 85);

    let t_256 = Instant::now();
    let r_256 = check_shell_command(matrix, &map, &ctx, &segs_256);
    let d_256 = t_256.elapsed();
    assert_eq!(r_256.classification.level, 0);

    let t_16k = Instant::now();
    let r_16k = check_shell_command(matrix, &map, &ctx, &cmd_16k);
    let d_16k = t_16k.elapsed();
    assert_eq!(r_16k.classification.level, 101);

    eprintln!(
        "command_map_bench: hit med={per_hit_med:?} p99={per_hit_p99:?} | miss med={per_miss_med:?} p99={per_miss_p99:?} | 4k={d_4k:?} 12k={d_12k:?} 256seg={d_256:?} 16k={d_16k:?}"
    );

    // Loose debug-mode ceilings on the median of 60 runs, which catch a blowup of the per-call
    // cost, not noise: tests run in parallel and CI runners are shared (release is ~10-20x
    // faster).
    assert!(
        per_hit_med < Duration::from_millis(50),
        "per-hit median too slow: {per_hit_med:?}"
    );
    assert!(
        per_miss_med < Duration::from_millis(50),
        "per-miss median too slow: {per_miss_med:?}"
    );
    // A single run of a stress input is at the mercy of the runner's load, so these check how
    // the cost grows instead: 8x the input must not cost much more than 8x. Every call carries a
    // fixed cost, so the large sizes are as large as each check allows, where a quadratic has
    // the most room to show: a path up to the 16 KiB command cap (it fails closed past
    // MAX_PATH_COMPONENTS), and a command from under the cap to well past it, which the
    // normalizer still reads whole.
    scaling::assert_no_blowup("deep path must fail closed in linear time", 340, |n| {
        check_shell_command(matrix, &map, &ctx, &deep_path(n));
    });
    scaling::assert_no_blowup(
        "long command must hit the cap in linear time",
        12 * 1024,
        |n| {
            check_shell_command(matrix, &map, &ctx, &long_echo(n));
        },
    );
}
