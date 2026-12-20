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
programs check, `GIT_*` for tracked listings, curlrc/wgetrc, `RIPGREP_CONFIG_PATH`, git's url
rules and git hooks. The #932 thread-local is gone from the classifier's fixtures.

- A context that was given no environment does not know it (`InheritedEnv::unknown()`, the
  default): every name may be inherited and every value read fails closed. Tests and the SaaS
  shell reader say `InheritedEnv::empty_known()` when they mean "nothing is inherited".
- The desktop records the agent's environment on each turn, next to `XDG_CONFIG_HOME`
  (`TurnExecutionContext::record_inherited_env`, read through `ReadPolicy::shell_env()`): each
  name's launch value (or its absence, as the launch is known) and tammad's own value. A name in
  either counts as set, so a script's own `T=1` stays fail-closed; a rule that reads a value
  weighs every candidate and keeps the riskiest. A policy no launch recorded an environment for
  reads tammad's, once (`ProcessEnvMemo`).
- A name the line removes is not inherited by the command (from the #926 review): `env -i`
  clears every one (and the line's earlier `NAME=val`), `env -u NAME` and `unset NAME` clear
  that one. `unset` counts only where it surely ran in the command's shell: a line of plain
  commands joined by `;` or `&&`, with no group, subshell, pipe, background or condition. A
  `NAME=val` after the clearing is read again.
- On Windows a name matches in any case: `InheritedEnv`, the inherited programs check,
  `GIT_*` and the test guard fold names with the same per-character Unicode uppercase.
- #932's test guard (`host_disk::hermetic_env`) stays for what still reads the process:
  `env_floor`, `MatchContext::default`'s home and config folders, and
  `InheritedEnv::of_this_process`. The classifier's fixtures no longer need it, so their guards
  are gone, including the 5 targets #932 added (`dial75_corpus`, `issue_591`,
  `review_pr155_round7`, `roombook_v0151_classify`, `sure_cd`); their reruns with every single
  letter set still pass. `host_disk::var` had no caller left and is removed.
- `env_read_sites` fails on a `std::env` read in `tamma-decide`'s code outside `host_disk`, so
  the next one cannot bypass the context or the guard.
- Code that has no turn reads tammad's environment explicitly, as before (TAM-127 lists it).
- `InheritedEnv`'s `Debug` prints names only: the launch environment holds API keys.

Shepherd rulings on the review of this PR:
1. Presence checks use the union of the launch and tammad's environment. Value rules weigh each
   candidate (the launch's value, or its absence when the launch lacks the name, and tammad's)
   and keep the riskiest: with `GIT_CONFIG_GLOBAL=/dev/null` only in tammad's environment,
   `~/.gitconfig` is still read for the launch.
2. The default environment is unknown: presence answers "may be inherited", value reads fail
   closed; tests and the shell reader say `empty_known()`.
3. Names fold case on Windows in the inherited programs check and `GIT_*`.
4. A value that is not UTF-8 (`GIT_CONFIG_PARAMETERS=\xff`) fails closed.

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
- The every-letter sweep covered `tamma-decide`'s tests only. The context's environment also
  reaches `tamma-providers`, `tamma-workflows` and `tammad`; those are covered by a test per
  path that builds a context (each approvals path, the turn's refresh and shell folders, the
  hub's record call, hooks and check commands), not by a sweep.

- The matcher's own `cd` tracking never read an inherited `CDPATH`, on main either: only the
  shell reader did, so `cd sub && …` was placed in the project while the shell may enter
  `$CDPATH/sub`. It found this once the rule's test classified with the command map:
  `classify_call` without one reads every line as `shell.run`, so the test compared 85 with 85
  and could not see any rule.
- `env -i`/`env -u` on a git command that reaches a remote is already 101 whatever the
  environment, so their removal is tested part by part, on the rule that reads the variable.

## Keep doing
- Classify with the command map in a rule's test, and check the two sides differ before
  trusting either level.
- Mutation-check each new test against the old code: the first version of the map test passed
  with the bug restored.

## Open
- TAM-127 (https://linear.app/hamzalabs/issue/TAM-127): `env_access`/`shell_reach`,
  `shell_git_guard`, `local_service`, the workflows hook scanner and `test_command.rs` read
  tammad's environment because no turn is in scope; they should take the turn's.
- Conservative by design (shepherd ruling): `assignment_is_local` and the tracked-files listing
  do not see an earlier `unset`/`env -u` on the line, and `export -n NAME` is not read. Both can
  only make Tamma more cautious.
