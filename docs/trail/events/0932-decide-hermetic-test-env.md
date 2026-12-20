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

`host_disk::hermetic_env` (and `hermetic_env_os` for names that are not UTF-8; test builds and
`test-fixtures` only) installs a thread-local list that `var_os`, `var` and `vars_os` answer
from instead of the process. Live guards form a stack: the newest one alive decides, and each
drop takes away only its own list, so guards may drop in any order. A name listed twice keeps
its last value in both lookups, and names match by the platform's rule. The shared fixtures
hold one (`Layout`, `Fixture`, `Run`, `Repo`). The normalize unit tests use local
`split`/`flatten` wrappers that shadow the `use super::*` imports, so all 17 direct `split`
calls and `f`/`lb` are covered without touching each test.

`env_floor` read `PG*`/`MYSQL*`, `KUBECONFIG`, `HOME`, `USERPROFILE` and `TAMMA_HOME` with
`std::env` directly, past both the guard and `host_disk::go_offline`; it reads them through
`host_disk` now. `tests/environment_labels.rs` sets them through the guard instead of a child
process; the test that pins the state root for the process moved to
`environment_labels_pinned.rs`, its own binary.

After the first review, CI ran the whole package at #932's first head with every single letter
`a`–`z` and `A`–`Z` exported: 9 tests in 5 more targets failed on Linux and macOS (7 on
Windows, where `a` and `A` are one name): `dial75_corpus`, `issue_591`, `review_pr155_round7`,
`roombook_v0151_classify` and `sure_cd`. The lib passed. These are guarded too. The rerun
helper now sets every single letter, and each of those targets plus `tabby_reader_inside_project`,
`shell_git_commit_push` and `review_pr625_escapes` (which already passed) has
`the_tests_read_the_same_with_short_names_set`, 15 in all with the lib's.

Mutations, each caught: a guard drop that pops the newest guard instead of its own (the
out-of-order test); no dedupe of a name listed twice (`vars_os` and `var_os` disagree);
`Ambient` reading `std::env` (the guard and offline tests); the label store's home from
`std::env` (`environment_labels` and the offline test); `is_some_and` in place of
`is_none_or` for a name that is not UTF-8; `sure_cd` without its guard (its rerun).

## What we learned
- The earlier estimate, about 48 tests in at least 10 targets, came from a partial local run on
  `main`, before these guards. Measure the scope on the branch, in CI, on all three systems.
- Guarding fixture by fixture still leaves the classifier reading whatever process runs it. The
  follow-up puts the inherited environment on `MatchContext`, so classification is a pure
  function of its inputs.
- A guard that restores what it saw on drop breaks when guards drop out of order; a stack of
  live guards keyed by id does not.
- An edit that replaced a block of tests by its first and last line dropped a test inserted
  between them; it showed only because the run's list was checked for each new test by name.
- A test that hides `PATH` assumes the runner has one; under `env -i` it fails. The guard's own
  tests set a variable in a child process and assert that one.
- A thread-local covers only its thread: the 40-nested-loops test spawns a thread, which works
  only because `f()` installs the guard itself.
- A test that re-execs itself is the way to put a variable in the real environment without
  `set_var`, which is unsafe across threads.
- Rerun timing in CI (seconds, Linux / macOS / Windows): the lib's 30 / 13 / 45,
  `shell_reader_corpus` 14 / 9 / 48, `gridcalc_v0154_classify` 7 / 6 / 26, the others under
  11. The dial75 rerun replays the corpus (94 s on Windows), so it gets the corpus test's ten
  periods in `.config/nextest.toml`.

## Keep doing
- Run the whole package once with the offending variables exported before deciding the scope;
  it found 2 targets the research missed, and the all-letters run found 5 more.
