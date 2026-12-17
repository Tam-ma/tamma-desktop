# Story D15-21: SRE Reliability, SLOs, Capacity, Resilience, Compliance & Freezes

**Wave:** 5 · **Priority:** P1 · **Repos:** `tamma`, `tamma-brain`, `tamma-desktop`

## Behaviour

1. **`prod-logging-setup` & `slo-setup` (Full):** Checked dashboards, SLO burn-rate alerts, and retention policy (`prod-logging-setup`); telemetry SLIs, PO-agreed SLOs, and human-approved error-budget policy (`slo-setup`).
2. **`reliability-review`, `capacity-review`, `toil-automation` (Full):** Monthly service review of SLOs, overdue postmortem actions, alert noise, toil, and capacity (`reliability-review`); metrics, storage growth, autoscale fit, and cloud spend fulfilling allowlisted `capacity-review`; automate top toil item and prove toil-hours drop (`toil-automation`).
3. **`resilience-test`, `oncall-setup`, `compliance-evidence`, `change-freeze` (Full):** Non-prod `chaos`/`game-day` compared against SLOs (`resilience-test`); rotation/paging/handover schedule (`oncall-setup`); audit pack compiled strictly from DCB events (`compliance-evidence`); calendar freeze holding non-urgent deploy/infra gates with `escalation` exceptions (`change-freeze`).

## Evidence & Contract Test

- **Measurable result:** `change-freeze` returns `"hold"` to non-urgent `deployment-pipeline` runs and passes only an `escalation`-approved exception; `compliance-evidence` cites real DCB event IDs per control; `capacity-review` resolves allowlisted schedule ID; `toil-automation` records before/after toil hours.
- **Failure cases:** Non-urgent deploy bypassing active `change-freeze`, `resilience-test` running on prod or without env gate, or `compliance-evidence` fabricating an unanchored control check fails CI.

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-17](../story-D15-17/D15-17-incidents-rollback-support-runbooks.md), [D15-20](../story-D15-20/D15-20-hosting-deploy-iac-and-infra-ops.md)
