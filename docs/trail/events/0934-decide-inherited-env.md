---
schema: 1
kind: pr
pr: 934
title: tamma-decide classifies with the inherited environment `MatchContext` carries
date: 2026-12-20
session: f0438ece-016b-4fc4-af12-298421aa60f5
agent: claude-code
---

## What happened
#932 gave the tests that broke with `T`, `t` or `D` exported their own environment through a
test-only thread-local. With every single letter `a`–`z` and `A`–`Z` exported, about 48 tests in
at least 10 targets still failed: guarding fixture by fixture does not scale, and the classifier
read the environment of whatever process ran it (tammad, a test, the SaaS reader).

`MatchContext` now carries `inherited_env` (`InheritedEnv`, set with `with_inherited_env`), and
every ambient lookup the classifier made reads it: `assignment_is_local`, `CDPATH`, the inherited
programs check, `GIT_*` for tracked listings, curlrc/wgetrc, `RIPGREP_CONFIG_PATH` and git hooks.
A context with no env inherits nothing, so a test that gives none is hermetic by construction.
The #932 thread-local is gone.

- The desktop records the union of the agent's launch environment and tammad's own on each turn,
  next to `XDG_CONFIG_HOME` (`TurnExecutionContext::record_inherited_env`, read through
  `ReadPolicy::shell_env()`): a name in either still counts as inherited, so a script's own
  `T=1` stays fail-closed.
- The SaaS shell reader gives none; it read none before either, because it runs offline.
- #932's test guard (`host_disk::hermetic_env`) stays for what still reads the process:
  `env_floor`, `MatchContext::default`'s home and config folders, and
  `InheritedEnv::of_this_process`. The classifier's fixtures no longer need it, so their guards
  are gone, including the 5 targets #932 added (`dial75_corpus`, `issue_591`,
  `review_pr155_round7`, `roombook_v0151_classify`, `sure_cd`); their reruns with every single
  letter set still pass. `host_disk::var` had no caller left and is removed.
- Code that has no turn reads tammad's environment explicitly, as before (TAM-127 lists it).
- `InheritedEnv`'s `Debug` prints names only: the launch environment holds API keys.

## What we learned
- The map's own examples were checked against tammad's environment. With `line` set, the
  built-in `read.line` form failed its example `read -r line` and was dropped from the map
  without an error: a failing example drops the one form, by design. The test asserts
  `dropped_forms()` is empty; asserting only that the map loads passed with the bug in place.
- `tabby_reader_inside_project` re-ran itself with each `GIT_…` variable in the real
  environment. With the env an input, it passes each one to the context instead, without a child
  process.

- With `assignment_is_local` reading the process again, 12 of the 15 reruns fail: every target
  that failed before #932, now held only by the context's environment.

## Keep doing
- Mutation-check each new test against the old code: the first version of the map test passed
  with the bug restored.

## Open
- TAM-127 (https://linear.app/hamzalabs/issue/TAM-127): `env_access`/`shell_reach`,
  `shell_git_guard`, `local_service`, the workflows hook scanner and `test_command.rs` read
  tammad's environment because no turn is in scope; they should take the turn's.
