---
schema: 1
kind: pr
pr: 1265
title: Held-call tests no longer fail on slow runners
date: 2026-12-25
session: 38a2adcd-6577-4d02-a746-121883902134
agent: claude-code
---

## What happened
The blocked-sink test gave a whole approval 200 ms and failed on slow Windows runners (#1239). It now goes by order: the sink holds until the test releases it, after the caller has its answer and the worker is done. Six neighbours with limits of 50 to 550 ms got order or at least a second.

## What we learned
- A temporary delay at the start of the approval worker shows this kind of flake every time: 400 ms made six of the seven old tests fail.
- A short approval timeout in a test is also a limit on how fast the machine must commit. If the test expects an allow, give it room.

## Keep doing
After loosening a time limit, put the bug back once and check that the test still fails.
