---
schema: 1
kind: pr
pr: 871
title: Give the expanded dock review room to show its body
date: 2026-12-18
session: 01a28979-4a72-7ba0-87e1-93504deee37f
agent: codex
---

## What happened

The reviewer tab showed an open disclosure with just its heading in u41e at
12:59.28, u41f at 12:52.36 and u41g at 14:01.84. The direct message log and
the review each took half of the remaining height even with no messages.

## What we learned

Checking the open attribute alone misses this problem. The dock test locates
the heading, summary, finding and an optional direct message inside one log.
Start the reviewer tab at its first row so the review remains in view when
direct messages follow it.
