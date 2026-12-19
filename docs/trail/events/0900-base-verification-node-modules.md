---
schema: 1
kind: pr
pr: 900
title: Check that base verification leaves node_modules alone, not the clock
date: 2026-12-19
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

`base_verification_in_place_is_fast_with_large_dependency_tree_and_recovers_journal`
failed on #874's Windows run at 7.3 s against a 6 s limit, though #874 did not
touch that code. The same test also took about 7.3 s on a local Mac. The
behaviour was right and only the wall-clock bound was wrong.

## What we learned

The test existed to prove node_modules is not copied, so assert that directly.
The dependency the tests load logs the folder it was loaded from, and every load
must be the real one (7 loads locally). No `pkg-*` folder may exist anywhere
under the test folder except the real one. All 3,000 dependency files must keep
size, mtime and, on Unix, inode and ctime. The ctime check was added in the
second commit so a file renamed away and back is seen. The 60 s limit stays as a
backstop only.

Each check was mutation-tested: a load from a removed scratch copy, a
`pkg-0001` created after the run, and a rewritten `index.js` each fail with a
distinct message. A copy made, used and deleted during the run is caught only
by the load log, not by the folder scan.
