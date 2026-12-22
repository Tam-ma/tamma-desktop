---
schema: 1
kind: pr
pr: 1058
title: Require explicit answered_by on brain.run.respond, CLI, and remote devruns/requirements
date: 2026-12-22
session: 3a293411-28c2-420d-8eea-a8cd2d2e495b
agent: antigravity
---

## What happened
Closed all three default-to-`user` approval attribution paths on Desktop so omitted or automated wait responses are never silently sent to Brain as `answered_by: "user"` (matching Elsa engine 5's `answered_by: user` check in `Tam-ma/tamma#793`):
- **`brain.run.respond` (`crates/tamma-brain-client/src/service.rs`):** made `RunRespondParams.answered_by` a required `AnsweredBy` field and removed `unwrap_or(AnsweredBy::User)`. Desktop UI (`apps/desktop/src-tauri/src/daemon_ops.rs`) hard-codes `"user"`; omitting or passing `null` is now rejected before reaching `/v1/workflows/respond`.
- **CLI (`crates/tamma-cli/src/cli.rs`):** removed `default_value_t = AnsweredByArg::User` on `tamma ai run respond --answered-by`, making `--answered-by user|auto` mandatory so script omissions fail with exit 2 instead of silently sending `"user"`.
- **Remote debug & coding runs (`crates/tamma-workflows/src/devruns/`, `crates/tammad/src/brain_devruns.rs`, `crates/tamma-brain-client/src/devruns.rs`):** replaced `by_desktop: bool` (previously inferred from `answer.is_some()`) with an explicit `AnsweredBy`, threaded `row.answered_by` through `DevBackend::respond`, and mapped it via `wire_answered_by`. Orchestrator answers without a note (e.g. `escalate`, `proceed`, `skip`, `no_repro`, bare `retry`) and `debug_handoff` now send `answered_by: "auto"`, while person answers send `"user"`.
- **Requirements (`crates/tammad/src/brain_requirements.rs::wire_answered_by`):** tightened from a denylist (`_ => User`) to an allowlist (`Some("person") => User, _ => Auto`), matching local `requirements::policy`.
- Added regression tests covering omitted/`null` `answered_by` (deserialization, daemon IPC, CLI), registered-agent refusal (`GOVERNANCE.AGENT_FORBIDDEN`) even with a Desktop session, Orchestrator vs person remote devrun attribution (`crates/tammad/src/brain_devruns.rs`), and `wire_answered_by` allowlist behavior.

## What we learned
- Auditing every `AnsweredBy` construction site caught two additional default-to-`user` bugs beyond `service.rs`: `brain_requirements::wire_answered_by` used a `_ => User` denylist, and `brain_devruns::respond` inferred `by_desktop` from `answer.is_some()`, which misattributed Orchestrator devrun answers without a note as `user`.
- `tamma-cli` also defaulted `--answered-by` to `user`, which masked omissions before they ever reached the daemon.
- Note: in unattended benchmark folders (`unattended_origin`), a non-agent local kit may still call `brain.run.respond` with an explicit `answered_by` (`user` or `auto`) so benchmark harnesses can stand in for a person; agent descendants remain blocked unconditionally by peer-PID ancestry (`CODE_AGENT_FORBIDDEN`).

## Keep doing
- Pass `AnsweredBy` explicitly end-to-end and use allowlists (`Some("person") => User, _ => Auto`) rather than booleans or denylist fallbacks whenever attributing wait responses.
