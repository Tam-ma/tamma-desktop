---
schema: 1
kind: pr
pr: 1225
title: A commit stage reports what git holds, also for an agent's own commits
date: 2026-12-24
session: f53bb4c8-0ed9-4349-aec2-1cfdf65c493b
agent: claude-code
---

## What happened
A flow stage whose own call is `commit` (issue 1173) used to say nothing about its result, so the flow could not route on it. It now reports what git holds.
- **`done`:** the run's branch is at a commit of what the worktree holds. A restart between the commit and its report finds that commit: no second one, and nobody is asked again.
- **An agent's own commits:** an agent may run `git commit` itself and leave the worktree clean. That work is committed, so the step reports `done` for that HEAD, after the same guards (secrets, range changes) over everything since the last commit Tamma knows, and the same approval. The card then says how many commits and files there are; only this computer's card names them. The card says "commits that Tamma did not make", because a fast-forward to the base puts the base's own commits on the branch too. A merge of the base counts as one commit, and the files it brought in are listed apart. The commits are read from the HEAD the approval is for. HEAD is read before anything is asked, also when the agent committed nothing, and compared with the snapshot the commit is made from: a branch that moved while the card waited stops the step.
- **`denied`:** only when a person or a rule refused. A run that is not running, a stale generation, a missing bookmark or a cancelled wait is `git_action.failed`: nobody was asked (`Workflows::ask_cloud_action`, `CloudAnswer`).
- **`git_action.nothing_to_commit`, with no outcome:** nothing is new since Tamma's own commit. The secret check runs first, so a secret the agent committed and took back is still blocked.
- **Lost work:** when Tamma's last commit was on the branch and HEAD no longer has it (a reset, a rebase), the step is `git_action.commit_lost`, never "nothing to commit".
- **Later calls:** the receipt's `action_outcome` belongs to the last delivery call. A call that ends the step without an outcome of its own clears it, whatever the calls are (`[commit, push]`, `[commit, verify_gate]`, `[push, commit]`), so an earlier `done` never speaks for a step that did not get there.
- **Merged with #1187.** Its guard compares the project's own tests with the run's base before a commit. The commit step has a path of its own, so the merge put the guard there too: after the approval, right before the commit, which then records exactly the tree that was checked. A weakened test is reported `needs_revision`, also when an agent committed it.
- **After a model's turn (review of #1225).** A stage with a turn and `after: [commit]` takes the same path. A turn may change no file, because its work is a plan or a report. The step then failed with `nothing_to_commit`, and the turn's output was lost with it. Now it succeeds and says nothing of a commit. A branch that lost the commit the run started from (an agent amended it) is `git_action.commit_lost` too.

## What we learned
- The cell never needs an earlier push's outcome here: a stage has either one `call` or a list in `after`, and `after` is read from the receipt's `calls` only. A changing `call` is never retried whatever the receipt says (`RepeatsACall`); `tracker_action` and `file_issue` count as changing. No step the server builds today puts a push, `tracker_action` or `file_issue` before another main call, so `[push done, then commit fails]` cannot come from it (read in tamma origin/main on 2026-12-24).
- A commit after a turn (`cloud_commit`) is sealed and stays off the branch, so "the saved commit is not under HEAD" alone does not mean lost work. The saved state now says `on_branch` once the branch had it. A commit that was only sealed is compared by its content instead.
- No flow in the catalog has a turn with `after: [commit]` (Flows at 9190df0b); only a contract test flow of tamma-brain (`plan` 1.0.0) does. So nobody would have seen that failure before the first such flow.
- With `core.autocrlf=true` Tamma's snapshot is the tree an agent's own commit has: both are staged by git with the person's settings.
- The worktree record's `head` cannot tell this: every checkpoint overwrites it.
- The cell reads `after_calls` from the receipt's `calls` only. `action_outcome` counts for a stage's own `call`, for `action_done` proofs and for refusals, so an `after_calls` commit does not set it.
- We know of no path where the server sends an old `step_seq` again. If one did, the step would find the commit it made, or refuse when HEAD has moved since. That case is not handled further.
- The delivery actions (push, pull request, merge) get only a yes or no from their approval, so they still report `denied` when nobody could be asked. That is issue 1200.
- Tamma's own `git` wrapper blocks a commit with a secret in it, so a test of an agent's bad commit needs plain `git`.
- After a rejected card the run is no longer running: asking again is "could not ask", not a second refusal.
- `docs/ACT-SITES.md` can be out of date on main. Its generator then adds lines from other pull requests to yours (here `DEVRUN.REFUSAL.UNCONFIRMED`), and they belong there.

## Keep doing
- When a code path takes in a new kind of step, go through every result it can give and ask what that means for the new kind.
- Report an action from what git holds, not from which code path ran.
- Keep "refused" and "could not ask" apart wherever an approval's answer becomes a result code.
- Clear a step's result when a later call of the same kind ends without one.
