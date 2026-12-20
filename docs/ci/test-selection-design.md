# Finer PR test selection for tamma-desktop: design and measurements

> **Status (2026-12-20).** The supervisor approved option (b):
> 1. Land #916's three fixes now: compile-time inputs from Cargo dep-info, `docs/spec` selecting
>    its readers, and a change under `crates/X/tests/` selecting only X. See the last section.
> 2. Next, a nightly Linux map job (section 4), in shadow mode: each PR logs what the map would
>    skip, but still runs #916's crate-level selection.
> 3. Turn the file-level selection on only after a 2–4 week shadow report.
>
> The design study below is kept as written, except for its housekeeping notes and the
> corrections from the #916 review:
> - Every test count and test-second figure here is a **script replay**: `select-crates.py` run on
>   each PR's changed files, priced with one green Windows run. It is not CI time saved. In real
>   CI the `changes` job's path filters already skip Rust jobs: #913 and #908 ran neither Rust job,
>   and #893 ran Linux but not Windows. The last section gives the numbers with those filters
>   applied.
> - "The test audit" below is a separate supervisor audit of the test suite. It is not in this
>   repo, so the claims that cite it can't be checked here.

## Summary

Keep #915 and #916 as step 1. Add a test→file coverage map built on main, but with four changes to the proposal:

1. **Per-test profiles come from a nextest run-wrapper.** Process them with `llvm-profdata show --covered` and build one function→file table per map. Never run `llvm-cov export` once per test: that costs 84 s per test.
2. **Compile-time inputs come from Cargo dep-info, not #916's text scan.** The scan has false positives that make docs-only PRs run about 70% of the suite.
3. **`docs/spec` stops being a whole-workspace trigger.** It selects only the tests that read it.
4. **A stale map is safe if the selector diffs from the map's commit, not from the merge base.**

On 20 recent PRs, file-level selection with a map covering 6 of the 24 crates cut Windows test time by 38% (crate-level: 10%). No test that failed in CI because of the PR's own change was dropped. Most of the remaining cost is a few central files that almost every test executes.

## 1. Recommended approach, and what changed from the proposal

| Proposal | Change | Why (evidence below) |
|---|---|---|
| `LLVM_PROFILE_FILE=…/%p-%m.profraw` gives per-test profiles | **Not enough on its own.** Use a nextest run-wrapper (`[scripts.wrapper]`, experimental `wrapper-scripts`, nextest 0.9.154) that sets `LLVM_PROFILE_FILE=<root>/<hash(NEXTEST_BINARY_ID, NEXTEST_TEST_NAME)>/%p-%m.profraw` and writes the test id into that folder | The PID in the file name doesn't say which test made it, and nextest doesn't record PIDs. The wrapper sees `NEXTEST_BINARY_ID` and `NEXTEST_TEST_NAME`, and child processes inherit the variable (verified). |
| llvm-profdata/llvm-cov per profile is the bottleneck | **Never merge and export per test.** Per profile, run `llvm-profdata show --all-functions --covered <profraw>` to get the executed functions. Build one function→file table with a single `llvm-cov export -format=lcov` over all binaries, using any one-profile profdata. | Merge plus export per test: 84 s/test, about 210 CPU-hours for 9k tests. `show --covered` costs about 0.13 CPU-s per profile. The one export costs 51–59 s per map. |
| Build on the coverage job | **Don't reuse the macOS coverage job's merge.** | That job fails on every main run (`llvm-profdata merge` SIGTRAP on one bad profile). Per-test folders isolate a bad profile to one test, which becomes "unknown" and always runs. 0 of about 8,400 per-test profiles failed to read. |
| Fail open for `include_str!`/fixtures through #916's scan | **Compile-time inputs come from Cargo dep-info** (`deps/*.d`, which lists every file a crate compiles in, including `include_str!`/`#[path]` targets). Keep #916's scan only for runtime reads, and narrow it with the map (below). | #916's scan reports `docs/**` and `apps/**` as "compiled into tamma-providers, tamma-workflows". These are temporary project paths in `#[cfg(test)]` modules of `src/completion.rs`, `spec_docs.rs`, `visual_verify.rs`, `devruns/trusted.rs` and `providers/src/env_access.rs`. dep-info lists none of them. In a script replay, docs-only PRs #913 and #908 and the desktop-UI PR #893 select 5,959 tests (18,587 s). In real CI the path filters skipped those jobs (Windows for all three, Linux for #913 and #908), so the cost appears only when such files change together with Rust-area files. |
| `docs/spec` is a full trigger | **Select the readers** (`tamma-store::act_sites`, `event_store_forever`, `tamma-sensitive-paths::paths`: the crates whose source names `docs/spec`) | In a script replay, #897 and #910 go from 8,467 tests to 3,781 and 7,405 at file level. |
| One map from the merge base | **Map at commit C, the newest map that is an ancestor of the merge base. Changed set = `git diff C..HEAD`**, so main commits after C count as changed. Fail open if C is more than about 150 commits or 7 days old. | A nightly map is then always safe, and it gets less precise as it ages. |
| OS-specific files always fail open | **No.** Use one Linux map. Tests missing from the map always run. Files the map never saw fall back to crate level. Fail open per hunk, only for hunks inside `cfg(windows)`/`cfg(target_os)` items. | Only 85 Windows tests (88 s) are absent from the macOS list. But 12 of the 99 changed `.rs` files in the sample, in 8 of the 20 PRs, contain `cfg(windows)`, so failing open per file would throw away much of the gain. |

