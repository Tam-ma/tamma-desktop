---
schema: 1
kind: pr
pr: 872
title: Follow the delegated turn in the developer dock
date: 2026-12-18
session: 01a28979-4a72-7ba0-87e1-93504deee37f
agent: codex
---

## What happened

The Implement tab was blank under Working in u41e at 03:33.80, u41f at
05:47.36 and u41g at 05:04.36. The dock asked for the implement turn while a
coding or debug turn could be doing the work. Even for the right turn, the
dock only used text deltas.

## What we learned

Use the same workflow and project ownership as the tool approval projection.
A change of step does not necessarily start a new turn. Keep its cursor, show
active tool names without their arguments, and measure the wait for visible
output. Incomplete structured text can have bytes and still display nothing.
