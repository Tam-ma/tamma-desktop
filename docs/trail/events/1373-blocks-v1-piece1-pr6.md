---
schema: 1
kind: pr
pr: 1373
title: Add blocks.v1 piece 1 screens, daemon IPC gate, and HTTP client hardening
date: 2026-12-30
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Hardened `tamma_brain_client::blocks_v1` using the shared `build_http` and `validate_brain_url` settings (10 s connect timeout, 60 s request timeout, no redirects, HTTPS enforcement), separated HTTP 401 (`ReauthRequired`), 403 `ENTITLEMENT.TAMMA_AI_REQUIRED` (`SubscriptionRequired`), and 408/429/5xx/redirects/unknown pairs (`RetryAskAgain` with `Retry-After`) from contract refusals, gated both header and body fields on `/v1/workflows/active`, preserved missing `runs` as `None`, and added `can_fall_back_to_old_way`. Added `tammad::ipc::blocks_v1` status/start gate and Desktop UI screens (`blocks-v1.ts`, `BlocksV1Card.svelte`, `BlocksV1EndReport.svelte`, `blocks-v1.test.ts`). `SUPPORTED_BLOCKS_V1_PIECE` remains `0` and `HEADER_CLIENT_CAPABILITIES` is unchanged.
