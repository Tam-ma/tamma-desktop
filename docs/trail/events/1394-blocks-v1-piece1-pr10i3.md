---
schema: 1
kind: pr
pr: 1394
title: Structural hub failure waiting, ranked account selection, late-no held results, report message promotion, and account-scoped start isolation for blocks.v1
date: 2026-12-31
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Added structural `ProviderHub` failure/suspension interpretation (`interpret_hub_turn_result`), ranked account selection via `ProviderHub::roles` with `choose_another_ai` rotation and transient waiting (`DriverPort::provider_waiting_reason`), late-no held AI result preservation for `let_it_finish`, atomic promotion of `pending_message` to an open wish or `draft_message` in `blocks_v1_save_expectation_and_block`, `SendStoppedReport` gate exemption, write-once account ownership with pre-send `check_account_ownership`, local registration for start cards, and open-card gating before `/where` and in `retry_pending_starts` (`SUPPORTED_BLOCKS_V1_PIECE` remains `0`). Added integration tests in `crates/tammad/tests/blocks_v1_pr10i3.rs`.

## What we learned
- `ProviderHub::run_turn_streaming` returns provider failures as `Ok(Value)` with `status: "failed" | "suspended"` and structured `error.kind` (`quota_exhausted`, `rate_limited`, `auth_expired`, `unavailable`), so classifying on `status` and `error.kind` directly keeps turn timeouts and permanent errors as `Failed` while turning transient provider outages into `Waiting`.
- Promoting `pending_message` inside `blocks_v1_save_expectation_and_block` covers every path where a server answer is persisted (normal report, repeated report, `/where`, and restart) in one transaction.

## Keep doing
- Gate every server call (`start`, `where`, `report`, `end`) through `check_account_ownership` and keep `blocks_v1_save_run_account` write-once.
