# Story D15-6: Shared Escalation Backbone & Computed Proof-of-Done Primitives

**Wave:** 1 (Shared Base) · **Priority:** P0 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## User Story

As a **Tamma user relying on automated flows**,  
I want every escalation to have an owner, tier, SLA, and clean resolution, and every flow's proof of done to be computed by Tamma from real tool runs rather than the model's word,  
So that nothing gets stuck silently on `needs-human` and green checks are trustworthy.

## Scope

- **Shared `escalation` flow (`Tam-ma/tamma` + `tamma-brain` + `tamma-desktop`):**
  - Implement `escalation` workflow replacing the 13 one-way `*.ESCALATED` events: `open-record` (`reasonCode`, `tier`, `target`, `sla_ms`) → `handoff-package` (cause, tried steps, options) → `remind-and-bump-tier` (reusing `WaitReminders`) → `resolve-and-resume` (`resolved_by`, `resolution`, `duration_ms`, removes `tamma:needs-human`, resumes or closes source run).
  - Emit paired `ESCALATION.OPENED` → `ESCALATION.REMINDED` / `ESCALATION.TIER_RAISED` → `ESCALATION.RESOLVED`.
- **Computed Proof-of-Done primitives (`tamma-desktop` `DaemonExecutor`, `tamma-brain-protocol`, `Tamma.ElsaServer`):**
  - Add fact-only, `deny_unknown_fields` proof structs on `StepReceipt`: `coverage` (`line_pct`, `branch_pct`, `diff_pct`, `threshold_met`), `mutation` (`killed`, `survived`, `score_pct`), `perf_delta` (`metric`, `before`, `after`, `stdev`, `beyond_noise`), `stability` (`runs`, `failures_before`, `failures_after`, `race_clean`), `db_proof` (`dry_run_rows`, `applied_rows`, `backup_age_h`, `rto_s`), `tool_proof` (`check_kind`, `passed`, `before_count?`, `after_count?`).
  - Implement local coverage parser (`lcov`, `cobertura`, `llvm-cov`, `c8`, `coverlet`, `go -cover`), seeded-mutant runner (generalizing `exact_proof`), and N-run benchmark stats calculator in Desktop.

## Acceptance Criteria

1. Raising an escalation from any workflow creates a tracked record, sends reminders, bumps tier on SLA breach, and on resolution removes `tamma:needs-human` and resumes or closes the source run.
2. Coverage, mutation, benchmark, stability, DB count, and tool proofs are computed from real command output on Desktop/runner—never parsed from LLM prose.
3. Zero source code, file paths, or secrets appear in any proof receipt sent to Brain.

## Contract Test

- **`escalation_lifecycle_and_proof_privacy_contract` (all 3 repos):** Drives `ESCALATION.OPENED → REMINDED → TIER_RAISED → RESOLVED` verifying `needs-human` cleanup and source resume; fuzzes all proof receipt structs with `deny_unknown_fields` and path/secret negative tests (`CT-4`).

## Dependencies

- [D15-4](../story-D15-4/D15-4-contract-catalog-nesting-and-events.md) · D14-6
