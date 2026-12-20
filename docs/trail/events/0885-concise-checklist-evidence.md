---
schema: 1
kind: pr
pr: 885
title: Ask for one-sentence checklist evidence and batched edits
date: 2026-12-18
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

In benchmark run u41j the developer turn wrote 5.8 KiB of multi-sentence
prose across 15 coding.checks items, which took 31.8 s of final generation,
and made 31 mostly sequential single-hunk Edit calls. The coding brief now
asks for one sentence of evidence per check (the command, file or test
result) and for independent reads and edits batched into one turn.

## What we learned

The slowness was in how the brief was worded, not in the checks. Every
required check and its evidence stay; only the length of the answer and the
number of turns changed. The test pins the new wording in the brief but not
the benefit, so the next benchmark run is the real measurement.
