---
schema: 1
kind: pr
pr: 1074
title: Engine 12 tracker_action file_issue, HaltCode::Cancelled, 4 MiB response cap, and Full catalog contract pin
date: 2026-12-22
session: 3a293411-28c2-420d-8eea-a8cd2d2e495b
agent: antigravity
---

## What happened
Implemented Engine 12 `tracker_action` (`file_issue`) execution and `HaltCode::Cancelled` handling in `tamma-brain-client` and `tammad`, pinned the `Tam-ma/tamma-brain` contract (`2aa7f747`) with Full catalog coverage, raised `MAX_RESPONSE_BYTES` to 4 MiB for compiled-prompt fan-out responses (with boundary tests), and preserved baseline Settings roles when a catalog is empty or entirely unavailable.

## What we learned
- Propagating a trailing `tracker_action` step's `action_outcome`, validating raw issue titles before scrubbing, and rejecting explicit `null` labels prevented silent malformed issue filings.
- Raising `MAX_RESPONSE_BYTES` to 4 MiB (not 2 MiB) is required because JSON escaping can roughly double a 1.2 MiB 8-child compiled-prompt fan-out payload.
- Rebased cleanly onto `origin/main` right after PR #1071 (`2b6ae6a1a`) with zero conflicts.
