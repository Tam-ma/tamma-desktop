# Story D15-21: SRE Reliability, SLOs, Capacity, Resilience, Compliance & Freezes

**Wave:** 5 · **Priority:** P1 · **Repos:** `tamma`, `tamma-brain`, `tamma-desktop`

## Behaviour

1. **`prod-logging-setup` & `slo-setup` (Full):** Checked dashboards, SLO burn-rate alerts, and retention policy (`prod-logging-setup`); telemetry SLIs, PO-agreed SLOs, and human-approved error-budget policy (`slo-setup`).
2. **`reliability-review`, `capacity-review`, `toil-automation` (Full):** Monthly service review of SLOs, overdue postmortem actions, alert noise, toil, and capacity (`reliability-review`); metrics, storage growth, autoscale fit, and cloud spend fulfilling allowlisted `capacity-review`; automate top toil item and prove toil-hours drop (`toil-automation`).
3. **`resilience-test`, `oncall-setup`, `compliance-evidence`, `change-freeze` (Full):** Non-prod `chaos`/`game-day` compared against SLOs (`resilience-test`); rotation/paging/handover schedule (`oncall-setup`); audit pack compiled strictly from DCB events (`compliance-evidence`); calendar freeze holding non-urgent deploy/infra gates with `escalation` exceptions (`change-freeze`).

## Evidence & Contract Test

| Job | Measurable result | Failure case |
|---|---|---|
| `prod-logging-setup` | Dashboards, SLO burn-rate alerts, and retention policy checked and applied | Alerts with missing burn-rate threshold or unverified retention policy |
| `slo-setup` | Telemetry SLIs measured, PO-agreed SLOs documented, human-approved error-budget policy saved | Publishing SLOs without PO agreement or human error-budget approval |
| `reliability-review` | Monthly report cites real SLOs, overdue postmortem actions, alert noise, toil, and capacity metrics | Omitting overdue postmortem actions or fabricating SLO numbers |
| `capacity-review` | Allowlisted schedule resolves in Elsa; metrics, storage growth, autoscale fit, and cloud spend reported | Schedule ID unresolved or missing storage/cost forecast |
| `toil-automation` | Top toil item automated with computed before/after toil-hours drop | Claiming toil reduction without before/after measurement |
| `resilience-test` | Non-prod `chaos`/`game-day` executed with env gate and compared against SLOs | Running chaos against prod or bypassing env gate |
| `oncall-setup` | Rotation, paging escalation, and handover schedule verified and saved | Saving a schedule with uncovered gaps or missing escalation target |
| `compliance-evidence` | Audit pack cites real DCB event IDs for every control check | Fabricating an unanchored control check without event IDs |
| `change-freeze` | Active freeze returns `"hold"` to non-urgent `deployment-pipeline` runs; only `escalation`-approved exception passes | Non-urgent deploy bypassing active freeze without an `escalation` exception |

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-17](../story-D15-17/D15-17-incidents-rollback-support-runbooks.md), [D15-20](../story-D15-20/D15-20-hosting-deploy-iac-and-infra-ops.md)
