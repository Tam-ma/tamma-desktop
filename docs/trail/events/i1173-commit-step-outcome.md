---
schema: 1
kind: incident
issue: 1173
title: A commit stage reports what git holds, also for an agent's own commits
date: 2026-12-24
session: f53bb4c8-0ed9-4349-aec2-1cfdf65c493b
agent: claude-code
---

## What happened
A flow stage whose own call is `commit` (issue 1173) used to say nothing about its result, so the flow could not route on it. It now reports what git holds.
- **`done`:** the run's branch is at a commit of what the worktree holds. A restart between the commit and its report finds that commit: no second one, and nobody is asked again.
- **An agent's own commits:** an agent may run `git commit` itself and leave the worktree clean. That work is committed, so the step reports `done` for that HEAD, after the same guards (secrets, range changes) over everything since the last commit Tamma knows, and the same approval. The card then says how many commits and files there are; only this computer's card names them. If the branch moves after the approval, the step stops.
- **`denied`:** only when a person or a rule refused. A run that is not running, a stale generation, a missing bookmark or a cancelled wait is `git_action.failed`: nobody was asked (`Workflows::ask_cloud_action`, `CloudAnswer`).
- **`git_action.nothing_to_commit`, with no outcome:** nothing is new since Tamma's own commit.
- **Later calls:** the receipt's `action_outcome` belongs to the last delivery call. In `[commit, push]` with a failing push it is cleared, so the commit's `done` is never read as the push's.

## What we learned
- The cell reads `after_calls` from the receipt's `calls` only. `action_outcome` counts for a stage's own `call`, for `action_done` proofs and for refusals, so an `after_calls` commit does not set it.
- We know of no path where the server sends an old `step_seq` again. If one did, the step would find the commit it made, or refuse when HEAD has moved since. That case is not handled further.
- The delivery actions (push, pull request, merge) get only a yes or no from their approval, so they still report `denied` when nobody could be asked. That is issue 1200.
- Tamma's own `git` wrapper blocks a commit with a secret in it, so a test of an agent's bad commit needs plain `git`.
- After a rejected card the run is no longer running: asking again is "could not ask", not a second refusal.
- `docs/ACT-SITES.md` can be out of date on main. Its generator then adds lines from other pull requests to yours (here `DEVRUN.REFUSAL.UNCONFIRMED`), and they belong there.

## Keep doing
- Report an action from what git holds, not from which code path ran.
- Keep "refused" and "could not ask" apart wherever an approval's answer becomes a result code.
- Clear a step's result when a later call of the same kind ends without one.
