---
schema: 1
kind: pr
pr: 869
title: Keep the conversation review mounted through approvals polls
date: 2026-12-18
session: 01a28979-4a72-7ba0-87e1-93504deee37f
agent: codex
---

## What happened

During the room booking UI run u41g, the merge heading moved between y=429 and
y=479 for 29 consecutive frame transitions from 14:14.84 to 14:29.36. The
composer stayed put. The disclosure that changed height was just above the
viewport. In u41f at 13:35.36 and 13:35.88 the same 50 px difference was visible
between two messages, where the Changes review disappeared and returned.

## What we learned

The 48 px threshold for Jump to latest made the bar flash when the review lost
50 px. The bar was a symptom. Publishing another empty approvals array in
OrcThread was enough to detach an already loaded review on 23f9ef348. The
virtual stream rebuilt its row wrappers and the review effect cleared its
history while requesting the same version. Deriving each scalar input stops
the redundant read. A genuine refresh keeps the previous history visible.

## Keep doing

For a jump near the tail, compare frames where the preceding row is visible.
In a component test, hold the status response pending and assert that the
original disclosure is still mounted. An immediately resolved mock can hide
the intermediate collapse.
