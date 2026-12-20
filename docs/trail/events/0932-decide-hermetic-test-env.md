---
schema: 1
kind: pr
pr: 932
title: tamma-decide tests give the classifier their own environment (`host_disk::hermetic_env`)
date: 2026-12-20
session: f0438ece-016b-4fc4-af12-298421aa60f5
agent: claude-code
---

## What happened
The classifier reads the environment the agent's shell inherits. In
`normalize::assignment_is_local`, a script's own `T=1` is not local when the process
environment has `T`. That is the intended fail-closed rule, but the tests used short names
(`T`, `t`, `D`) and read the process they ran in. A CI job with `env: T: …` failed 17 tests
in 7 targets on every run: the lib (`a_loop_word_with_quotes_reads_back_inside_double_quotes`,
`environment_assignments_stay`, `mktemp_binds_a_scratch_path`), `gridcalc_v0154_classify` (8),
`review_pr320_escapes` (1), `roombook_v0148_classify` (3), `run_private_temp` (1),
`secret_scan_curl` (1) and `shell_reader_corpus` (1). On Windows `var_os` ignores case, so `T`
also hides `t`. The research had named 5 of the 7 targets; the baseline run with
`T=x t=y D=z` found the other two.

`host_disk::hermetic_env(&[(&str, &str)])` (test builds and `test-fixtures` only) installs a
thread-local list that `var_os`, `var` and `vars_os` answer from instead of the process. Guards
nest and restore on drop, and names match by the platform's rule. The shared fixtures hold one
(`Layout`, `Fixture`, `Run`). The normalize unit tests use local `split`/`flatten` wrappers that
shadow the `use super::*` imports, so all 17 direct `split` calls and `f`/`lb` are covered
without touching each test. `an_inherited_pipestatus_may_hold_a_path` no longer re-runs itself
with `pipestatus` in the real environment; it sets it through the guard.

Each of the 7 targets has `the_tests_read_the_same_with_short_names_set`. It reruns its own
binary (`--skip` itself) with `T`, `t` and `D` set. With the guard made a no-op, all 12 guard
and rerun tests fail.

## What we learned
- With every single letter `a`–`z` and `A`–`Z` exported, about 48 tests in at least 10 targets
  failed (`sure_cd`, `review_pr155_*`, `dial75_corpus`, …): tests use `x`, `f`, `n` and `i`
  everywhere. Guarding fixture by fixture does not scale. That is the reason for the follow-up:
  `MatchContext` carries the inherited environment, so classification is a pure function of
  its inputs and a test that gives no environment is hermetic by construction.
- A thread-local covers only its thread: the 40-nested-loops test spawns a thread, which works
  only because `f()` installs the guard itself.
- A test that re-execs itself is the way to put a variable in the real environment without
  `set_var`, which is unsafe across threads.

## Keep doing
- Run the whole package once with the offending variables exported before deciding the scope;
  it found 2 targets the research missed.
