---
schema: 1
kind: pr
pr: 1012
title: The run says what a check that ran out of time does: refuse, retry or hold
date: 2026-12-20
session: e786624e-e9a4-4183-847f-ed2299699a14
agent: claude-code
---

## What happened
Part 2 of #1008. A run's `tool_checks.on_time_out` (default `refuse`) says what happens to a
call refused only because a check ran out of time. `retry` classifies the call again with
the matcher's full budget, and its verdict stands. `hold` does the same retry first. Only
if the retry also runs out of time does the call go to a person, and never as a write on a
step that does not write. Refusals where time is why are recorded with the check
(`DECISION.MADE`, `outOfTime`). The step's own calls go to a person through the held-call
recorder, so the ask and the answer both carry `outOfTime`. They are marked
`outsideAllowlist: false` and routed in the project's agent channel, as a cloud action's ask
was.

## What we learned
- Holding before retrying asks a person about a call a second look would have settled.
  Retry first; ask only when time is still why.
- When a step's own call moves onto a different recorder (from the cloud-action ask to the
  held-call one), list every side effect of the old one. The agent-channel `decision.route`
  message would have been lost silently.
- "Time is why" has to be one function ([`time_is_why`]) used by the refusal text, the
  record and the hold. Separate copies drifted: the hold skipped a secret entry that the
  refusal caught.
- A test-only matcher budget (`ReadPolicy::walk_budget`, test fixtures only) makes "the
  retry runs out too" and "the retry finishes" deterministic, with no load or sleep.
- A test budget has to reach every matcher context a classification builds. The shell
  context took only the gate's cap, so a "no time at all" budget still let the retry finish.
  One helper (`limit_walks`) now sets both.
- Routing an ask that the recorder already audited must name that audit, not emit its own.
  Otherwise one hold writes two escalation rows.
- Retry only when time alone refuses, and only when the first try had less than the full
  budget. A rule or secret refusal doesn't need a second look.
- A late check often leaves only `unknown` (`UNKNOWN_ACTION`, level 101), which is not
  `is_unknown()`, but not always: a late `chmod -R -L` still names its write. A hold has to
  put a late read as the read it is (`fs.read`); otherwise the held recorder refuses
  `unknown` with no card.
- On a step that doesn't write, a floor that lists write names misses what the late check
  can't name (`shell.run`, git fallbacks, `unknown`), and even allowing `fs.read.*` fails
  because a late shell link walk (`fs.read.outside`, 90) outranks a write or delete in the
  same command (`rm a && ls -LR big`, `ls -LR big > out`, `find -L big -delete`). Allow only
  native file-read, search, and listing tools (`reads_files_only`) to be held on read-only
  steps.
- A card put to a person says what the call acts on: a held search shows its pattern and
  where, as a command's card shows the command. Its fallback text must not call a step's own
  tool "outside its allowed tools".
- Deadlines are read by the link walk, the folder walk, the git config and refs reads, and the
  git index scan.
- Pick a test input that really reaches the route. `sed -i` and `rm -rf` never run out of
  time; only commands that follow links through a folder do. The old inputs tested a
  precondition that never held.
- A test answering a card for a dry run races the run's own end, because answering drives
  the run. Keep the run live with a drive that changes nothing, and assert that it does.

## Keep doing
Keep the policy (what to do on a time-out) in the run's flow parameters, and keep the floors
(secret, rule, environment floor, write on a read-only step) in code. The 15 ms gate share
is #1017.