**#916 fixes to make before or with this:**
- Use dep-info for "compiled into".
- `docs/spec` should select its readers, not the whole workspace.
- A change under `crates/X/tests/` should select only X; today it pulls in X's dependents. Example: #902, a one-file test change, selects 7 crates.

## 2. Selection algorithm (Rust tests, per job OS)

Inputs: PR head H, merge base B, map M at commit C, M's dep-info index, #916's metadata and refs.

1. If the event isn't `pull_request`, run everything. If M is missing or invalid, or its toolchain, nextest version or OS doesn't match, or C is too old, use #916's answer.
2. Δ = `git diff --name-only C H`.
3. Full triggers (keep #916's list except `docs/spec`): any `Cargo.toml`, `Cargo.lock`, `.cargo/`, `rust-toolchain*`, `.config/nextest.toml`, this workflow, `build-support/`, the selector script, or an unattributed file. These run everything.
4. For each `.rs` file f in a crate:
   - If f is in M, select the tests that executed any function in f.
   - If f isn't in M (a new file, OS-only, never executed, `build.rs`, a proc-macro crate), use #916 crate level for f: the owner crate plus its dependents. For a proc-macro crate, #916 reads the dep-info of its `.so`/`.dylib`/`.dll` artifact, and any file in it selects the crate plus its dependents, because a macro change can alter the code of every crate that uses it.
   - If a changed hunk is inside a `cfg(windows)` or `cfg(target_os = …)` item, use crate level on that OS's job. Not measured.
   - If a hunk touches a non-function item (`const`/`static`, a trait or `impl` header, `macro_rules!`, `derive` or serde attributes), select every test that executed any file of the owner crate. That is narrower than #916, which takes every test of every dependent. Proposed; measure it in shadow mode.
5. For each non-Rust file:
   - Listed in dep-info for crate X: crate level for X plus its dependents.
   - Named by #916's scan in file g: the tests that executed g (crate level of g's crate if g isn't in M). Later, replace this with reads traced in the map job.
   - In an area with no Rust tests and no reader: nothing.
6. Add every test of the touched crates that M doesn't list: new tests, OS-only tests, tests whose profile was unreadable.
7. Child-binary rule: if Δ touches a crate that builds a `[[bin]]` that tests spawn (tammad, tamma, tamma-shell-reader, tamma-sandbox-probe, tamma-jev-eval), also add the tests that name `CARGO_BIN_EXE_<bin>` or `NEXTEST_BIN_EXE_<bin>`. This covers children whose profiles are lost (section 6).
8. Pass the result as a nextest filterset grouped by binary. If it would cover more than about 70% of #916's time, run #916's selection instead.

## 3. Fail-open triggers

| Trigger | Falls back to |
|---|---|
| No map, unreadable map, toolchain/nextest/OS mismatch, map older than about 150 commits or 7 days, any selector error | #916 |
| Full triggers in step 3, or a non-Rust file no crate can be traced to | whole workspace |
| `.rs` file not in the map; `build.rs`; any file a proc-macro crate compiles in | #916 crate level: the owner crate plus its dependents |
| A file in a crate's dep-info (`include_str!`/`include_bytes!`/`#[path]`) | crate level plus dependents |
| Runtime-read fixtures and docs (#916's scan) | the tests that executed the naming file |
| Hunk inside a `cfg(<os>)` item | crate level, on that OS's job |
| Hunk in a const/static/trait/impl header/macro/derive | tests that touched the owner crate |
| A test whose profile was lost or unreadable; tests absent from the map | always run |
| Push to main, merge queue, manual run | whole workspace |

## 4. Map job

- **Schedule:** nightly plus `workflow_dispatch` on main. A run on every main push is affordable (cost below) but not needed, because of the `C..HEAD` diff rule.
- **Shape:** reuse #915's pattern.
  - One instrumented build: `cargo llvm-cov show-env`, then `nextest archive --workspace`.
  - N shards with `--partition`, each running the per-test wrapper and turning its profiles into a partial map before deleting them.
  - A merge job writes the final map.
  - Always `--workspace`. Running `-p X` rebuilt about 50 crates with other features, so the binaries and symbol names differ.
- **Storage:** artifact `rust-test-map-<sha>`, 30-day retention, containing:
  - the file-level map: 0.58 MB gz for 7,290 tests, about 0.8 MB projected for the whole workspace;
  - optionally the function sets: about 19 MB gz for 3,090 tests, about 55 MB projected;
  - metadata: commit, rustc, nextest, OS, tests mapped, profiles lost.
  - Publish only if at least 95% of listed tests were mapped and at most 1% of profiles were lost.
- **Cost on a Linux 4-core runner:** about 45–60 min per map (method in measurement 1).
  - The repo is public, so standard GitHub-hosted runners cost nothing.
  - At an assumed private list price of $0.016/min: about $0.75–1.00 per map, about $25–30/month nightly.
  - Disk is a real risk. The instrumented workspace build took about 35 GB here, and the standard runners have far less free disk. Free space on the runner or shard the build (not measured on a runner).

## 5. Rollout after #915/#916

1. Land #915 and #916 with the three fixes in section 1.
2. Add the map job, nightly, with the artifact only.
3. Shadow mode for 2–4 weeks: each PR computes (c) and logs which tests it would skip, but still runs #916's selection. Count any failure that falls in the skipped set.
4. Turn on (c) for the Windows job first; most of the time is there. Then Linux.
5. Add runtime-read tracing to the map job (Linux `strace -f -e trace=openat,execve` in the same wrapper). Then retire #916's text scan for runtime reads. That makes docs-only PRs select close to 0 tests.
6. Function-level selection only if the shadow data shows a gain. In my sample it narrowed 1 of 20 PRs (below).
7. Separately, add a nextest test group with `max-threads = 1` for the Chrome binaries (the test audit's flake findings). That cuts the flakes most of the misses below come from.

**TypeScript/Vitest and C# are out of scope.** Vitest has `vitest related <files>`, which uses the import graph; adding it is cheap but not part of this design.

## Measurement 1: cost to build the map

Machine: Mac, M3 Ultra (28 cores), shared with other jobs (load average about 60), so timings are ±20%. Toolchain: rustup stable 1.99.1 with llvm-tools, cargo-llvm-cov 0.9.3, nextest 0.9.154, with `CARGO_PROFILE_{TEST,DEV}_DEBUG=0` and `CARGO_INCREMENTAL=0` as in `coverage-rust.sh`.

| Step | Result |
|---|---|
| Instrumented build, whole workspace, all test targets | **168 s** wall, 1,407 CPU-s, about 35 GB |
| Same build without instrumentation | 143 s (instrumentation adds about 17%) |
| Instrumented tests, wrapper on, `--workspace -E package(..)` | tamma-workflows 3,146 tests **456 s**; tamma-providers 1,767 tests 203 s; tammad 1,060 tests 149 s; tamma-decide 807 tests 88 s; tamma-git 301 tests 33 s; tamma-cli 209 tests 17 s. Total 7,290 tests, about 946 s. These six crates are 93% of Windows test time. |
| Same tests without instrumentation | tamma-workflows 525 s, tamma-providers 174 s. The overhead is lost in the noise; these tests are bound by I/O and process starts. |
| `show --covered` | 3–8 s wall per about 1,000 profiles (about 0.13 CPU-s each) |
| Function→file table (one lcov export over 586 binaries) | 51–59 s, 0.5 GB RSS, once per map |
| Merge plus export per test (rejected) | **84 s per test** |
| Profile disk while running | about 2 GB per 1,000 tamma-workflows tests; 4.1 GB for tammad's 1,118 profiles. Process and delete per shard. |
| Child profiles | tammad: 1,118 profiles for 1,060 tests, children in their test's folder. 12 lost to `env_clear()` (written as `default_*.profraw` into crate folders; 3 empty or corrupt). |

- **Whole workspace on this Mac, extrapolated:** about 168 s build + about 1,050 s tests + about 150 s processing, roughly 23 min.
- **Linux 4-core runner, estimated:**
  - Build: 12–16 min. Anchors: the macOS 3-core coverage job built the instrumented workspace in 13m54s; Linux "Format, Clippy & Test" takes 33 min. Plus 17% for instrumentation.
  - Tests: 25–35 min. Anchors: Windows 4-core nextest is 86 min for 20.5k test-seconds, and the test audit puts Windows at about 4× Linux; overhead factor 1.0–1.2. Cross-check: the macOS 3-core coverage job ran the instrumented tests in about 50 min under `cargo test`.
  - Processing: about 8 min (9.5k profiles × 0.13 CPU-s ÷ 4 cores, plus the export).
  - **Total: about 45–60 min.**

## Measurement 2: how much each selection runs (last 20 merged PRs)

Method:
- Test time is the Windows nextest time per test from green main run 50551498458 (8,467 tests, 20,494 s). Wall time on one runner is about test time ÷ 4.
- (b) is #916's `select-crates.py`, run on each PR's merge tree.
- (c) is section 2, using **one map from main 81c80ae82**, built on macOS for 6 crates. That is an approximation: the map already contains each PR's own code, and the other 18 crates are taken at crate level (conservative).
- The per-hunk `cfg` and non-function rules are not applied.
- (c+) is an estimate for non-crate-only PRs, assuming runtime reads are traced (readers as listed in the test audit).
- All columns are script replays. In real CI the path filters skipped the Rust jobs of #913 and #908 and the Windows job of #893, so their (a) and (b) costs were never paid there.

| PR | files | (a) tests / s | (b) #916 | (c) file level | why (c) stays large |
|---|---:|---|---|---|---|
| 913 | 16 (docs/trail) | 8,467 / 20,494 | 5,959 / 18,587 | 2,481 / 16,931 (**c+: 0**) | readers of docs: env_access.rs, workflows sources |
| 911 | 2 | ″ | 6,052 / 18,661 | 2,720 / 17,032 | providers/drivers/harness.rs is central |
| 910 | 20 | ″ | all | 7,405 / 19,451 | docs/spec readers; unmapped crates |
| 908 | 47 (docs/trail) | ″ | 5,959 / 18,587 | 2,481 / 16,931 (**c+: 0**) | as #913 |
| 905 | 5 | ″ | all (workflow) | all | full trigger |
| 904 | 5 | ″ | 6,052 / 18,661 | **460 / 566** | |
| 903 | 4 | ″ | 4,523 / 16,828 | 4,430 / 16,754 | tamma-computer-use not mapped |
| 902 | 1 test file | ″ | 4,404 / 16,676 | **59 / 2,048** | |
| 901 | 1 test file | ″ | 4,404 / 16,676 | **59 / 2,048** | |
| 900 | 1 test file | ″ | 4,404 / 16,676 | **181 / 1,349** | |
| 899 | 1 | ″ | 6,052 / 18,661 | **371 / 752** | |
| 898 | 6 | ″ | all (Cargo.lock) | all | full trigger |
| 897 | 36 | ″ | all (docs/spec) | 3,781 / 17,756 | |
| 896 | 1 | ″ | 6,052 / 18,661 | 1,667 / 15,272 | approvals.rs is central |
| 895 | 29 | ″ | 8,233 / 20,295 | 8,233 / 20,295 | tamma-core, sandbox |
| 894 | 13 | ″ | 4,404 / 16,676 | 4,311 / 16,602 | workflows/lib.rs never seen by the map, so crate level |
| 893 | 37 (desktop UI) | ″ | 5,959 / 18,587 | 2,481 / 16,931 (**c+: 0**) | #916 false positive in the replay; real CI skipped Windows by path filter |
| 892 | 7 | ″ | 6,052 / 18,661 | 5,959 / 18,587 | providers/lib.rs never seen by the map |
| 891 | 1 test file | ″ | 4,404 / 16,676 | **81 / 1,977** | |
| 890 | 1 | ″ | 4,404 / 16,676 | 1,002 / 12,782 | completion.rs |
| **Total** | | **169,340 / 409,880 s** | **121,185 / 368,221 s (−10%)** | **65,096 / 255,054 s (−38%)** | (c+) on the 3 docs-only PRs: about −50% |

Medians: (b) 18,624 s per PR, (c) about 16,843 s. 7 of the 20 PRs drop below 2,100 s.

- The remaining cost is central files. `tamma-core/src/redact.rs` is executed by 4,074 tests, which is 18,176 s of the 20,494.
- Function-level selection, measured on 3,090 sampled tests, narrowed only #896. Nearly every changed file had hunks outside existing functions: doc comments, new functions, struct fields.
- The supervisor audit's static `reverse_map.json` finds only 7.1% of the test→file pairs that coverage sees (precision 73.7%). It can't seed the map; at most it is a cross-check.

## Measurement 3: would each selection have kept the failing tests?

Method:
- Every failed `ci-and-security` run for the 20 PRs, both PR and push runs (`gh run list --branch`/`--commit`); failing tests parsed from the job logs.
- The 19 "Test coverage (macOS)" failures are all the merge SIGTRAP, with no test failure.

| PR | run | failing test | (b) | (c) | Note |
|---|---|---|---|---|---|
| 903 | push, Windows | tammad::approval_journal_r3 f13 | Y | Y | Windows timing failure (not in flaky.json) |
| 902 | push, Windows | visual_verify headless ×3 | Y | Y | the PR's own changed tests (Chrome favicon), fixed by #903 |
| 901 | PR, Windows | devruns base_verification…large_dependency_tree | Y | **n** | unrelated clock flake, fixed by #900 |
| 900 | PR, Windows | visual_verify headless ×2 | Y | **n** | unrelated Chrome flake |
| 899 | PR, Windows | devruns base_verification | Y | **n** | unrelated clock flake |
| 898 | PR and push | devruns, visual_verify | Y | Y | full trigger |
| 897 | PR ×2 | visual_verify, devruns | Y | Y | |
| 896 | PR, Windows | tammad lawh_hosted::…stays_dormant | Y | **n** | passed on the main push of the same change, so a flake |
| 896, 895, 892 | push and PR | devruns base_verification | Y | Y | |
| 894 | PR ×2 | visual_verify ×2, devruns | Y | Y | |
| 893 | push, Linux | tamma-cli::d1 concurrent_cold_bootstrap | Y | Y | known flaky (flipped on rerun twice) |
| 892 | PR | visual_verify | Y | Y | |

(c) dropped 5 of the 24 failing test instances. All 5 were flakes unrelated to the PR's change. No regression caused by a PR was dropped.

**Flakes:** across the 20 PRs, the 54 tests in flaky.json would run 1,080 times under (a), 631 under (b) and 453 under (c). They still run in full on every main push. That only helps if main failures get triaged quickly under the "flaky tests get fixed" rule, so main's full runs must flag failures loudly. Today main fails every run, because of the coverage job and Chrome flakes.

## 6. Answers to the challenges

- **Per-test attribution cost:** confirmed cheap with the wrapper plus `show --covered` (measurement 1). Generic and `#[inline(always)]` code is attributed to its source file correctly; checked on a probe crate.
- **Child processes:** coverage follows instrumented children that inherit the environment. Three gaps:
  - children started with `env_clear()` (35 places in `src/`: the sandbox, providers, git setup) lose their profile;
  - processes killed with SIGKILL write none;
  - git, node, Chrome and the Python fakes aren't instrumented, so they behave like runtime-read inputs.

  Step 7 of the algorithm and the runtime-read rule cover these.
- **Behaviour changes the old tests never executed:**
  - A new match arm or a deleted function is caught at file level (the callers change too).
  - A new trait impl reached through generics, or a change to a const, static, derive or macro, isn't guaranteed. That is the reason for the non-function-hunk rule.
  - New files and `mod` lines are caught by "not in the map → crate level". For example, #894 changed `workflows/src/lib.rs`, which no test executed.
- **Staleness:** handled by the `C..HEAD` diff. The PR's own new code paths are either new files (crate level) or inside changed files whose tests are already selected; new tests are absent from the map, so they run.

## Risks

- nextest's `wrapper-scripts` is experimental; pin the nextest version.
- The macOS map wasn't validated against a Linux map.
- A filterset naming thousands of exact tests may be slow; not measured.
- Runner disk for the instrumented build.
- Central files limit the gain until there is a function-level or read-traced map.
- Under coverage, 7 tammad tests failed locally:
  - 3 in `macos_tmpdir_sanitize`, because TMPDIR was on an external volume;
  - 4 parent-death tests in `process`, cause not investigated.

  So the map job must not require a green run.
- The tests left about 160 read-only temp folders and orphan headless Chrome processes when stopped.

## What I could not measure

- Real Linux and Windows runner times. Everything is local, on a loaded machine.
- A whole-workspace map. 6 of 24 crates are mapped (93% of test time); the other 18 are taken at crate level in (c).
- A map per merge base. One map from main is used, and it already includes each PR's code.
- Runtime-read tracing (no `strace` on macOS without root); (c+) is an estimate from the test audit's list of readers.
- The per-hunk `cfg` and non-function rules.
- Function-level selection: only 3 of 7 partitions ran. I stopped when disk fell below the 45 GiB stop line.
- How nextest handles filtersets of thousands of exact test names.
- Instrumentation overhead on test time: it is inside the noise.

## #916 after the three fixes

`scripts/ci/select-crates.py` now runs inside each Rust test job (Linux "Rust Build, Clippy &
Tests" and "Rust Tests (Windows, build)"), after the job's own `cargo clippy` or `cargo check
--workspace --all-targets`. That build runs with `--message-format=json-render-diagnostics`, and
its JSON names each build unit and the dep-info (`.d`) file rustc wrote for it. So dep-info costs
no extra build. The added time is the selection step (about 4 s locally, including `cargo
metadata`) and a checkout one commit deeper (the merge commit's first parent is the base). The
Windows doc tests take the build job's selection, so they start when that job ends; they still
finish well before the shards. A missing, unreadable or incomplete dep-info selects the whole
workspace.

- **Compiled in comes from dep-info.** A file that a crate's lib, bins or build script compiles
  in selects the crate and its dependents. A file that only its test targets compile in selects
  the crate alone. The text scan remains for runtime reads only, which select the reading crate
  alone. Its top-level names count only after a walk to the root anchored on
  `CARGO_MANIFEST_DIR` or a `repo_root()` call; bare `"../"` and `"../.."` path-escape cases no
  longer count. This removes the `docs/**` and `apps/**` false positives.
- **`docs/spec` selects its readers** (`DOCS_SPEC_READERS`: tamma-store and
  tamma-sensitive-paths, the only crates whose source names `docs/spec` in a string). A guard
  test fails when another crate starts naming it.
- **A change under `crates/X/tests/`** (or `benches/`, `examples/`) selects X alone, plus any
  crate whose dep-info shows it compiles the file in. For example, a `#[path]` include from
  another crate's tests selects that crate alone; an include from another crate's lib selects
  that crate and its dependents.

The review of #916 added:
- **Proc-macro crates.** A proc-macro builds as a `.so`, `.dylib` or `.dll` even in a check build.
  Its dep-info is read from that artifact, and a file it compiles in selects the crate plus its
  dependents.
- **A guard over runtime reads.** A test lists every quoted string in crate sources that names an
  existing repo file outside the crate. Each must be found by the scan or be on an explicit list
  of strings that aren't reads (test fixtures, temporary project paths). A new real reader fails
  the test until the scan finds it.
- **Renames and deletions.** The diff uses `--no-renames`, so a moved file counts at both its old
  and new path.
- **No source of changes.** Without `--merge-commit` or `--changed-files`, the script tests the
  whole workspace and says why. `--base`/`--head` are gone.
- **Empty shards.** A shard with no selected tests passes with nextest's warning
  (`--no-tests warn`).
- The script's tests also run on `windows-latest`, which covers its drive and case handling.

Script replay with the method of measurement 2 (one tree, each PR's changed files, Windows times from
run 50551498458; dep-info from a local `cargo check --workspace --all-targets`):

| | tests | test-seconds |
|---|---:|---:|
| (a) whole workspace, 20 PRs | 169,340 | 409,886 |
| (b) #916 before the fixes | 121,185 | 368,222 |
| (b) #916 after the fixes | 94,709 | 302,582 (−18% vs before, −26% vs whole) |

These are script replays, not CI time saved: they ignore the `changes` job's path filters. In
real CI, #913 and #908 changed no `code` or `rust` path, so both Rust jobs were skipped, and #893
changed `code` but not `rust` paths, so Windows was skipped and Linux ran. With those filters
applied to the Windows job (the 17 PRs it ran for):

| Windows, path filters applied | tests | test-seconds |
|---|---:|---:|
| whole workspace | 143,939 | 348,398 |
| #916 before the fixes | 103,308 | 312,460 (−10% vs whole) |
| #916 after the fixes | 94,709 | 302,581 (−3% vs before, −13% vs whole) |

The fixes make the docs-only PRs #913 and #908 and the desktop-UI PR #893 select nothing (each
was 5,959 tests in the replay). In real CI that saves only #893's Linux test step; the path
filters already skipped the rest. The one-test-file PRs #902, #901, #900 and #891 select tamma-workflows and tamma-store
(3,112 tests, 14,925 s, down from 4,404 and 16,676 s). tamma-store's source scans read every
crate. #897 (`docs/spec`) runs 6,075 tests instead of all 8,467. Every failing test in
measurement 3 that failed on a PR run stays selected. Push runs test the whole workspace. The
PR selection drops one failure, which came from a push run: #893's known-flaky tamma-cli `d1`
test (`concurrent_cold_bootstrap_converges_on_one_daemon`), which a desktop-UI change can't
affect.
