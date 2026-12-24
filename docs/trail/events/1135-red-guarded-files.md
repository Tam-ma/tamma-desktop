---
schema: 1
kind: pr
pr: 1135
title: Red's hash and snapshot cover the files every later check compares
date: 2026-12-23
agent: claude-code
---

## What happened
In benchmark run `cod-01a2a395` (stage `tdd`, one session), every attempt measured red as 17
of 40 failing and green as 40 of 40 passing, and was still refused as `red_tests_edited`. The
one-session path hashed and snapshotted the test files red listed in its scratch tree. Base
discovery then added `data/rooms.json`, a data file the tracked tests read, to
`guarded_test_files`. The check after green hashed 9 files against red's 8. The data file
never changed, but the summary called it "added". `red_guarded_files` now builds the list
once, with discovery included, before red's hash is taken. All three red sites use it.

The owner then ruled that a refusal is verified before it stands (Tam-ma/tamma#875, steps 1
and 2). Before any red-test hash is judged, `checked_red_hash` compares the files themselves
with red's snapshot blobs. A file red's snapshot does not name is compared with its blob before
the run. When no file differs, nothing is refused: the step is judged by red's hash and spends
no attempt, and `DEVRUN.REFUSAL.UNCONFIRMED` records Tamma's fault once, with names and hashes
only. When files differ, the refusal names each one (added, removed or changed) and what
settles it. Runs whose red record predates this PR now go through this way too.

Review (Fable) then found the check too willing to clear a step. A symlink, a file whose
state before the run nobody kept, an incomplete start snapshot, or a missing base commit
each read as "unchanged". Each now means the check cannot run, and the refusal stands. Files
are compared as the hash reads them (test part, LF), not as raw bytes. The policy is no longer
handed a swapped hash: the receipt keeps the step's own hash with a `red_edit_unconfirmed`
fact, and only the local policy uses it; a remote engine gets the real hash. The fault and its
event name only the files the two lists disagree on.

## What we learned
- Two lists that should be one drift apart quietly. The two-session red sites extended the list
  before hashing, and the one-session site extended it after. Give the hash and the comparison
  the same function, not the same steps copied.
- A data file in the guarded list is hashed like a test file. Once it is guarded, red has to
  record it too.
- A hash says that something differs, not what. Before refusing on a hash, read the files it
  covers: a disagreement only the hash shows is Tamma's fault, not the agent's.
- A check that clears a refusal must be sure. Every "can't tell" (a symlink, an unknown prior
  state, an unset base) has to keep the refusal, never read as "same".
- Compare by the rule the hash uses. Raw bytes and the hash disagree on CRLF and on inline-test
  files, and the check then refuses what the hash would pass.
- Don't rewrite a policy's input to steer it. Give it the real value and a fact, and let the
  policy decide; a remote policy then sees what happened.

## Review round: no base taken from a later HEAD
Fable's review of `910f9e10` found the cause of about 40 CI reds: the tracked-test check now
refused to compare with HEAD, but only the one-session step and direct fix recorded a base
commit, so every other run without one stopped at green. Every run now records its HEAD as the
base when it starts, before any turn. Every `"HEAD"` stand-in for the base is gone; the base
travels with the validated edits, and a read with no base takes no diff. A first answer for a run from an earlier build that kept no base offered "Use the current
commit as the base". The next review (Fable, then the shepherd's ruling) removed it: no answer
may turn a later HEAD into the base. Before every step, a run with no base takes the commit
its worktree was made from, `resolved_base_oid` in Tamma's record of the worktree (set when the
worktree is made, never changed), and saves it. With no record it stops on `no_base_commit`
with Stop as the only choice, and no answer from the person or the Orchestrator gets past it.
Steps read the base through one floor that fails instead of reading any other commit.

- A guard that can fire later still needs its own test. The first no-base card test passed
  with the up-front gate removed, because green's hash path caught the same edit.
- A hash that differs with lists that agree has no cause Tamma can name: the refusal stands.
- A test that a premise holds can show it does not. "Tests the run weakened and committed are
  still caught once the base is right" failed in both the one-session and the declarative run:
  every guard lists changes since the start from `git status`, so a committed test change is
  never seen, whatever the base. Main has the same listing; it is Tam-ma/tamma-desktop#1177.
- Writing those tests also showed two more gaps main has: a declarative build whose refused
  test edit is left in place passes the floor on its next turn, because nothing changed since
  the turn before; and a one-session run that weakens a tracked test is sent back as
  `red_hash_missing`, not `red_tests_edited`.
