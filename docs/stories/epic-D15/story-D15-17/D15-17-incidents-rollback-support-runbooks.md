# Story D15-17: Incidents, Rollback, Support Triage, Runbooks & Shift Handover

**Wave:** 4 · **Priority:** P1 · **Repos:** `tamma`, `tamma-brain`, `tamma-desktop`

## Behaviour

1. **`incident-response` (Full — grows Story 41-22):** Alert triage, severity/roles (`sre`), redacted telemetry, gated mitigations (`emergency-rollback`, flag-off, `revert`, `hotfix`, `runbook(follow)`), status cadence (`tech_writer`), RCA, `postmortem`, `runbook(write)`; Desktop chat narration.
2. **`emergency-rollback` (Full — grows Story 41-31):** Prod-only rollback with mandatory level-95 human approval, superseded-release recheck, post-rollback smoke check (`tester`), and Desktop bridge.
3. **`postmortem` (Full — promotes 41-22 sub-flow):** Timeline from DCB events → blameless postmortem (`sre`) → panel review → tracked follow-up issues with owners & due dates.
4. **`support-triage` (Full):** Intake + missing repro (`product_owner`, skill `support`) → dupe search (`researcher`) → impact severity + SLA + owner → reporter ack (`tech_writer`) → hand to `triage` or `incident-response` (sev1/2).
5. **`runbook` (Full):** Keep existing `docs-task` `docType=runbook` write mode (`DocsWork.cs:32-37`); add `follow` (one gated step at a time, each logged, failed check routes to `escalation`), `review` (diff vs. live → PR), and `rehearse` (safe env → fix PR).
6. **`shift-handover` (Full, scheduled):** Gather shift log + open incidents/escalations → handover note (`sre`) → next on-call acknowledges.

## Evidence & Contract Test

- **Measurable result:** `runbook(follow)` logs every step's check output sequentially; `emergency-rollback` records human approval + post-rollback smoke pass; `support-triage` sets severity/SLA/owner and routes sev1/2 to `incident-response`; `shift-handover` records next on-call ack.
- **Failure cases:** `emergency-rollback` running without human approval or after a newer release went live, `runbook(follow)` advancing past a failed check instead of calling `escalation`, or `shift-handover` closing without acknowledgement fails CI.

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-7](../story-D15-7/D15-7-core-orchestrator-tools.md), [D15-16](../story-D15-16/D15-16-pr-review-git-parity-and-release.md) · Lawh decision **D-5**
