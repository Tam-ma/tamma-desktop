# Story D15-17: Incidents, Rollback, Support Triage, Runbooks & Shift Handover

**Wave:** 4 · **Priority:** P1 · **Repos:** `tamma`, `tamma-brain`, `tamma-desktop`

## Behaviour

1. **`incident-response` (Full — grows Story 41-22):** Alert triage, severity/roles (`sre`), redacted telemetry, gated mitigations (`emergency-rollback`, flag-off, `revert`, `hotfix`, `runbook(follow)`), status cadence (`tech_writer`), RCA, `postmortem`, `runbook(write)`; Desktop chat narration.
2. **`emergency-rollback` (Full — grows Story 41-31):** Prod-only rollback with mandatory human approval (`deploy.rollback.production` (101)), superseded-release recheck, post-rollback smoke check (`tester`), and Desktop bridge.
3. **`postmortem` (Full — promotes 41-22 sub-flow):** Timeline from DCB events → blameless postmortem (`sre`) → panel review → tracked follow-up issues with owners & due dates.
4. **`support-triage` (Full):** Intake + missing repro (`product_owner`, skill `support`) → dupe search (`researcher`) → impact severity + SLA + owner → reporter ack (`tech_writer`) → hand to `triage` or `incident-response` (sev1/2).
5. **`runbook` (Full):** Keep existing `docs-task` `docType=runbook` write mode (`DocsWork.cs:32-37`); add `follow` (one gated step at a time, each logged, failed check routes to `escalation`), `review` (diff vs. live → PR), and `rehearse` (safe env → fix PR).
6. **`shift-handover` (Full, scheduled):** Gather shift log + open incidents/escalations → handover note (`sre`) → next on-call acknowledges.

## Evidence & Contract Test

| Job | Measurable result | Failure case |
|---|---|---|
| `incident-response` | Severity/roles assigned, redacted telemetry gathered, gated mitigation logged, status updates sent, RCA/postmortem filed | Running an unapproved prod mitigation or leaking raw secrets/PII in telemetry |
| `emergency-rollback` | Mandatory human approval (`deploy.rollback.production` (101)) + superseded-release recheck + post-rollback `tester` smoke pass | Executing without human approval or rolling back over a newer live release |
| `postmortem` | Timeline built from DCB events, blameless doc reviewed by panel, follow-up issues created with owners & due dates | Fabricating timeline entries without event IDs or omitting follow-up owners |
| `support-triage` | Severity, SLA, owner set; reporter ack drafted; sev1/2 routed to `incident-response`, non-sev1/2 to `triage` | Dropping sev1/2 into regular `triage` or closing without SLA/owner |
| `runbook` | `write` produces `docType=runbook`; `follow` logs each gated step check sequentially; `review`/`rehearse` open fix PR | `follow` advancing past a failed step check instead of calling `escalation` |
| `shift-handover` | Handover summary compiled from shift log + open incidents/escalations with next on-call acknowledgement | Closing handover without next on-call ack or omitting an open sev1/2 incident |

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-7](../story-D15-7/D15-7-core-orchestrator-tools.md), [D15-16](../story-D15-16/D15-16-pr-review-git-parity-and-release.md) · Lawh decision **D-5**
