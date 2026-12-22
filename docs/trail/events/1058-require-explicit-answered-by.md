---
schema: 1
kind: pr
pr: 1058
title: Require explicit answered_by on brain.run.respond and fail safe in wire_answered_by
date: 2026-12-22
session: 3a293411-28c2-420d-8eea-a8cd2d2e495b
agent: antigravity
---

## What happened
Removed the implicit `AnsweredBy::User` fallback across Brain human-wait responses so missing or unrecognized caller markers can never be attributed to the person (matching Elsa engine 5's `answered_by: user` check in `Tam-ma/tamma#793`):
- Made `RunRespondParams.answered_by` a required `AnsweredBy` field in `crates/tamma-brain-client/src/service.rs` (removing `Option` / `#[serde(default)]` and `unwrap_or(AnsweredBy::User)`). Desktop UI (`daemon_ops.rs`) and CLI (`tamma-cli/src/ops.rs`) already send `"answered_by"` explicitly; omitting it or passing `null` is now refused before reaching `/v1/workflows/respond`.
- Tightened `crates/tammad/src/brain_requirements.rs::wire_answered_by` from a denylist (`orchestrator | automation | late_answer => Auto, _ => User`) to an allowlist (`Some("person" | "user") => User, _ => Auto`), so `None` and unknown markers fail safe to `Auto`.
- Added regression tests covering omitted/`null` `answered_by` rejection at both deserialization (`tamma-brain-client/tests/remote.rs`) and daemon IPC (`tammad/tests/brain/human_answer.rs`), registered-agent refusal with `GOVERNANCE.AGENT_FORBIDDEN` even with a Desktop session when sending `"answered_by": "user"`, and `wire_answered_by` fail-safe mapping.

## What we learned
- `tamma-brain-client/src/service.rs` was not the only default-to-user site: `tammad/src/brain_requirements.rs::wire_answered_by` also used a denylist whose `_` arm mapped `None` and unknown strings to `AnsweredBy::User`.

## Keep doing
- Use explicit allowlists (never denylist `_ => User` fallbacks) whenever mapping local attribution markers onto wire `AnsweredBy::User`.
