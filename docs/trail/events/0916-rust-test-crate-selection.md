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
PRs (`docs/ci/test-selection-design.md`). Docs-only PRs (#913, #908) and the desktop-UI PR #893
still ran 5,959 tests. A `docs/spec` change ran the whole workspace. A one-test-file change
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

Replay (Windows test-seconds, 20 PRs): whole workspace 409,886; #916 before 368,222; after
302,582. #913, #908 and #893 now select nothing. #902, #901, #900 and #891 select 3,112 tests,
down from 4,404. #897 runs 6,075 tests, down from all 8,467. No PR-run failure from the study's
measurement 3 is dropped.

## What we learned

- The scan's `docs/**` and `apps/**` false positives didn't come from macros. Path-escape test
  data (`"../"`, `"../.."`, `"../src/app.js"`) in `#[cfg(test)]` modules counted as a walk to
  the repository root, so any top-level name nearby (`"docs"`, `"apps"`, `".gitignore"`) became
  a read. The old regex also allowed `CARGO_MANIFEST_DIR` anywhere in a file with `parent`
  anywhere later, so `parent: None` in a struct literal counted. A walk now counts only within
  6 lines after `CARGO_MANIFEST_DIR`, or through `repo_root()`. Every name this drops was checked:
  all are temporary-project paths. The test audit's section 12 readers are pinned by a test.
- Cargo reports a build script's output as `build/<pkg>-HASH/build-script-build`. Its dep-info
  is `build_script_build-HASH.d` in that folder, not beside a same-named file.
- rustc lists every input in dep-info as its own `path:` rule, so parsing doesn't need to split
  on spaces. Include paths are written unnormalized (`crates/x/src/../../docs/...`).
- In check mode, a lib and its unit-test build both write `libNAME-HASH.rmeta`. Only cargo's JSON
  (`profile.test`) tells them apart, so the file names alone can't say what is test-only.
- A "before" run from a symlinked scratch copy of the repo gave false failures: `cargo
  metadata`'s manifest paths resolve into the real tree. Swap the old file in place instead.

## Keep doing

- Replay a selection change on the same 20 PRs with the study's method, and check that its
  "before" reproduces the study's numbers (121,185 tests, 368,221 s) before trusting "after".
- Mutation-check each rule. Removing the explicit no-dep-info answer survived at first, because
  the catch-all also fails open, so the test now pins the reason text.

## Open

- #916's CI has never run: the workflow triggers only on PRs to main, and #916 targets #915's
  branch. The dep-info parsing (backslash paths, `python` on the Windows runner) and the
  merge-commit diff are first exercised once it targets main.
- Next is the nightly Linux map job, in shadow mode for 2–4 weeks before file-level selection is
  turned on.
