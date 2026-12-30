---
schema: 1
kind: pr
pr: 1372
title: Add blocks.v1 piece 1 runner, HTTP client, and observer hardening
date: 2026-12-29
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Added `blocks_v1::runner` with a single pre-step gate (priority order, reserved piece-2 private-places hook, guarantee enforcement, and restart recovery), `done_when: document` failed-retry accounting, persisted `is_only_a_part` flags directly on `blocks_v1_texts` saved results, hidden-content/hidden-name outside-change attribution in `who_checks`, hardened `blocks_v1::observer` checks (independent `no`-button derivation, saved-record-only restart checks, single-use pre-AI refusal/scrubbing checks), and `tamma_brain_client::blocks_v1` (`/v1/runs/{start,report,where,end}` + capabilities-gated `/v1/workflows/active` with live mock old-server integration tests). `SUPPORTED_BLOCKS_V1_PIECE` remains `0` and `HEADER_CLIENT_CAPABILITIES` is unchanged.
