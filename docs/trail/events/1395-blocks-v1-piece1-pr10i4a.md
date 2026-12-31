---
schema: 1
kind: pr
pr: 1395
title: Single-account who_checks card, second-model fresh checks, and worker panic/save-error fallback for blocks.v1
date: 2026-12-31
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Added `PreStartDecision::ShowWhoChecksCard`, `DriverPort::who_checks_card_request`, `load_who_checks_grant_readonly`, automatic second-model fresh-start checks on single-account setups, worker-panic try counting in `BlocksV1RunLoop`, and short-reason save-error fallback in `blocks_v1_finish_ai_step_with_faults` (`SUPPORTED_BLOCKS_V1_PIECE` remains `0`). Updated `docs/spec/act-sites.v1.json` and `docs/spec/ACT-SITES.md`, and added integration tests in `crates/tammad/tests/blocks_v1_pr10i4a.rs`.

## What we learned
- Distinguishing accounts excluded solely for authorship (`author_only`) from having no connected accounts lets single-account check steps either pick another configured model on that account automatically in a fresh session or present the person-only `who_checks` card with `same_model_fresh`, `always_in_project`, and `i_check_myself`.
- Converting `spawn_blocking` join errors (worker panics) into `AiStepReply::Failed` ensures panics go through Phase 3 try accounting and open `failed_step` after the retry cap rather than leaving the step uncounted.

## Keep doing
- Register new `SQLITE_OPEN_READ_ONLY` helper functions in `docs/spec/act-sites.v1.json` and `docs/spec/ACT-SITES.md` in the same PR.
