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
  commands with no group, subshell, pipe, `||`, background or condition. An unconditional
  `unset` (first, or after `;`) covers every later part; one reached through `&&` covers only
  the parts chained after it by `&&`, up to the next `;`. A `readonly`, `declare`, `typeset`,
  `local`, `enable`, `builtin` or `command` as any word of any part drops every removal (the
  variable may be read-only, or `unset` turned off). A `NAME=val` or `export NAME=…` after the
  clearing is read again, and a later part that may set a variable by a name the line doesn't
  spell (the normalizer's `FOLDER_OPAQUE` commands, `export` of a name that isn't literal,
  `printf -v`) ends every removal. A line with a `bash -c '…'` the normalizer flattened in place
  (`Flat::nested_shell`) removes nothing: the `unset` ran in a shell of its own. `eval` runs in
  this shell, so its `unset` still counts.
- On Windows a name matches in any case: `InheritedEnv`, the inherited programs check,
  `GIT_*` and the test guard fold names with the same per-character Unicode uppercase. Names
  that fold to the same key keep every spelling and value, and a rule weighs them all. A line's
  `git_config_global=/x` may override `GIT_CONFIG_GLOBAL`, so its value is weighed with the
  inherited ones; only the exact spelling replaces them. A removal (`env -u`, `unset`) takes
  only the exact spelling, so `unset git_dir` leaves an inherited `GIT_DIR` in place.
- #932's test guard (`host_disk::hermetic_env`) stays for what still reads the process:
  `env_floor`, `MatchContext::default`'s home and config folders, and
  `InheritedEnv::of_this_process`. The classifier's fixtures no longer need it, so their guards
  are gone, including the 5 targets #932 added (`dial75_corpus`, `issue_591`,
  `review_pr155_round7`, `roombook_v0151_classify`, `sure_cd`); their reruns with every single
  letter set still pass. `host_disk::var` had no caller left and is removed.
- `env_read_sites` fails on a `std::env` read in `tamma-decide`'s code outside `host_disk`, so
  the next one cannot bypass the context or the guard.
- The shell commit/push guard (`shell_git_guard`) takes the turn's recorded environment, and a
  `GIT_…` variable in it that may name another repository, index or config (anything but the
  author, editor, pager, askpass and lock names) fails the commit or push closed. Before, the
  guard never looked at an inherited `GIT_DIR`. The default turn environment doesn't block an
  ordinary commit or push: the launcher passes no `GIT_…` name through (`GIT_EXEC_PATH`,
  `GIT_SSH_COMMAND` and `GIT_ASKPASS` in `launch_env.rs` are names an account may not set, not
  a pass-through) and sets only `GIT_PAGER`; a desktop started the default way has none. Only a
  `GIT_…` name in tammad's own environment (started from a shell that exports one) reaches the
  union and blocks. The guard and the tracked listing share `tracked::GIT_ENV_HARMLESS`.
- Other code that has no turn reads tammad's environment explicitly, as before (TAM-127 lists
  it).
- `env_read_sites` also finds a read imported by name (`use std::env::{var_os}`,
  `use std::env::*`, the module under another name) and the bare calls after it, and skips
  braces inside strings and chars when it drops a `#[cfg(test)]` module.
- An inherited `CDPATH` pins `cd` outside only for a bare relative folder: `cd .`, `./x` and
  `../x` go where they say, as the normalizer reads them.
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

Shepherd rulings on the re-review at `e1b77291a`:
5. A skipped `unset` removes nothing: a removal reaches a later part only through `;` (the
   `unset` itself unconditional) or, through `&&`, the parts chained after it up to the next
   `;`.
6. `readonly`, `declare -r`, `typeset -r`, `local -r` or `enable` earlier in the line drops
   every removal.
7. On Windows a removal matches the exact name only; override and presence fold case and weigh
   every candidate. This reverses an expectation of the first round: `without(["GIT_DIR"])`
   now leaves `git_dir` set.
8. The commit/push guard reads the turn's environment (TAM-127, in part).
9. The shared harmless list takes named output-only and transport-only variables so a
   terminal with tracing or a company CA can still commit: `GIT_TRACE`, `GIT_TRACE2`, the
   `GIT_TRACE_…`/`GIT_TRACE2_…` families, `GIT_CURL_VERBOSE`, `GIT_SSL_CAINFO`,
   `GIT_SSL_CAPATH` and `GIT_LFS_…`. `GIT_SSL_NO_VERIFY`, `GIT_SSL_CERT` and `GIT_SSL_KEY` stay
   fail-closed. A family matches only with its trailing `_`, so `GIT_TRACEX_DIR` still blocks.
   `GIT_LFS_…` is four named variables, not a family: git-lfs runs as a filter program.
