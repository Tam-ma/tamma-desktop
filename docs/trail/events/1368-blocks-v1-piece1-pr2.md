---
schema: 1
kind: pr
pr: 1368
title: Add blocks.v1 piece 1 open-points, pre-start, project areas, and r18 corpus
date: 2026-12-29
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Added `blocks_v1::open_points` (durable work list & open points, points card builder, `more`/`sections` extraction, unfolded status line), `blocks_v1::pre_start` (mandatory pre-start check for step AIs and the Orchestrator, durable start record before launch, single-start yes consumption, local-read grants), `blocks_v1::project_areas` (git-derived folder/count summary scrubbed for private values), and the shared r18 fixture corpus under `crates/tamma-workflows/tests/fixtures/blocks_v1_r18/` with `HASH.txt`. `SUPPORTED_BLOCKS_V1_PIECE` remains `0`.
