---
schema: 1
kind: pr
pr: 1057
title: Handle WORKFLOW.NOT_AVAILABLE with plain copy and no fallback
date: 2026-12-22
session: 3a293411-28c2-420d-8eea-a8cd2d2e495b
agent: antigravity
---

## What happened
Added first-class handling for the Brain gateway's `WORKFLOW.NOT_AVAILABLE` refusal code:
- Added `ErrorCode::WorkflowNotAvailable` (`"WORKFLOW.NOT_AVAILABLE"`) in `tamma-brain-client` (`protocol.rs`, `error.rs`, `protocol_contract.rs`), non-transient so held-back flows fail once without retry or silent fallback.
- Mapped `ErrorCode::WorkflowNotAvailable` in `tammad` (`brain_exec.rs`, `ipc/brain.rs`) to `"This flow is not available yet."` instead of echoing raw server text.
- Mapped `"WORKFLOW.NOT_AVAILABLE"` to `"notAvailable"` guidance in Desktop UI (`tamma-ai.ts`, `catalog.en.ts`, `catalog.ar.ts`, `wave14c.test.ts`) and pinned verbatim code surfacing in `daemon_ops.rs`.

## What we learned
- `apps/desktop/src-tauri/src/daemon_ops.rs` already forwards any `"WORKFLOW."` code family verbatim via `SURFACED_CODE_FAMILIES`, so adding `ErrorCode::WorkflowNotAvailable` in `tamma-brain-client` plus `"notAvailable"` guidance in `tamma-ai.ts` and the i18n catalogs wires the whole path from HTTP response to the UI banner without leaking server error text.
