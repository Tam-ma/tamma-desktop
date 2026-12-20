---
schema: 1
kind: pr
pr: 923
title: An unreadable or late remote config scores as outside the project (101), not 85
date: 2026-12-20
session: 4349cc90-abe9-410f-9013-d4ea8a4e1659
agent: claude-code
---

## What happened
Main's Windows full-workspace job (run 50568038613) failed round 12's L1 test: `git fetch --all`
got `shell.run (85)` where 101 was expected. When a classification's shared 150 ms walk
deadline passed, `evaluate_configured_remote_url_risk` fell back to `InsideProjectOrLocal`
(85). It did so both for a config read that failed closed and at the deadline check before the
first remote of the `--all` walk. Only `--all` and plain fetch reach that check, which is why
only `git fetch --all` failed. Both fallbacks now score `OutsideProject` (101), as the offline
path already did. The in-walk check is removed because the loaders already stop at the same
deadline.

Loops on the failing commit never reproduced it:
- macOS: 300 isolated runs, 1,021 runs under concurrent nextest load, plus full-binary runs.
- Linux and Windows CI (scratch PR #921): 200 isolated runs each.

`with_walk_budget(Duration::ZERO)` reproduces it every time.

After the merge with #926 and #934, the shepherd ruled that a test failing because a config read
was late shows the defect itself, not a slow runner, so no test gets a 600 s budget for it. Git's
config files (and the files they include) and `packed-refs` are now read with no clock at all.
Size and work caps bound the read instead:
- 1 MiB per file and 4 MiB per read across every file it includes (`MAX_GIT_CONFIG_READ_BYTES`);
- 10,000 entries (remotes, `url`/`pushurl` values, rewrite rules and include paths);
- 1,000,000 `gitdir:` matching steps per read (`MAX_GIT_CONFIG_MATCH_STEPS`), each `includeIf`
  header and each step of the wildmatch counting one;
- 4 MiB for `packed-refs`.
Past a cap the read fails closed (101). A slow disk or a busy machine now gets the same answer as
a fast one: round 12's L1 checks run again with a zero walk budget and must give the same levels.
The tests that read only configs lost their 600 s budgets; the ones that also scan the git index
or walk folders keep theirs until those reads lose their clock too (the index scan PR, #991).

## What we learned
- A score of 85 against an expected 101 looked like a scoring bug, not timing. It was both: a
  timeout path that fell back *below* the correct answer. A fail-closed fallback must score at
  least as high as reading the input in time could, or a slow machine lowers the risk.
- The two CI logs, failing and passing, were identical in runner image, git version and test
  slot. The difference was only the time one classification took on a loaded runner.
- The in-walk deadline check was redundant for the result: once the deadline passes, the
  loaders charged to it fail closed first, so putting the check back changed no test. It was
  not redundant for time: it was the only bound on walking a remote's URLs. The parser now
  counts every `url` and `pushurl` toward `MAX_GIT_CONFIG_ENTRIES` (10k), so the cap bounds the
  walk without timing. Before, 100k `url =` lines under one remote passed the cap. The count
  runs across every file read into the same tables (`config` and a linked worktree's
  `config.worktree`), and tests pin it at exactly 10,000 (walked) and 10,001 (101), for both
  `url` and `pushurl`.
- The same flake class was latent in sibling tests. With the default walk budget forced to 0
  (`TAMMA_TEST_WALK_BUDGET_MS=0`), 45 of 808 tamma-decide tests failed. The variable is read
  only with the `test-fixtures` feature, which crates turn on only in dev-dependencies, and a
  value that isn't a whole number of milliseconds panics rather than quietly testing at the
  default. A CI step checks the library without the feature, and fails if a no-dev build turns
  it on; a positive control (the same query with dev-dependencies must show the feature) keeps
  that check from passing blind. The review-round tests 9 to 15 now give their walks 600 s,
  and CI runs them at 0 ms so a new one fails on every run, not only on a slow runner.
- `cargo test --test a --test b` stops at the first failing binary. Mutation runs need
  `--no-fail-fast`, or the later binaries' results are silently missing.
- A Windows run found fixture paths put unquoted into command lines: a shell reads each `\` as
  an escape, so the tests checked another path. They are single-quoted now. It also found
  `GIT_CONFIG_GLOBAL=/dev/null` failing closed there: git for Windows opens it as `nul`, an empty
  config, so it is kept as written.
- Merging #926 (includes followed) and #934 (inherited environment): the url count was summed
  once per file, so a file that includes others would not have counted theirs. The count is now
  kept with the include state, across every file of one read, and tested at the cap. An include
  Tamma can't follow is a config it can't read, so it scores 101 like the others.
- A deadline as a bound on work makes the answer depend on the machine. Where the input has a
  size, a cap on the size (and on the work per byte, here the match steps) bounds the time just
  as well and gives the same answer everywhere.

## Keep doing
- A read that can be bounded by its size has no clock. A test of it runs once with a zero walk
  budget and asserts the same answers as with time to spare.

## Open
- With the default budget at 0, 28 more tamma-decide tests outside rounds 9 to 15 still fail:
  matcher_operands, rounds 5 and 8, shell_git_commit_push, review_pr320_escapes,
  review_pr625_escapes, gridcalc_v0154_classify, read_root_original_checkout, issue_591,
  pr675_review, tabby_reader_inside_project, command_map_entries and command_map_bench. They
  need the same budget and a place in the CI guard, in a follow-up PR: #929.
- `SYSTEM_GIT_CONFIG_PATHS` has no Windows path, so `insteadOf` rules in git's system config
  on Windows are not read. It gets its own PR.
- Four tests failed only under full-suite load on macOS and passed alone:
  - `tamma-workflows visual_verify::rev580r6::m1_per_turn_chat_timeout_and_remaining_seconds_in_prompt`
  - three tests in `tammad::macos_tmpdir_sanitize`
