---
schema: 1
kind: pr
pr: 1374
title: Persist blocks.v1 sent starts, harden observer, and add r18 messages fixtures
date: 2026-12-30
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Added `blocks_v1_sent_starts` (`record_start_sent`, `was_start_ever_sent`, `may_start_old_way`) to `blocks_v1::restart_recovery`, added owned `ServerMessageReceived` snapshots and recursive decoded-JSON secret scanning to `blocks_v1::observer`, copied all 54 shared `messages/` fixtures with `MESSAGES-HASH.txt` and an exhaustive manifest test, and added restart/observer regression tests in `tests/blocks_v1_piece1_pr7.rs`. `SUPPORTED_BLOCKS_V1_PIECE` remains `0`.
