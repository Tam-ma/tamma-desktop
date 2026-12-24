---
schema: 1
kind: pr
pr: 1158
title: A flow step that changes nothing cannot keep a refused test edit
date: 2026-12-23
session: a690b940-3d5e-4db3-bda7-8d9219bbb9e0
agent: claude-code
---

## What happened
Fixes #1153 for 0.1.71, stacked on #1135, for coding runs on this computer.
- On the flow path, a refused `existing_tests_edited` edit stayed in the worktree.
- The floors ran only on a turn that changed the worktree, so a retry that changed nothing passed, and the run completed with the weakened test.
- Now:
  - every editing turn runs the existing-test guard against the pre-run baseline;
  - a refused edit is put back, as the native path already did, after a copy of it is kept in git. A file that holds product code beside its tests is named and left as it is, and stays refused until its tests are as they were, so the run's product change in it is never lost (the staged and one-session paths, as on main, still put such a file back whole: #1179);
  - `verify_gate` runs the same guard before it reuses a cached pass.
- The same hole held for `new_tests_pass_on_base`: a retry that changed nothing passed, and verify never ran the new tests on the base.
  - Now `verify_gate` also runs the tests the run added since it started on the base, before the cache.
  - The flow completes only after verify passes, so new tests that pass on the base can no longer reach done.
- Without a route for the refusal, an agent that edits an existing test every turn ends at a question to the person:
  - `max_rounds` when the flow routes `needs_revision` back by name;
  - `flow_escalated` once the stage's attempts are spent.

- The proof run (the tests alone, before the fixes) showed a worse bug: the flow path never recorded the pre-run baseline (`dirty_before` and the snapshot of files already changed).
  - The existing-test guard compared with the commit, so the person's own uncommitted change to a test read as the run's edit, and the restore overwrote it.
  - Every run now records the changed files and their snapshot when it starts, next to #1135's base commit.
  - With no base commit, #1135's gate stops the run before its next step (`no_base_commit`, Stop only). Every check reads the base through `run_base`, which fails the step rather than read HEAD.