10. On the re-check at `75d8fde28`: a nested shell's `unset` removes nothing; the drop list is
    read on every word; an indirect setter after an `unset` ends every removal.
11. `GIT_SSH` is refused as an account's variable, like `GIT_SSH_COMMAND`. `GIT_EDITOR` and
    `GIT_SEQUENCE_EDITOR` stay allowed.
12. Review at `169d2c86f` (shepherd rulings): `home_tainted` stays out of the global git config
    cache key. Today it changes no level there: a global config that fails closed only lowers
    a remote to inside or local, never raises it to outside. TAM-133's fix adds it. The
    part-by-part pass reads each part without what an earlier `unset` surely removed, by the
    whole-command pass's rule; its repeat cache keys on that too. An `eval` of more than plain
    commands counts as a shell of its own for `unset`. The part levels are read on their own
    (the read lowering in `approvals`, `test_command`'s acceptance), so the parts are trusted
    only for a line in the simple subset with no shell flattened into it: that invariant is the
    guard. The Codex read check's no-live-policy fallback is built by
    `codex_read_fallback_policy`; a gate test shows the gate reads the turn's recorded
    environment (a name the line sets for itself is local only while the shell doesn't inherit
    it), with a positive control one level down on the policy itself. A held call whose decision
    could not be read or saved is denied with its denial written; when the store refuses that
    write too, the WARN says so (before, it was denied with no row and no log).
    `tool_allowlist::classify` and `is_pure_read_codex_shell` had no caller and are gone.
13. Cross-model security review caught three `unset`/`eval` bypasses, all fixed:
    - Flattened `eval` inside a conditional or nested context (`sep != ";" || self.cond > 0`)
      sets `Flat::nested_shell = true`, so `false && eval 'unset GIT_CONFIG_GLOBAL'; git fetch gl`
      cannot drop its `&&` separator and act as an unconditional `unset`.
    - `names_surely_unset_before`'s line-wide drop list now includes `source`, `.`, `eval`,
      `alias`, `shopt`, and `trap` so opaque shell-state commands before `unset` cannot mark a
      variable read-only or override `unset`, and `sets_unspelled` treats `printf` format
      specifiers (`%n`), `getopts`, and `let` as indirect variable setters.
    - `rc_env_paths` (`CURL_HOME`, `WGETRC`) and `git_config_files_for_env` (`XDG_CONFIG_HOME`)
      check `env.candidates(name)?` first (so `InheritedEnv::unknown()` stays fail-closed even
      when `HOME`/`USERPROFILE` are unset) and only skip those variables when `shell_homes` is
      non-empty and differs from `home_dir`, so `unset HOME` / `env -u HOME` never hides them.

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
- The first `unset` rule removed the name for every later part once the line ran in one shell,
  so `false && unset X; git …` lost `X` although the `unset` never ran. Running in one shell is
  not enough: each separator between the `unset` and the command must guarantee it ran.

- The normalizer flattens `bash -c 'unset X'; git …` into `unset X ; git …`, which passed
  every check made on the flat text. A pass that reads the flat parts needs to know which of
  them ran in another shell; the original text alone doesn't say where a part came from.
- `GIT_SSH` was not `FORBIDDEN_EXACT` though `GIT_SSH_COMMAND`, the same power, was: an
  account could name the program git runs for ssh. It is now (shepherd ruling 11).
  `GIT_EDITOR` and `GIT_SEQUENCE_EDITOR` stay an account's to set: a person chose that editor,
  an agent's turn can't use one, and neither chooses the repository, index, work tree or
  config.
- Read a list's role before reasoning from it: `FORBIDDEN_EXACT` in `launch_env.rs` names
  what an account override may not set, which looked like a pass-through list in review.

- Two tests failed only on Windows, both test bugs. A shell line that embeds a run-time path
  must quote it (`shlex::try_quote`): unquoted, `C:\Users\…` loses its backslashes, as a POSIX
  shell or Git Bash reads it, and Tamma reads it the same way. And `/dev/null` is no file
  there: Tamma can't place it, so the rule fails closed, stricter than Git for Windows, which
  reads it as `NUL`. A test that means "an empty config" makes an empty file.

- Merging #860 (step tool allowlists) had one text conflict and several faults git could not
  show. Its held-call commit guard and its one-pass in-scope check called functions that now
  take an environment (compile errors). Two more compiled and were silently weaker: a Tamma AI
  step's approvals never got the environment the hub launches its agent with (the hub recorded
  it in a slot nothing read, so `ReadPolicy::shell_env()` there meant tammad's own), and the
  Codex read check for a turn with no policy of its own had the same gap. Both now read the
  launch's. After merging a change to a function's signature, also look for places that build
  the value with `..Default::default()`: the compiler can't name those.
- git's url rules were cached once per classification, which was right while every command read
  one process environment. With `unset` judged part by part, the first fetch of
  `false && unset GIT_CONFIG_GLOBAL && git fetch gl; git fetch gl` filled the cache without the
  variable and the second, which still inherits it, was scored on that. The cached rules are now
  used only for the same environment and folder. When an input becomes per-command, look at every
  cache that outlives one command.
- Three tests this PR added had never run before review: `cargo test --workspace` stops at the
  first failing test binary, so on Linux nothing after `tamma-decide` ran. Each failed for its
  own reason once it ran: a program from a variable is not read as git, a long uppercase name
  is never local, and a variable the line never assigns (`cat "${T}README.md"`) is never a pure
  read, whatever the environment. The last was first blamed on the gate's 15 ms walk budget
  (#991); running it locally showed it fails every time. When a run stops early, list what it
  never reached before calling the rest green, and run a failure before naming its cause.
- That fix exposed a second reader of the line's environment: the part-by-part pass read every
  part with the line's environment, so `unset GIT_CONFIG_GLOBAL; git fetch gl` was 85 in the
  whole-command pass and raised to 101 by its fetch part (`fs.write.outside`, matched by
  fallback). The old one-slot cache hid it by reusing the rules read without the variable. A
  per-command input must reach every pass that reads the command, not only the first.
- Flattening drops structure: an `eval` of a compound script loses its brackets and keywords
  once flattened, so the `unset` rule now treats such an `eval` as a nested shell. Found while
  asking whether a guard on the joined text could ever fire. A rule that reads flattened parts
  must know what the flattening threw away, and "the parts only raise the level" was not true:
  other code decides from the part levels.
- A held `git commit` is refused by the rules (101) before the commit guard is asked, so a test
  that only sends one passes with the guard broken. `held_inherited_env` starts past the rules
  (an answer worked out beforehand, a recorded allow) and keeps a control that is allowed.

- The mutation run at `9061d9d30` (25 mutations, one per rule this PR adds) turned a test red
  every time, after the rounds that were checked by compiling only: baseline 858/858 in
  tamma-decide and 30/30 in the providers tests this PR touches.

## Keep doing
- Classify with the command map in a rule's test, and check the two sides differ before
  trusting either level.
- Mutation-check each new test against the old code: the first version of the map test passed
  with the bug restored.

## Open
- TAM-127 (https://linear.app/hamzalabs/issue/TAM-127), in part: `shell_git_guard` now takes
  the turn's environment. `env_access`/`shell_reach`, `local_service`, the workflows hook
  scanner and `test_command.rs` still read tammad's because no turn is in scope.
- #950 (https://github.com/Tam-ma/tamma-desktop/issues/950): the env floor (`env_floor`,
  `floor_env`) still reads tammad's environment through `host_disk`, and `ReaderPolicy` uses
  `empty_known()` for a shell on another computer.
- Conservative by design (shepherd ruling): `assignment_is_local` and the tracked-files listing
  do not see an earlier `unset`/`env -u` on the line, and `export -n NAME` is not read. Both can
  only make Tamma more cautious. On Windows a removal (`env -u`, `unset`) takes the exact
  spelling only, so `unset git_dir` leaves an inherited `GIT_DIR` weighed (item 7 above).
- TAM-133 (https://linear.app/hamzalabs/issue/TAM-133): after `HOME=` on a line, git's global
  config is still read from the real home (`git_config_files_for_env` ignores `home_tainted`).
- Intended: the verify gate's `check_policy` reads tammad's environment. A check runs from an
  emptied environment that gets back only some of tammad's variables, so tammad's set holds all
  the check could inherit and can only over-ask.
