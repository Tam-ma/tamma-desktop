---
schema: 1
kind: pr
pr: 1366
title: Add blocks.v1 piece 1 foundation (guarantees 1-5)
date: 2026-12-29
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Added the `crates/tamma-workflows/src/blocks_v1/` module implementing piece 1 guarantees 1–5 (`validator`, `safety`, `approvals`, `one_move`, `refusals`) with `SUPPORTED_BLOCKS_V1_PIECE = 0` so no `blocks.v1` flow can start until all four PRs of piece 1 are merged. Added SQLite table initialization on open in `db.rs` and integration tests in `crates/tamma-workflows/tests/blocks_v1_piece1_pr1.rs`.