- What a flow step changed is measured from the base commit to the worktree, not from `git status`, so on a flow run on this computer an edit the agent committed in its turn is refused and put back too. The staged and one-session paths still list changes from `git status` (#1177).

- A run an earlier version started has no recorded baseline. If any test differs from the base, or the tests cannot be compared, it stops at #1135's `no_base_commit` card, which can only stop the run. If nothing differs, it records the baseline silently.

- Fable's review at 8297b6195 (changes needed), fixed with tests first:
  - A `verify_gate` after a native red_review undid the test change red_review had approved. A red-guarded file in the state the native path accepted is no longer refused.
  - An incomplete pre-run snapshot turned the existing-test guard off. The guard now cannot run (`floor_unavailable`) instead.
  - The post-turn and verify restores wrote over a file with no copy. Both now keep a copy in git first and say where, and put nothing back if a copy fails.
  - The upgrade card (`unrecorded_test_changes`, keep or restore) and its `step_seq > 1` rule are gone. Recording the baseline at the start makes "no baseline" mean "an earlier version started it".
  - The `no_base_commit` stop is a stop made on this computer, so a resume no longer calls such a run out of step with Tamma AI.

- Fable's re-review at 21f19577c (changes needed), fixed with tests first:
  - In a checkout Tamma's guarded git read refuses (partial clone, own hook settings, grafts, a work tree elsewhere), every editing turn failed `floor_unavailable`. The flow's change list now falls back to plain `git status` plus `git diff --name-only <base> HEAD`, as before, and still fails closed if that fails.
  - The copies' ids were told only in the project's thread, which a run may not write to. The step's note names them too, and a symbolic link by its target.
  - A failed `git status` at the start recorded an empty baseline as complete. The record is now incomplete, so the guard cannot run.
  - The flow's fallback listing is `git status`, as main had, plus `git diff --name-only <base> HEAD`, which is new: it finds a new test committed in the turn.

- Its re-check at cdeda49f1 found that the incomplete record could turn the native guard off: red's own record only replaced it on a dirty tree, and `find_base_tracked_edits` skips every file an incomplete record does not hold. Red's record (and the direct-fix one) now always replaces it, and red stops if its own record is incomplete. A long refusal clips only the edits' summary, never the copies' ids.
- Its next check at a1303398c found the same hole one step later: a `git status` that failed at red's record (or a one-session run's, or a direct fix's) left the guard off for green, and the new stop could not be recovered from. Now the step stops before its model with nothing saved, so "Try again" records afresh, and `find_base_tracked_edits` refuses (never skips) an edit to a test an incomplete record does not hold.
- After merging #1138, Stop on `base_verification_unavailable` no longer ended the run: that card is a stop made on this computer, but its answer went to the coding policy, which held no such wait. It is now in the driver's person-only stop lists, so Stop ends the run here.
- Its final check at ceec1e39d found that "Try again" on that card stalled a Tamma AI run: the retry was sent to Tamma AI as an answer, but Tamma AI holds the step, not a wait. "Try again" now runs the step again on this computer, as it does after a command could not run. It also found that a tracked folder replaced with a link left every record incomplete (now: the files under it are missing), that a long note could cut the copies' ids (now the list of files put back shortens first), and that the existing-test check skipped an incomplete record when no test was listed. The card now names the files it could not read and says the step has not started. A direct fix that records again before each green is #1198.

## What we learned
- Putting a whole file back to undo a test edit also undoes the product code beside the test. Restore only what the refusal is about, or leave the file and keep refusing.
- A floor that runs only when the worktree changed misses what an earlier step left behind. A refusal that doesn't put the change back must be checked again on the next turn.
- The native and flow paths had different floors for the same rule. When one path gets a guard, check the other.
- The flow path has no way to approve an edit to an existing test. That approval belongs in the flow (#1149's `refusal_routes`), not in code.
- Before adding a step that writes files back, check where its baseline comes from on every path. A restore built on a missing baseline erases the person's work.
- Every refusal code needs the same check: does a no-change retry clear it, and does verify measure it again?
- Record what a run must be held to when it starts, not at its first step of a kind. A rule that guesses "in flight" from the step number misfires on new runs.
- A later check of the tests must honour what an earlier stage approved. Check every place that compares with the base.
- A guard that skips what it cannot read is a guard that is off. Fail closed.
- A stricter way to read git that refuses some checkouts needs the old way as its fallback. Otherwise those checkouts fail every check, for good.
- A note the person needs belongs in the step's own record, not only in a channel the run may not write to.
- A stop that saves half its work can't be retried. Save nothing, so "Try again" starts clean.
- A stop raised on this computer must be answered on this computer. Tamma AI never held that wait, so an answer sent to it goes nowhere.

## Open
- Runs on Tamma AI are not covered: #1176.
- A direct fix records again before each green until discovery is done: #1198.
- The staged and one-session paths list what changed from `git status`, so a weakened test that is already committed is not seen there: #1177.
- A flow run compares with its base commit, so if the person merges main into the worktree by hand mid-run, or `worktree.integrate` or `thread.merge_back` brings other commits into a running run's checkout, other people's changes to existing tests are refused and put back (a copy of each is kept in git first). No run on this computer syncs mid-run on its own: `sync_branch` runs only in Tamma AI delivery. #1177 fixes this with the synced base #1176 records (`effective_base`).
- `approve_red_edit` followed by a `verify_gate` on Tamma AI has no test of its own; it records its approval the same way red_review does, which is tested.
- A review step that wrote a test is not put back by the post-turn floor (`ReadOnlyMutated`). The later `verify_gate` refuses and restores it.
- If Tamma restarts in the middle of a read-only step's turn, what the turn wrote is not checked as a read-only step's edit after the restart. Filed separately, with the two builders of the no-base stop.
- The snapshot's copies are unreferenced git objects. A `git gc --prune=now` mid-run would leave every check `floor_unavailable`.
- Verify's new-test proof runs a base checkout on every verify that has new tests, cache hit or not. It could be cached by worktree fingerprint later.
- A flow run records only at its start: if one changed file could not be kept then, its editing checks cannot run for the rest of the run (`floor_unavailable`).
