# Story D15-20: Hosting, Deployments (Env-Scoped Recovery), IaC & Infra Ops

**Wave:** 5 · **Priority:** P1 · **Repos:** `tamma`, `tamma-brain`, `tamma-desktop`

## Behaviour

1. **`hosting` (Full — extends SaaS `hosting`):** Attach real IaC tool plan to PR, verify post-apply empty plan, cover Dockerfiles/k8s/Helm, deploy QA/UAT alongside dev/staging/prod, and run prod-readiness checklist (`sre`, `tester`).
2. **`deployment-pipeline` (Full — env-scoped recovery):** Chart/compose-aware deploy with freeze check, change record, optional canary (`sre`), and mandatory smoke test (`tester`) after every env. **On smoke failure:**
   - **Non-prod (`dev`, `qa`, `uat`, `staging`):** Runs an **env-scoped revert** (`devops`) for that environment only—**never** calls production `emergency-rollback`.
   - **Prod:** Opens `emergency-rollback`, which **always** requires mandatory level-95 human approval (never auto-executes a prod rollback).
3. **`iac-drift`, `iac-state`, `decommission` (Full):** Scheduled read-only drift/parity/GitOps plan (`iac-drift`); human-approved locked state op + empty plan (`iac-state`); inventory → drain & archive → human approval → IaC destroy → DNS/secret cleanup → docs (`decommission`).
4. **`host-maintenance`, `cert-watch`, `dns-change`, `access-change` (Full):** Wave patching/OS upgrade non-prod first (`host-maintenance`); daily TLS expiry check + renew/file + verify (`cert-watch`); lower TTL → prod human gate → apply → external verify → restore TTL (`dns-change`); `pentester` least-privilege check → owner approval → IaC apply → expiry reminder (`access-change`).

## Evidence & Contract Test

- **Measurable result:** Non-prod smoke failure reverts only that non-prod env with zero calls to `emergency-rollback`; prod smoke failure pauses on `emergency-rollback` human approval; `hosting` & `iac-state` emit `tool_proof` confirming empty post-apply plan; `dns-change` & `cert-watch` verify external resolution/cert.
- **Failure cases:** Staging/QA smoke failure invoking prod `emergency-rollback`, prod rollback executing without human approval, `iac-drift` mutating state, or prod `decommission`/`dns-change`/`access-change` bypassing human approval fails CI.

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-17](../story-D15-17/D15-17-incidents-rollback-support-runbooks.md), [D15-19](../story-D15-19/D15-19-onboarding-cicd-containers-previews.md)
