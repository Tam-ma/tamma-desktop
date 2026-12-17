# Story D15-21: SRE Reliability, SLOs, Capacity, Resilience, Compliance & Freezes

**Wave:** 5 (DevOps, SRE & Infrastructure) · **Priority:** P1 · **Repos:** `tamma`, `tamma-brain`, `tamma-desktop`

## User Story

As an **SRE keeping production reliable and auditable**,  
I want dedicated Full flows for production logging, SLIs/SLOs/error budgets, monthly reliability reviews, capacity/cost reviews, chaos/game-day resilience tests, toil automation, on-call setup, compliance evidence packs, and change freezes,  
So that reliability is measured against real targets and audit evidence comes straight from DCB events.

## Scope

- **`prod-logging-setup` (Full — extends SaaS `prod-logging-setup`):** Make dashboards, alert rules, and retention policy checked outputs; connect to SLO burn-rate alerts once `slo-setup` exists; bring to Desktop cell.
- **`slo-setup` (Full):** Define user-facing SLIs from telemetry (`sre`) → agree SLOs with `product_owner` → burn-rate alerts & golden-signal dashboard (`sre`, `devops`) → error-budget policy approved by human.
- **`reliability-review` (Full, monthly per service):** Collect SLO & error-budget status, incidents & overdue postmortem actions, alert noise, toil hours, and capacity (`sre`) → rank & file issues (`orchestrator`).
- **`capacity-review` (Full — fulfills allowlisted `capacity-review` schedule):** Read metrics, storage growth, autoscale fit, and cloud spend vs. budget (`sre`, `devops`) → file shortfall and rightsizing issues.
- **`resilience-test` (Full):** Modes `chaos` / `game-day` (load is `load-test`): pick scenario (`sre`) → non-prod env gate (human) → inject/run → compare recovery with SLOs (`sre`) → debrief & file issues.
- **`toil-automation` (Full):** Take top toil item from `reliability-review` (`sre`) → design & ship automation PR (`devops`/`developer`, `tester`) → measure toil-hours drop (`sre`).
- **`oncall-setup` (Full):** Team & hours (`sre`, human) → rotation, overrides, paging wiring (`sre`) → schedule handover feeding `shift-handover` (`orchestrator`) → test page.
- **`compliance-evidence` (Full):** Map controls (`pentester`) → query DCB events for approvals, scans, gates, access reviews, and restore drills (`orchestrator`) → compile evidence pack (`tech_writer`) → file gaps.
- **`change-freeze` (Full):** Open calendar freeze (`orchestrator`) so deployment/infra gates answer "hold" for non-urgent changes → route urgent exceptions through `escalation` → close freeze cleanly.

## Acceptance Criteria

1. `capacity-review` fulfills the allowlisted schedule ID with real storage, autoscale, and cost findings.
2. `change-freeze` blocks non-urgent `deployment-pipeline` / `hosting` mutations while allowing `escalation`-approved exceptions.
3. `compliance-evidence` derives every evidence item directly from recorded DCB events (never fabricated prose).
4. `resilience-test` enforces a non-prod gate and compares recovery metrics against declared SLOs.

## Contract Test

- **`wave5_sre_reliability_compliance_contract` (all 3 repos):** Tests `change-freeze` hold + exception path, verifies `compliance-evidence` cites real DCB event IDs, verifies `sre`/`devops`/`pentester` `executed_role`, and checks `CT-6` Studio editability.

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-17](../story-D15-17/D15-17-incidents-rollback-support-runbooks.md), [D15-20](../story-D15-20/D15-20-hosting-deploy-iac-and-infra-ops.md)
