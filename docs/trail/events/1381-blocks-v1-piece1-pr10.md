---
schema: 1
kind: pr
pr: 1381
title: Vendor blocks.v1 reference server and add real-HTTP end-to-end integration test (PR 10)
date: 2026-12-30
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Vendored the 8 unmodified stdlib-only reference server files under `crates/tamma-workflows/tests/fixtures/blocks_v1_r18/server/` with a SHA-256 manifest (`SERVER-HASH.txt`), added a minimal `127.0.0.1:0` HTTP wrapper (`http_wrapper.py`), and added `crates/tamma-workflows/tests/blocks_v1_piece1_pr10.rs` driving the 3-block flow `valid/two-steps-of-one-name.json` (`two-lists`) end-to-end through `BlocksV1Client`, `BlockDriver`, SQLite, and `observer::audit_transcript` with a deterministic fake AI port. Kept `SUPPORTED_BLOCKS_V1_PIECE = 0`.

## What we learned
- Executing `client.report_block(&req)` inside `BlockDriver::send_saved_report`'s transport callback (via `block_in_place` + `Handle::current().block_on`) ensures `report_in_flight` is durably persisted to SQLite before the HTTP request leaves, matching production ordering.
- On Windows, falling through Python candidates when a candidate fails to emit `READY http://127.0.0.1:<port>` avoids tripping on the Microsoft Store `python3` alias.

## Keep doing
- Verify vendored fixture directories with both exact SHA-256 checksums and an unexpected-file check so no stray files enter the directory.

## Open
- PR 10b: case-by-case playback across all 22 app-side `messages/*.json` files with mutation-sensitivity proof and semantic 200-answer checks before the piece-1 switch PR.
