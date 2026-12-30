---
schema: 1
kind: pr
pr: 1371
title: Add blocks.v1 piece 1 guarantees 12-14 and outside observer
date: 2026-12-29
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Added `blocks_v1::orchestrator_boundary` (scrubbed Orchestrator input with unfolded status line and open-message flag, handover lock until person answers, `means` open-point check, and post-Orchestrator last look under the per-run lock), `blocks_v1::step_progress` (progress-only retry counting across restarts, unusable check-try counting, Orchestrator help progress cap with scoped first-step reset on person words, scrubbed `blocked` text retention, oldest-first `record` notes with late-no withdrawal marks, and full brief assembly without silent truncation except explicitly capped program output), `blocks_v1::restart_recovery` (`where`-first ordering, unfinished AI verification card, single-send HTTP 426 kept-report claim, `unknown_run` preservation, missing list-field safety, and per-connection server capability gating/rollback handling), and `blocks_v1::observer` (outside-observer transcript auditor with five planted-fault tests). `SUPPORTED_BLOCKS_V1_PIECE` remains `0` and `blocks_v1` is not advertised in `HEADER_CLIENT_CAPABILITIES` until the runner, server client, and UI screens land in follow-up PRs.
