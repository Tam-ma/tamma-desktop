---
schema: 1
kind: pr
pr: 915
title: Windows full-workspace tests build once into a nextest archive and run in six shards
date: 2026-12-20
session: 27b38237-39f4-4a68-aa86-33a1a4b06e92
agent: claude-code
---

## What happened
"Rust Tests (Windows, full workspace)" was one job with `timeout-minutes: 120`. On
2026-12-20 it hit that limit on #912 and #927 (#952). In a passing run (50612480243) it
took 105 min: a 14m53s test build, then 8,585 tests in 5,417 s.

#915 splits the job. One Windows job runs the one-pass `cargo check --keep-going`, builds
the tests once, and uploads a `cargo nextest archive` (about 4.2 GB, kept 7 days). Six
shard jobs each download it and run `--partition hash:N/6`. Doc tests run once, in their
own job. An Ubuntu job keeps the name "Rust Tests (Windows, full workspace)" and fails
unless the build, the doc tests and every shard succeed.

Baseline from #915's run 50601621649. Each limit is 60 min; the summary job's limit is 5 min.

| Job | Wall time | Share of limit | Tests | nextest time |
|---|---|---|---|---|
| build (check, test build, archive, upload) | 24m28s | 41% | | |
| doc tests | 4m30s | 8% | | |
| shard 1/6 | 18m25s | 31% | 1,439 | 931 s |
| shard 2/6 | 17m45s | 30% | 1,435 | 885 s |
| shard 3/6 | 16m45s | 28% | 1,419 | 832 s |
| shard 4/6 | 19m48s | 33% | 1,390 | 893 s |
| shard 5/6 | 16m47s | 28% | 1,413 | 845 s |
| shard 6/6 | 16m54s | 28% | 1,455 | 787 s |

The six shards ran 8,551 tests in total. Build plus the slowest shard took 44 min of wall
time, against 105 min for the single job. Shard 5's one failure was the visual_verify r6
Windows flake that #948 fixes.

## What we learned
- The archive beats building in every shard. A test build on Windows takes about 15 min
  warm, so six shards that each built would spend 6 × 15 min of runner time compiling the
  same thing. Every shard would also save its own rust-cache or race to save it. With the
  archive, the build happens once, and a shard spends about 1–2 min downloading and
  extracting before its tests start.
- Paths that are compiled into the tests, such as `env!("CARGO_BIN_EXE_…")` and
  `env!("CARGO_MANIFEST_DIR")`, stay valid only if the archive is extracted into the
  checkout's own `target\` (`--extract-to . --workspace-remap .`). Every windows-latest
  runner checks out to the same path, so this works.
- A test that finds a file by searching the build root, such as tamma-saqr-ffi's cdylib,
  needs that file listed in `[profile.ci.archive] include`.
- The 83 headless Chrome tests share a test group with `max-threads = 1`. In the single job
  they ran back to back, 1,169 s in all. A test group applies only within one nextest
  invocation, so the shards split that serial chain six ways.
- Slowest tests in the single-job run, in seconds: env_access a_configured_diff_program_stops_plain_git (156),
  diff_review_settle dial_gates_each_diff_accept_level (129), event_contract
  every_emitted_event_appends_to_a_real_store (110), test_command
  a_declared_script_whose_body_is_dangerous (104), landed_repair
  every_premerge_check_names_its_own_gap (103).

## Keep doing
Compare new shard times against the table above. Before raising any timeout, check whether
a shard has moved past 60% of its limit. If one has, add a shard (the matrix is the only
place the count is set) or fix the slowest tests.

## Open
No one has measured a build with a cold cache. Warm builds take 18–26 min, which is at most 43%
of the build job's limit. The build job and the doc-test job share one rust-cache key
(`shared-key: rust-workspace-windows`), and only the build job saves it. Changing to that
key makes the next run's build start cold once.

The 15 slowest Windows tests are listed in #915's description. None of them is fixed here.
