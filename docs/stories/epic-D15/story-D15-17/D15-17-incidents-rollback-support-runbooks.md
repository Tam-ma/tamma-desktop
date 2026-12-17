# Story D15-17: Incidents, Rollback, Support Triage, Runbooks & Shift Handover

**Wave:** 4 (Review, Ship, Security & Support) · **Priority:** P1 · **Repos:** `tamma`, `tamma-brain`, `tamma-desktop`

## User Story

As an **on-call engineer or SRE handling live incidents and user reports**,  
I want end-to-end flows for incident response, standalone rollback, postmortems, support triage, executable runbooks, and shift handovers,  
So that production issues are mitigated safely, logged cleanly, and handed over without dropped context.

## Scope

- **`incident-response` (Full — grows Story 41-22 `incident-response`):**
  - Add live alert triage, severity/roles (`sre`), redacted telemetry gathering, gated mitigation choices (`emergency-rollback`, flag-off, `revert`, `hotfix`, `runbook(follow)`), status update cadence (`tech_writer`), root cause (`sre`, `developer`), `postmortem`, and `runbook(write)` follow-up; bridge to Desktop chat narration.
- **`emergency-rollback` (Full — grows Story 41-31 `emergency-rollback`):**
  - Keep mandatory level-95 human gate and superseded-release recheck; add post-rollback smoke verification (`tester`) and Desktop bridge narration.
- **`postmortem` (Full — promotes Story 41-22 `incident-postmortem`):**
  - Build timeline from DCB events (`orchestrator`) → blameless postmortem (`sre`) → multi-role review (`reviewer`, `developer`, `product_owner`) → file tracked action issues with owners & due dates.
- **`support-triage` (Full):**
  - Intake report + ask missing repro (`product_owner`, skill `support`) → duplicate search (`researcher`) → impact severity with response SLA + area + owner routing (`product_owner`) → reporter ack (`tech_writer`) → hand off to `triage` or `incident-response` (sev1/2).
- **`runbook` (Full):**
  - Modes: `write` (via `docs-task`), `follow` (one gated step at a time by `sre`, each check output logged to on-call logbook, stop and escalate via `escalation` on failed check), `review` (diff against live system → update PR), `rehearse` (safe-env game day → fix PR).
- **`shift-handover` (Full, scheduled at shift end):**
  - Gather shift log (`log.search`), open incidents, and open escalations (`orchestrator`) → draft handover note (`sre`) → next on-call human acknowledges.

## Acceptance Criteria

1. `incident-response` narrates every mitigation step in chat, enforces human gates before every prod mitigation, and automatically triggers `postmortem` and runbook updates.
2. `runbook(follow)` executes strictly one gated step at a time, logs each check result, and routes any failed check into `escalation`.
3. `support-triage` detects duplicates, assigns impact severity + SLA + owner, and escalates sev1/2 straight to `incident-response`.
4. `shift-handover` waits for explicit next on-call acknowledgement before closing.

## Contract Test

- **`wave4_incidents_support_runbooks_contract` (all 3 repos):** Tests `runbook(follow)` step-by-step gating and fail-to-`escalation`; verifies `emergency-rollback` refuses execution without human approval or if superseded; asserts `support` skill attachment (**D-5**) and `executed_role` across all 6 flows.

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-7](../story-D15-7/D15-7-core-orchestrator-tools.md), [D15-16](../story-D15-16/D15-16-pr-review-git-parity-and-release.md) · Lawh decision **D-5**
