---
schema: 1
kind: pr
pr: 916
title: Run only the affected crates' Rust tests on pull requests, with compile-time inputs from dep-info
date: 2026-12-20
session: 6551d2af-2054-4591-8db4-0aaf049a9cb4
agent: claude-code
---

## What happened

#916 picks the workspace crates a PR's Rust tests run for (`scripts/ci/select-crates.py`). It
is stacked on #915's Windows nextest shards. A design study replayed it on the last 20 merged
PRs (`docs/ci/test-selection-design.md`). In that script replay, docs-only PRs (#913, #908) and
the desktop-UI PR #893 still selected 5,959 tests. A `docs/spec` change ran the whole workspace. A one-test-file change
(#902) selected 7 crates. The supervisor approved three fixes:

- "Compiled into a crate" now comes from Cargo dep-info, not the text scan. The selection moved
  from "Detect changed paths" into the two Rust test jobs. It runs after their existing `cargo
  clippy`/`cargo check --all-targets`, which now use `--message-format=json-render-diagnostics`.
  Each compiler-artifact message gives the unit's package, kind, test profile and outputs, and
  the `.d` beside the outputs lists every file the unit compiled. That adds no build. The step
  takes about 4 s, and the checkout is one commit deeper. Doc tests wait for the build job's
  selection.
- `docs/spec` selects `DOCS_SPEC_READERS` (tamma-store, tamma-sensitive-paths), guarded by a test
  that greps crates for string literals naming docs/spec.
- A file under `crates/X/tests/`, `benches/` or `examples/` selects X alone, plus crates whose
  dep-info compiles it in.

Script replay (Windows test-seconds, 20 PRs, path filters ignored): whole workspace 409,886;
#916 before 368,222; after 302,582. #913, #908 and #893 now select nothing. #902, #901, #900 and
#891 select 3,112 tests, down from 4,404. #897 selects 6,075 tests, down from all 8,467. No
PR-run failure from the study's measurement 3 is dropped.

These are not CI savings. In real CI the `changes` path filters had already skipped both Rust
jobs for #913 and #908, and the Windows job for #893 (its Linux job ran). With the filters
applied, Windows goes from 348,398 s (whole workspace, 17 PRs) to 312,460 s before the fixes and
302,581 s after (−3%).

A Sonnet review of #916 asked for more, and all of it is in:
- `--no-renames` is tested with a real move and a real deletion in a temporary git repo.
- The script's tests run on `windows-latest` as well as Linux (drive and case handling).
- Proc-macro artifacts (`.so`, `.dylib`, `.dll`) are read as crate level plus dependents.
- A guard test checks every quoted string in crate sources that names a repo file outside the
  crate: the scan must find it, or an explicit list must say why it isn't a read.
- `--base`/`--head` are gone; with no source of changes the script tests the whole workspace and
  says why.
- An empty shard passes with nextest's warning (`--no-tests warn`).
- Tests now kill the surviving mutations: sibling-crate prefixes (tamma-saqr and
  tamma-saqr-ffi), `docs/` and `packages/` as no-Rust areas, `example` targets, and the explicit
  `.cargo/`, `Cargo.lock` and `rust-toolchain*` triggers, whose reason text is pinned.

## What we learned

- The scan's `docs/**` and `apps/**` false positives didn't come from macros. Path-escape test
  data (`"../"`, `"../.."`, `"../src/app.js"`) in `#[cfg(test)]` modules counted as a walk to
  the repository root, so any top-level name nearby (`"docs"`, `"apps"`, `".gitignore"`) became
  a read. The old regex also allowed `CARGO_MANIFEST_DIR` anywhere in a file with `parent`
  anywhere later, so `parent: None` in a struct literal counted. A walk now counts only within
  6 lines after `CARGO_MANIFEST_DIR`, or through `repo_root()`. Every name this drops was checked:
  all are temporary-project paths. The known readers are pinned by a test.
- Cargo reports a build script's output as `build/<pkg>-HASH/build-script-build`. Its dep-info
  is `build_script_build-HASH.d` in that folder, not beside a same-named file.
- rustc lists every input in dep-info as its own `path:` rule, so parsing doesn't need to split
  on spaces. Include paths are written unnormalized (`crates/x/src/../../docs/...`).
- In check mode, a lib and its unit-test build both write `libNAME-HASH.rmeta`. Only cargo's JSON
  (`profile.test`) tells them apart, so the file names alone can't say what is test-only.
- A "before" run from a symlinked scratch copy of the repo gave false failures: `cargo
  metadata`'s manifest paths resolve into the real tree. Swap the old file in place instead.

- A mock keyed on a path prefix can match the runner itself. The other-drive test first raised
  for any path under `C:/Users`, which is where the Windows runner's temp folder lives, so one
  test failed only on `windows-latest`. It now keys on `/.cargo/registry/`. Running the tests on
  the real OS found this; the macOS run couldn't.
- A proc-macro crate is built for real even in `cargo check`, so its unit has a `.so`, `.dylib`
  or `.dll` and no `.rmeta`. The dep-info lookup has to accept those extensions.
- Replay numbers that ignore the path filters overstate the savings. Apply the `changes` job's
  filters before calling a replay a CI saving.

## Keep doing

- Replay a selection change on the same 20 PRs with the study's method, and check that its
  "before" reproduces the study's numbers (121,185 tests, 368,221 s) before trusting "after".
- Mutation-check each rule. Removing the explicit no-dep-info answer survived at first, because
  the catch-all also fails open, so the test now pins the reason text.

## Open

- #916's own CI has never run: the workflow triggers only on PRs to main, and #916 targets
  #915's branch. The script's tests passed on `ubuntu-latest` and `windows-latest` in a scratch
  run (50590356249, 63 tests each), but dep-info from a real Windows build and the merge-commit
  diff are first exercised once #916 targets main.
- Next is the nightly Linux map job, in shadow mode for 2–4 weeks before file-level selection is
  turned on.
