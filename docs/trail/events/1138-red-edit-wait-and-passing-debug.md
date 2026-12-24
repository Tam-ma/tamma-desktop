---
schema: 1
kind: pr
pr: 1138
title: A reply blocked by Tamma's red-edit refusal goes to the red-edit decision; no debug run with nothing failing
date: 2026-12-23
agent: claude-code
---

## What happened
In benchmark run `cod-01a2a395` (one session), Tamma refused two attempts that passed 40/40
as `red_tests_edited`. The third attempt reported `blocked` with the missing tool "read
access to Tamma's red-test record", and that opened a missing-tool card. The Orchestrator
answered `proceed`, which only skips checks the agent runs, so Tamma's comparison refused
twice more. A `failed` reply then cleared the edit, because `revise()` keeps it only for
`red_tests_edited`. The run went to a debug hunt (`dbg-01a2a39f`, 17 turns, about $9) with
nothing failing.

Now a blocked or failed green or session reply keeps the edit standing when the suite passed
with it, and the run asks for the red-edit decision. On that card `proceed` is refused with
its reason.

The owner then ruled that refusals never trigger debug, only bugs do. Green's budget now
counts measured failures on their own (`measured_failures`): attempts whose tests Tamma ran
itself at green, the session or verify and saw fail, recorded as `tests_not_passing`. Only a
full budget of those starts debugging, and the hand-off is given only them. Every other code
is a refusal and goes to its own decision: the red-edit card, the same-result question
(`debug::MAX_SAME_RESULTS`), or the `MAX_STEPS`/`MAX_WORK_MS` backstop. A failure the agent
reports without Tamma's run is `needs_revision`. The old non-debuggable escalation and the
passing-run floor could no longer be reached, so they are deleted.

The server's list for tamma #873 settled what counts toward debugging and what doesn't.
- Measured failures:
  - `tests_not_passing`: Tamma's own test run failed, whatever the reply status.
  - `check_failed` (recorded as `verify:check_failed`): verify reported a check other than
    lint failed. The debug record names the failed items.
- Refusals: every other result except a stopped turn. Refusals now have their own count, the
  same `max_green_attempts` (3), for any mix, with no waves on green's budget. When the count
  is spent, the run opens the red-edit card if the edit stands. Otherwise it waits on
  `retries_exhausted`.
- `lint_failed`: verify failed only on lint. It goes back to green to be fixed.
- A decision on the red-test edit (approve or restore) clears the refusals and leaves the
  measured failures, as tamma #876 does.
- Approving accepts the change to the tests, not the reply. If the reply was blocked, failed,
  asked for a revision or lacked evidence, green runs again after the review, held to the
  approved tests and told what is still open. A blocked green with the edit standing is asked
  at once.
- Blocked is asked at once and spends no count.
- `tests_measured` is now kept in the saved receipt. A resumed advance had read measured
  failures as refusals.
- Brain gets `tests_passed` only when Tamma ran the tests itself.

## What we learned
- A free-text "missing tool" can name Tamma's own check. When the agent is blocked, look at
  what Tamma refused first, before reading the reply's words.
- An answer to a card it was not made for must be refused with the reason. Here the answer
  was accepted and changed nothing Tamma checks.
- Choosing by "dominant failure code" counted `red_tests_edited` as debuggable. Whether
  anything failed is the measurement's call, not the failure codes'. Keep refusals and
  measured failures apart from the start, so no list of codes decides it.
- A `skip_serializing` field that a decision depends on is lost on resume. Keep it on the
  saved copy and clear it only on the wire.
- Five end-to-end fixtures reached debugging or an escalation only through refusals or
  replies that failed with nothing measured (silent red-test edits, unscripted greens).
  Rewritten so Tamma's own runs fail. Where two debug rounds must differ, the middle wave
  passes its tests but fails a verify check (`verify:check_failed`). A wave right after it
  writes other code, since the cached passing run would otherwise answer for it.
- One-session verify is Tamma's own run, and its failing build was already a measured
  `build` check. A build command that could not start was recorded the same way, so it
  counted toward debugging. It now records no check and is a refusal.
- The same result right after the person's answer used to end the coding run
  (`same_result_after_answer`). Now it asks again at once, spends no attempt, and the
  run goes on from the next answer (tamma #873). With an unexplained red-test edit
  standing, it asks the red-test card instead. The debug run's own copy still ends it.
- Tamma records an `n/a` it did not accept as a failed item, which made it read as a
  measured verify failure. It is a refusal of the claim, so verify runs again for its
  evidence. Tell a failed item apart by who failed it, not by its status alone.
  The first fix matched the note's opening words in the item's evidence. The driver stores
  evidence as a `sha256:` reference, so a real run never matched, and the unit test passed
  only because it set raw text. The receipt now names those items in `na_refused`, which is
  local-only and stripped from the wire. Build policy-test receipts the way the driver
  records them.
- A restore answer did not mark its result as answered, so an unexplained edit right after
  it took three more refusals to reach the card again. The restore now arms
  `answered_result` with `red_tests_edited`, and the attempt right after it asks the card
  again at once, with no attempt spent (tamma #873). The debug run's own copy of the rule
  still ends that run, which keeps the pinned tabby fix.
- On Tamma AI, a refused `n/a` went out as `failed`, which engine 21 counts as a measured
  verify failure. `wire_receipt` now sends it as `n/a` with empty evidence, which the
  engine reads as an evidence gap (a refusal), with no wire change. A real failure, a build
  Tamma ran included, still goes as `failed`.

## Review round (Fable, 8411cc4)
- Dropping every unmeasured `tests_passed` from the wire left Tamma AI runs with no test
  command unable to pass green: the cell requires `true` at green, refactor and verify. Only
  an unmeasured `false` is dropped now; the agent's `true` goes, as the local policy takes it.
  Check what the other side requires before removing a field from the wire.
- A hash kept "while the edit stands" must be set from each attempt, not left from an earlier
  one: after Tamma restored the tests, two evidence gaps opened the red-edit card for an edit
  that was gone. The gap branches set it from this attempt alone, and a code `revise` renames
  clears it.
- A session attempt is recorded under its stage's name (`tdd:red_tests_edited`), so the
  restore answer arms that name in a one-session run. Compare recorded forms with recorded
  forms.
- The "tamma" word check in `is_program` was a string heuristic in code. The standing-edit
  branch comes first and already decides the benchmark case, so the check is gone.
- With the word check gone, a blocked reply that names a tool after Tamma's own refusal shows
  the missing-tool card as reported: a program that is really missing can be why an old test
  did not run, and Tamma cannot tell the two apart without guessing from words. "Proceed"
  skips only that tool; the next attempt with the same refusal is sent back exactly as in a
  run that never saw the card. The same blocked reply after the answer ends the run as
  `missing_tool_after_answer`, and the person can start it again.
