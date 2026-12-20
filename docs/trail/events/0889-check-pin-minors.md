---
schema: 1
kind: pr
pr: 889
title: Close the remaining check-pin over-asking and safety minors
date: 2026-12-18
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

Follow-up to #881 for the last round of minor findings in the code that
decides which files a check covers. Paths like config, bin and tools now
count as script or test paths only at the repository top, so edits to
src/config/* or pkg/tools/* carry forward. cd handling, Makefile built
binaries (first-assignment ?= semantics, transitive prerequisites), tool
config literals and go run or cargo run targets were tightened.

## What we learned

Each fix against over-asking widens a way to under-check, so every one
shipped with a probe. The review of the first push found four defects in
its own change: one enclosing config key shadowed sibling keys, cd with
Make variables resolved wrongly, object-file prerequisites were not
followed, and checker src files were skipped. Substring matching on
Makefile targets hid real checks (a cspell target hid cspell lint .), so
match built binaries by shape. Fix the shadowing by tracking one key per
nesting level.
