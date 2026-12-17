# Story D15-6: Escalation Backbone, Stop Guard, Control-Plane Parity & Computed Proofs

**Wave:** 1 · **Priority:** P0 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## Behaviour

1. **Shared `escalation` flow:** Replaces 13 one-way `*.ESCALATED` events with `ESCALATION.OPENED` → `REMINDED` / `TIER_RAISED` → `RESOLVED` (clearing `tamma:needs-human`). **Hard Stop guard:** if the user Stopped/cancelled the source run before or during escalation, `ESCALATION.RESOLVED` **never auto-resumes** the source run; it keeps `FLOW.INTERRUPTION.RECORDED` open until the user explicitly chooses **Continue** or **Leave it**.
2. **Offline Local & Lite control-plane parity:** Wire canonical `ORC.MESSAGE.APPENDED` narration, Stop (`CancellationToken` + `FLOW.INTERRUPTION.RECORDED`), mid-run Intervention (Local stage steer/skip; Lite step-boundary steer/skip), Refusal (insist-never-force + hard local safety invariants), and delayed Interruption Follow-Up across Local and Lite matching Full.
3. **Computed Proof-of-Done receipts:** Implement Desktop/runner calculators and `deny_unknown_fields` wire structs for `coverage`, `mutation`, `perf_delta`, `stability`, `db_proof`, and `tool_proof`.

## Evidence & Contract Test (`CT-4`, `CT-7`)

| Deliverable / Job | Measurable result | Failure case |
|---|---|---|
| `escalation` lifecycle & Stop guard (`CT-7`) | Across **Local, Lite, and Full**: Narration → Stop during active escalation → `ESCALATION.RESOLVED` (clears `needs-human`) → Daemon restart → Delayed follow-up asks *Continue or Leave it* with **0 auto-resumed turns** | Source run auto-resuming on escalation resolve or after daemon restart |
| Cross-tier Refusal & Intervene (`CT-7`) | Local, Lite, and Full narrate start/steps, honour mid-run steer/skip, insist once on risky skip then respect choice, and refuse broken pin / secret push unconditionally | Silent run, forced override on user decline, or bypassed local safety invariant |
| Computed proof receipts (`CT-4`) | Coverage, mutation, benchmark delta, stability, DB count, and tool proofs compute exact numbers from real command output fixtures | Path, secret, free-text, or unknown field crossing the wire |

## Dependencies

- [D15-4](../story-D15-4/D15-4-contract-catalog-nesting-and-events.md) · D14-3 / D14-6 ([PR #856](https://github.com/Tam-ma/tamma-desktop/pull/856))
