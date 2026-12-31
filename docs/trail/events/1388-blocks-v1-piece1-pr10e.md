---
schema: 1
kind: pr
pr: 1388
title: blocks.v1 piece 1 PR 10e — file diffs, partial counter reset, and real-loop fault proofs
date: 2026-12-30
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Added pre-run file baselines (`blocks_v1_file_baselines`) and compact line diffs (`compute_unified_line_diff`) so `changed_files` reports `new`, `changed`, and `deleted` (with scrubbed pre-run content diff) without dead `diff://` links, and updated `BlocksV1Card.svelte` to render diffs inline with the full file behind a `<details>` click toggle. Reset `__partial__:<step>` atomically when `TakePart` is chosen or when a step's assembled brief changes (new version of input work), while keeping `"Try again"` untouched. Added five test-only `RunnerFaults` switches and `crates/tammad/tests/blocks_v1_real_playback.rs` to play real-loop scenes with real temp files and verify each rule-removal fault turns red. `SUPPORTED_BLOCKS_V1_PIECE` remains `0`.

## What we learned
- Tracking the assembled brief's SHA-256 on the `__partial__:<step>` try row lets the runner distinguish a plain retry of the same input from a revisit with a new version of input work without adding a separate table.
- Recording pre-run file baselines before mutations lets deleted files display what was in them (scrubbed with `private_values`) rather than an empty summary.

## Keep doing
- Use production `RunnerFaults` switches (never test-input tweaks) for rule-removal mutation proofs so every assertion is proved against the real production code path.
