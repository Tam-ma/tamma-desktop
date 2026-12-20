---
schema: 1
kind: pr
pr: 922
title: Visual verify compares only git-tracked files for "checkout differs" and checks head scripts before consent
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

## Keep doing
- Mutate each part of a carried-over change after merging it with main: code that main made
  redundant only shows up as a mutation that survives.

## Open
- `process_parsed_segment` still follows `.npmrc` references from nested PM config files
  without the tracked gate. A git-ignored nested `.npmrc` that names a tracked file can
  still cause a false "checkout differs" prompt. This fails safe: the result is an extra
  prompt, not a missed one.
