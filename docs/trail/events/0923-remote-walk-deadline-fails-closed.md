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

## What we learned
- A score of 85 against an expected 101 looked like a scoring bug, not timing. It was both: a
  timeout path that fell back *below* the correct answer. A fail-closed fallback must score at
  least as high as reading the input in time could, or a slow machine lowers the risk.
- The two CI logs, failing and passing, were identical in runner image, git version and test
  slot. The difference was only the time one classification took on a loaded runner.
- A deadline check that sits behind loaders charged to the same deadline is unreachable on its
  own except through timing. Mutating it back in changed no test, which showed it was redundant.
- `cargo test --test a --test b` stops at the first failing binary. Mutation runs need
  `--no-fail-fast`, or the later binaries' results are silently missing.

## Keep doing
- A test that checks what a walk finds sets `with_walk_budget` (#326). A test of the timeout
  path sets it to zero and asserts the floor.

## Open
- `SYSTEM_GIT_CONFIG_PATHS` has no Windows path, so `insteadOf` rules in git's system config
  on Windows are not read. It gets its own PR.
- Four tests failed only under full-suite load on macOS and passed alone:
  - `tamma-workflows visual_verify::rev580r6::m1_per_turn_chat_timeout_and_remaining_seconds_in_prompt`
  - three tests in `tammad::macos_tmpdir_sanitize`
