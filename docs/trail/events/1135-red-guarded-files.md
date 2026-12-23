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

## What we learned
- Two lists that should be one drift apart quietly. The two-session red sites extended the list
  before hashing, and the one-session site extended it after. Give the hash and the comparison
  the same function, not the same steps copied.
- A data file in the guarded list is hashed like a test file. Once it is guarded, red has to
  record it too.
