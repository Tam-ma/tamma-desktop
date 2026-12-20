---
schema: 1
kind: pr
pr: 922
title: Visual verify leaves git-ignored files out of "checkout differs" and checks head scripts before consent
date: 2026-12-20
session: 7062c29f-c974-461f-9500-a617d67344dc
agent: claude-code
---

## What happened
This is the follow-up to #874, which was squash-merged as 31d0d79a9. The branch's own commit,
baf3abb72, was never pushed. It merged with main after main had changed `visual_verify.rs` in
#880, #903, #907, #909, #910, #911, #914 and #919, leaving 9 conflicting hunks in
`visual_verify.rs` and 1 in `tests/chat_model_pin.rs`.

- `checkout_differs_from_inspect` now uses script bodies plus a fingerprint limited to files
  `git ls-files` lists in either checkout. The fingerprint is computed through main's
  `preview_commands_fingerprint_checked_inner` and `RepoManifestCache`. A `CapExceeded` on
  either side counts as "different".
- A git-ignored `.npmrc` or `.yarnrc.yml` is followed to the files it names only when the
  config itself is tracked.
- Before consent, the committed `head` is checked for a preview script with
  `git show head:package.json`.

Review round 2 (a Sonnet review, no blockers) changed it:
- **Only ignored files are left out.** Round 1 compared tracked files only, so a new
  uncommitted `.npmrc` that no ignore rule covered stopped counting as a difference. Main
  had counted it. The file set is now `ls-files --stage` plus
  `ls-files --others --exclude-standard`.
- **Submodules and nested repositories count in full.** A gitlink and an untracked nested
  repository (`dir/`) keep every path inside them, so a changed or uninitialised one still
  counts as a difference.
- **The decision is a pure function.** `decide_checkout_divergence` takes the file-listing
  closure and the fingerprints. A failed listing compares every file, a cap on either side
  counts as different, and `gate_revision` binds the working copy's fingerprint, so each
  divergence gets its own approval.
- **`head_has_preview_candidate_scripts` returns `Err`** when git cannot read `head` or
  `package.json` is over `MAX_FINGERPRINT_FILE_BYTES` (a bounded `cat-file`). The caller
  then keeps its candidates, and the worktree step reports the failure as before. A
  symlinked `package.json` is left to the full detection.

Round 3 fixed a Windows-only bug. In run 50589051771, Windows CI asked for approval at dial
100 when nothing had changed. With `core.autocrlf=true` (the runners' default), the `head`
worktree gets CRLF `bun.lock` / `yarn.lock`, while the working copy keeps the LF bytes the
test wrote. The comparison fingerprint hashed raw bytes, so the two sides differed. It now
hashes each regular file with `git hash-object --stdin-paths`, which applies the path's
eol/clean filters, so it compares what git would store. The approval fingerprint is
unchanged. Setting `core.autocrlf=true` in a test repo reproduces the bug on every OS.

## What we learned
- Two parts of baf3abb72 had no effect on main, and mutation testing showed it:
  - The static-fallback resets of the fallback and skip reasons and the flow flags. The
    reasons are always `None` while a worktree exists, and `fell_back_to_static` (#874)
    already enables the static flow. A temporary `panic!` confirmed that the test reaches
    the branch, so the resets were removed.
  - The per-file `is_tracked` checks in `register_pm_dir`. The final file loop already drops
    untracked files.
- The cheap head check classifies scripts without a root. Monorepo forms such as
  `pnpm --filter web dev`, `turbo run dev` and `npm-run-all dev:*` still count as candidates
  there, so the check never drops candidates that main's root-aware detection would keep.
- A git-ignored config that names a tracked file is the case that tells the gate apart from
  the per-file filter: the committed checkout has no config, so only one side follows the
  reference.

- "Tracked" was the wrong set: the false positives came from *ignored* files, and an
  untracked file that no ignore rule covers is a real difference. Name the set after the
  case it targets.
- A failed `git ls-files` cannot reach the "checkout differs" comparison through the real
  flow: the manifest listing runs the same command earlier and skips the auto-detected
  preview first (pinned by `unlistable_working_copy_never_runs_the_preview`). The `None`
  path is therefore tested on the pure decision function.
- The approval rebinding (`:diff:<working-copy fingerprint>`) had no test until round 2.
  Two divergences of the same workflow now have to give two bookmarks, while a change to
  an ignored file keeps the same one.

- `package.json` was never affected because it is hashed by its parsed JSON. The bug
  appeared only once a lockfile entered the comparison, and only on Windows.
- `git worktree add` shares the repository's config, so `core.autocrlf` set in a test repo
  applies to the preview worktree on macOS and Linux too. That makes it a cheap way to
  reproduce Windows checkout behaviour locally.
- Comparing checkouts means comparing what git would store, never raw bytes. Line-ending
  and clean filters make identical commits differ on disk.

## Keep doing
- Mutate each part of a carried-over change after merging it with main: code that main made
  redundant only shows up as a mutation that survives.

- Reproduce a CI-only failure with a test that fails on every OS (here, `core.autocrlf`
  in the test repo) before changing code.

## Open
- Fingerprint gaps that predate #922: a file over 4 MiB is hashed by its length only, and
  an unreadable file hashes the same on both sides. Both need their own PR.
- `process_parsed_segment` still follows `.npmrc` references from nested PM config files
  without the tracked gate. A git-ignored nested `.npmrc` that names a tracked file can
  still cause a false "checkout differs" prompt. This fails safe: the result is an extra
  prompt, not a missed one.
