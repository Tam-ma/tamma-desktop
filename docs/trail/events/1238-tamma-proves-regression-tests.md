---
schema: 1
kind: pr
pr: 1238
title: Tamma proves a send-back fix's new tests on the reviewed code
date: 2026-12-24
session: 94c44a17-d3f8-4338-a853-b39d86496a64
agent: claude-code
---

## What happened
Issue #1227, for 0.1.75. A fix after a review or the person's send-back skips red, so nothing showed that its new tests catch what was reported. The agent proved it by hand, slowly, or only claimed it.
- Tamma now runs the new tests twice in one scratch checkout, 30 s at most for each run: with the fix (they must pass), then with everything but the tests put back as reviewed (they must fail).
- The result is a closed code in `devruns/regression_proof.rs`. Only `proven` and `proven_by_timeout` claim a proof. No other code blocks the run.
- A new test that passes on the reviewed code goes back to the agent once, by name, without spending an attempt. After that it is recorded and the run goes on.
- Test names stay on this computer. Events and the run summary carry the code and counts.

## What we learned
- The reviewed revision is neither the run's base nor a commit. It is the commit checked out before the first fix turn plus the uncommitted files, recorded together, once. `git status` compares with `HEAD`, so its files on top of an older base lose what was committed in between, and then everything reads as proven.
- Run the control first. A checkout that lacks a file or a package fails the tests too, and without the control that reads as proof.
- Judge each test by name, not the run by its exit code: one failing test hides another that passes.
- A run stopped at its limit is no result. The first version called every test without a result proven, also one that never ran. Now one test must hang alone, right beside its own quick pass with the fix.
- Match a test by its file as well as its name. Another file's test of the same name passed, and the right test was sent back.
- Count the cases of a parametrised test. `pytest -x` stops after the first failing case, and the others may pass on the reviewed code.
- Before `git reset --hard` or `git clean` in a scratch checkout that ran someone's tests, check that it is still a repository of its own. Without its `.git`, git uses the one in a folder above.
- Each review round needs its own reviewed revision: a test for a bug the first fix brought in passes on the code of the first review.
- Make the checkout afresh between two runs. A file the first run left can make the second one fail, which reads as proof.
- When only existing tests changed, count failures only from the files the fix changed. Another file's failure says nothing about the fix.
- After a stopped run, wait briefly for the pipes. What it had printed names the tests that had already passed.
- A test fixture with a queue of canned outputs breaks silently when the product runs one more command: the outputs shift by one and the run takes another path.
- Do not run deliberate breaks of the code while a full suite still runs from the same target folder: the suite picks up the broken build.

## Open
- Compiled projects often need more than 30 s for a cold build, so they end as `fix_run_timed_out`: not proven.
- Tests in the same file as product code cannot be separated from it, except inline Rust tests.
- jest, vitest and `pytest -q` print nothing before a file ends, so a hang beside other tests stays `timeout_unclear`.
- Without copy-on-write (ext4, Windows) the dependency folders are copied in full for each version of the fix. Not measured.
- Stopping a command can miss children whose parent has exited: #1246.
- Tamma AI runs have no direct fix round, so nothing changes there.
