---
schema: 1
kind: pr
pr: 1010
title: The Codex shell allowlist test proves its bound by order, not a 300 ms clock
date: 2026-12-20
session: e786624e-e9a4-4183-847f-ed2299699a14
agent: claude-code
---

## What happened
`codex_shell_allowlist_bounds_live_policy_read_under_one_deadline` failed on #998 at 315.69 ms
against a 300 ms limit. It timed `decide` to show it doesn't wait behind a database writer or a
slow `allowlist_read_policy`. Both stalls are now held on a channel until `decide` has answered,
and the test checks they were still held then. Scratch run 50689938807: 20 of 20 passes on Linux
and Windows; with the policy read made synchronous it fails on both.

## What we learned
- "Doesn't wait for X" is shown deterministically by holding X until the answer arrives and
  checking X is still held; a wall-clock limit only measures the runner.
- A bounded `recv_timeout` on the hold turns a regression into a failure instead of a hang.

## Keep doing
Prove a time bound by order (hold, answer, check still held), never by an absolute limit.
