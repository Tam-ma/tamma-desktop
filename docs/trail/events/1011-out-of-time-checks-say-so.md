---
schema: 1
kind: pr
pr: 1011
title: A check that runs out of time says so, and the step's refusal names it
date: 2026-12-20
session: e786624e-e9a4-4183-847f-ed2299699a14
agent: claude-code
---

## What happened
`feature_e2e` failed when the implement step's `git diff --check` was refused as "Outside the
approved project worktree or commands." Under load the matcher's git index scan reached the
gate's 15 ms walk deadline and failed closed, so the read became `shell.run` (85), out of
scope. The refusal then classified again with its own time and fell through to the generic
text. The matcher now records which check stopped (`OutOfTime`), only where the deadline is
why (a real `.env` in the index or an `[include]` fails closed without blaming time),
`Classified` carries it, and the refusal says time ran out, from the classification that
refused. Part 1 of #1008.

## What we learned
- A walk deadline shared across one classification turns load into a fail-closed answer that
  looks like a property of the call. Report time-outs as their own fact.
- Each classification gets a fresh `PathEvalState`; a per-request fact must live on something
  the clones share.
- A refusal message computed by a second classification can disagree with the decision. Pass
  the refusing classification. (The changed-check, rules and floor lookups in `refusal_reason`
  still make their own checks; only the out-of-time verdict is sure to be the decision's.)
- Report a time-out only where the clock is why a check stopped: inferring it afterwards from
  "failed closed and the deadline has passed" blames time for real refusals.
- Time is the reason only when nothing else refuses the call (no secret, changed check, rule,
  floor or refused entry). Checking time first hid real refusals and told the agent to try a
  secret read again.
- A compound command whose earlier segment times out (`unknown`, 101) before a secret read
  (`fs.read.secrets`, 101) must still break the tie in favour of `fs.read.secrets` and check
  `action.parts` in `refusal()` / `held_refusal_message()`, and `refusal()` clears an expired
  `walk_deadline` / `walk_cap` before `check_review` and `floor_holds` so a timed-out pinned
  check or evidence read is not misreported as changed files or a rules floor refusal.
- A zero cap fires only a check's entry test. A loop's own time-out needs a deadline that
  passes at a chosen check (`with_walk_deadline_after_checks`, test fixtures only); with it,
  the index scan's extension loop turned out to report time as a possible secret.
- Read every "refused anyway" lookup once and derive both the reason and "time is why" from
  that one pass (`refusal`). Two copies of the order drift, and two lookups under load can
  disagree.
- Check an action id against the catalog before matching it: `fs.write.secrets` doesn't
  exist (a `Write` to `.env` is `fs.read.secrets`), so a branch for it never runs.

## Keep doing
Test time-outs with a deadline the test controls (a zero cap, or one that passes after a set
number of checks), never with load or sleeps.
