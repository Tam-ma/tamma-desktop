---
schema: 1
kind: pr
pr: 920
title: Decide passing red-test edits instead of debugging them; let a debug hand-off go back to coding
date: 2026-12-20
session: 46435465-70e8-4a73-9ed7-e5fa7b9b74d8
agent: claude-code
---

## What happened
In a v0.1.66 benchmark run, three green attempts each passed 32 of 32 tests and were refused as
`red_tests_edited`, because each edited the frozen red tests without a reason. At the green
budget the policy handed the work to debugging, which had no way back to coding, and the run
lost 45 minutes. Now the last attempt decides. Passing tests with an unreasoned edit open a
`red_tests_edited` decision: restore the tests and retry with a direction, approve the edit
with its reason, or stop. The Orchestrator decides within its authority, following the
`REVIEW_STUCK` pattern; otherwise the person does. A debug run started by a hand-off can send
the work back to coding with a direction.

The automated security review found that approval failed open: a run-wide "refused" flag went
stale, and verify edits were never checked by the guard. Approval is now offered only for the
exact hash the guard checked and passed, on every wait, so a verify edit may only be restored.

The review of #920 found that approval skipped `red_review`: an Orchestrator could approve a
loosened red assertion with the note "fine", never seeing a diff, and no reviewer judged it.
Approval now proposes the edit with its reason and goes to `red_review`, the path an edit with
a reason already takes, and the question shows the changed lines. The review also found that
the one-restore limit was a fixed cap. The rule is now progress-based: the Orchestrator may
restore while each edit is new, and an edit already restored goes to approval or the person.

The re-check found three more gaps. An approval that the review rejected could be given again
for the same edit, looping review after review: a rejected edit is now remembered, and made
again it goes to the person. The change summary went verbatim to the card and to the
Orchestrator's model: it is now redacted, and a backtick in a line cannot end its quote. And
a verify edit had no summary: the edit is now read from the worktree at every deciding step.

The second re-check found that redaction ran line by line after clipping. A private key block
split over lines, or a token cut at the 160-character clip, escaped it. Each file is now
redacted whole before diffing, and paths too. A review step that failed (a failed step, a
stopped turn, an unreadable receipt) was recorded as a rejection; now only the reviewer's
"no" is, and a failed review still approves nothing. The third re-check found that the "no"
was read from the code shown, which says `tests_not_passing` when the tests also failed, so
that rejection was lost. It is now read from the review's verdict.

## What we learned
A policy budget shared by several kinds of failure must not send them all to the same next
step: here passing tests reached the debug hand-off only because both kinds spent the green
budget. Basing approval on an exact hash fails closed by construction. A stale value can only
name a hash the guard really passed, so early-return paths needed no extra clearing (and any
clearing code would have been untestable).

A mutation script that adds up `test result:` lines overcounts: the fake test runner's output
is printed inside assertion messages. Count only `test <name> ... FAILED` lines.

A decision that settles a gate must not replace the gate: give the decider what it decides on
(here the diff) and route the decision into the existing review, not around it. A "once per
run" rule is a fixed round cap in disguise; tie the limit to progress (a new edit) instead.

Anything an agent wrote that Tamma quotes back to a person or a model goes through the same
redaction as the run's own data, and is quoted so it cannot read as Tamma's words. Every
"progress" rule needs a memory of what failed, by hash, for each way it can fail (restored
and rejected), or a different path loops.

Redact before you cut. Redaction patterns match whole secrets, so clipping or splitting text
first leaves pieces no pattern recognises. A failure to get a verdict is not a verdict: keep
"the step failed" apart from "the reviewer said no", or a flaky step blocks the Orchestrator.
Decide on the data, not on a label derived from it for display: a label has one value per
case, and the first matching case hides the others.

## Keep doing
Keep the shell contract test, which checks that every choice constant's value equals its name
and appears in the shell's `DEVRUNS_CHOICES`; it caught the missing choices here. Run each
mutation against the test that should catch it, and close every gap with a test (M17, M21
here) rather than calling it out of scope.

## Stop doing
Letting an approval stand in for a review step because both "accept" the change.
Using silent red-test edits in tests to reach a debug hand-off. That encoded the very
behaviour this PR removes (roombook tests now use `edits_then_fails`).

## Open
The `src-tauri` `daemon_link` and `provider_probe` tests fail under machine load on main as
well (7 and 9 failures per run at a load average of about 40). They need their own timing fix.
