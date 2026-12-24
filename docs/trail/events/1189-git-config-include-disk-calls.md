---
schema: 1
kind: pr
pr: 1189
title: A missing git config include costs two looks at the disk, not 21
date: 2026-12-24
session: 09e395f7-2060-4118-ad56-4064a18dd7f1
agent: claude-code
---

## What happened
`include_paths_count_toward_the_entry_cap` ran close to its 240 s limit on Windows CI (issue #1121).
Each time a config was judged, every missing include took 21 looks at the disk (27 in a folder that
doesn't exist), and `git fetch origin` judges the home config three times. Now it is 2 each time:
one when it is read, one when its place is judged. 9,990 missing includes went from 629,512 looks
to 60,072. The search for an include's nearest existing folder had no deadline check, so one
include naming thousands of missing folders could run past the 150 ms; it now stops there and
fails closed.

## What we learned
- The rewrites read before a config fails closed still raise the answer (85 to 101). Counting
  includes toward the cap before following them looks harmless and would lower some answers.
- `measure_reads(..).disk_calls` counts every look `host_disk` takes. It shows a slow Windows walk
  on a Mac, where the same walk takes a second or two.
- Running one seeded generator of random config and link trees against the old and the new
  `matcher.rs` compares decisions end to end, without keeping the old code in the tree.

## Keep doing
Bound disk work in tests by the number of calls, not by time.
