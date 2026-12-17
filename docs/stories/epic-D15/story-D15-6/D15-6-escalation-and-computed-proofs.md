# Story D15-6: Escalation Backbone, Stop Guard, Control-Plane Parity & Computed Proofs

**Wave:** 1 · **Priority:** P0 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## Behaviour

1. **Shared `escalation` flow:** Replaces 13 one-way `*.ESCALATED` events with `ESCALATION.OPENED` → `REMINDED` / `TIER_RAISED` → `RESOLVED` (clearing `tamma:needs-human`). **Hard Stop guard:** if the user Stopped/cancelled the source run before or during escalation, `ESCALATION.RESOLVED` **never auto-resumes** the source run; it keeps `FLOW.INTERRUPTION.RECORDED` open until the user explicitly chooses **Continue** or **Leave it**.
2. **Offline Local & Lite control-plane parity:** Wire canonical `ORC.MESSAGE.APPENDED` narration, Stop (`CancellationToken` + `FLOW.INTERRUPTION.RECORDED`), mid-run Intervention (Local stage steer/skip; Lite step-boundary steer/skip), Refusal (insist-never-force + hard local safety invariants), and delayed Interruption Follow-Up across Local and Lite matching Full.
3. **Computed Proof-of-Done receipts:** Implement Desktop/runner calculators and `deny_unknown_fields` wire structs for `coverage`, `mutation`, `perf_delta`, `stability`, `db_proof`, and `tool_proof`.

## Evidence & Contract Test (`CT-4`, `CT-7`)

- **Measurable result:** `CT-7` runs the exact scenario across **Local, Lite, and Full**: Narration → Stop during active escalation → Escalation resolves → Daemon restart → Delayed follow-up asks *Continue or Leave it* with **zero auto-resume**, plus Refusal insist-never-force check. `CT-4` validates every proof receipt computes numbers from real command fixtures.
- **Failure cases:** Resuming a Stopped run on escalation resolution or daemon restart, sending any path/secret/unknown field on a proof receipt, or skipping Stop/Refusal narration on Local or Lite fails CI.

## Dependencies

- [D15-4](../story-D15-4/D15-4-contract-catalog-nesting-and-events.md) · D14-3 / D14-6 ([PR #856](https://github.com/Tam-ma/tamma-desktop/pull/856))
