---
schema: 1
kind: pr
pr: 1187
title: Tamma AI runs measure test edits from the recorded base, never HEAD
date: 2026-12-24
session: 94c44a17-d3f8-4338-a853-b39d86496a64
agent: claude-code
---

## What happened
Fixes #1176, first in 0.1.73, stacked on #1158.
- On a Tamma AI run, Desktop refused a weakened test but left it in the worktree. The next steps committed it and verify passed on it.
- The guard's base was `HEAD`. An agent that weakened a test and committed it in the same turn was never refused at all.
- The tests alone, before the fix, showed 5 failures and a passing control.
- Now `Workspace::effective_base` gives the base: the newest base commit a Desktop sync recorded that `HEAD` still holds, else the commit the worktree was made from. It is in the worktree registry, so a restart keeps it.
- The run's existing tests are compared with it after every writing turn, before verify's checks, and before a commit. The commit records exactly the tree that was compared.
- A refused file is put back after the worktree was kept as a pinned checkpoint.
- The refusal's old note, `existing_tests.edited`, was not in the closed list of receipt reasons, so the server only ever read `step.failed`. It is now `existing_tests_edited`, the server's own spelling.

## What we learned
- The server's `commit` does not move the worktree's `HEAD`; only `sync` and an agent's own `git commit` do. A guard based on `HEAD` can look right until one of those runs.
- Compare what a commit would record as well as the files on disk. A test taken out of the index and ignored is still on disk, so the checks pass, and it is missing from the commit.
- Record a synced base before the merge, not after. A stop between the two then leaves a base nobody uses, instead of upstream test changes read as the run's own edits.
- A new receipt code must be added to `receipt_reason` in tamma-brain-client, or it reaches the server as `step.failed`.
- Failure injection that fires on every registry write tests a different moment once a write is added in front. Aim it at the write it means.
- `cargo nextest run --lib` applies to every `-p` package: integration tests in `tests/` are silently left out.
- A put-back must know who changed the file. A test the base branch itself changed, which `HEAD` holds by an agent's merge or a sync an older version did not record, went back to the old text. Files the base branch changed since the recorded base are now left, still refused, and a sync with nothing to merge records the base too.
- The recorded base's own version is not always right: when `HEAD` holds a newer base-branch commit that changed a test, the older version passes the comparison and undoes that change. It is refused too. The refs this is read from can be moved by an agent, so they only ever add refusals.
- Look at every commit `HEAD` holds of the base branch, not only at the recorded one's list of tests. A test only a newer base commit added was in no list, so the agent could merge that commit and weaken the test.
- A sync can move the recorded base with nothing to merge. What was verified against the earlier base then has to be verified again, and the server does that only on `changed: true`: clearing it here alone would stop an honest run at its push.
- What a sync merges it must also record as the base. Merging a commit it does not record leaves an honest run refused for good. Which commits those are follows from where the run lands: on the remote, only the tip just fetched; on the local base branch, that branch, because the work has to fast-forward it. A git remote alone does not mean the run lands there: that takes a GitHub account bound to the project.
- When the new base and the one the run has parted (it started from unpushed commits, or the local and the remote branch both moved), the sync merges the two first and records that commit. Either one alone makes the other's test changes look like the run's.
- A cached pass needs the same guard as a fresh one: the verify cache is keyed by `git status`, and `assume-unchanged` or `skip-worktree` keeps an edited test out of that.
- An approval says only what its review saw: the change from where that coding run started. A weakening already there, committed or just left on disk, is in no diff the reviewer reads, so an approval counts only when that start was the compared version or an earlier version that counts. The start is the file as the run found it on disk, not as its base commit has it.
- A merge-base check between a commit and something that descends from it always passes: the merge-base is that commit.
- A sync that only moves the base must move the recorded change's base too, or the review reads the base branch's commits as the run's work.
- A test clone needs `core.autocrlf=false` on the `git clone` itself. Set after it, a Windows runner's `core.autocrlf=true` has already written CRLF files, `commit -a` records them all as changed, and a later merge refuses over the run's own edit. `GIT_CONFIG_SYSTEM` pointing at a file with `autocrlf = true` shows this on any computer.
- A sync that stops (a conflict, a refused merge) also reports `changed: false`. A test that checks only `changed` hides why: check the status and note first, and print the detail.
- The servers act on a receipt's status, not its note. A `blocked` step asks the person only on current-protocol runs; v1 runs, child runs and older catalog flows end or undo instead.

## Open
- #1177: local coding runs still miss a weakened test that is already committed. `effective_base` is public for that fix.
- `Workspace::guarded_git` is refused when a guarded git setting changed since the worktree was made (husky's first install sets `core.hooksPath`), or `info/grafts` is not empty. The guard then compares by object reads only (`Workspace::comparison_git`): clean turns and verify go on, a refused edit is left for the agent to undo, and commit still fails until the setting is put back. A worktree that cannot be read at all is blocked with `git_action.failed`; `no_base_commit` means the base is missing.
- A kept `verified` state from a version without this guard would be delivered unguarded, so this goes to main before #1094.
- A test change the agent merged from the base branch by itself stays refused until Tamma's own sync runs.
- #1194: for a run that lands locally, an agent that moves the local base branch before a sync can still get an edit accepted. For one that lands on the remote, `branch.<name>.merge` is not a guarded setting and decides which remote branch is fetched.
- #1190: a protected git setting changed in the middle of a run makes its commit fail.
- An agent's own commit of a weakened test stays in the branch history under the delivered commit.
- A refused file outside the test folders (a source file with inline tests, a helper, a barrel tests import) is left as it is.
- A helper only a newer, parted base commit guards, and that the recorded base changed too, is not compared with that commit: a correct merge of the two would be refused.
