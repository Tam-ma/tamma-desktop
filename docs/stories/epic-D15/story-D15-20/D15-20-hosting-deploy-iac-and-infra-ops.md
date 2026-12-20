# Story D15-20: Hosting, Deployments (Env-Scoped Recovery), IaC & Infra Ops

**Wave:** 5 · **Priority:** P1 · **Repos:** `tamma`, `tamma-brain`, `tamma-desktop`

## Behaviour

1. **`hosting` (Full — extends SaaS `hosting`):** Attach real IaC tool plan to PR, verify post-apply empty plan, cover Dockerfiles/k8s/Helm, deploy QA/UAT alongside dev/staging/prod, and run prod-readiness checklist (`sre`, `tester`).
2. **`deployment-pipeline` (Full — env-scoped recovery):** Chart/compose-aware deploy with freeze check, change record, optional canary (`sre`), and mandatory smoke test (`tester`) after every env. **On smoke failure:**
   - **Non-prod (`dev`, `qa`, `uat`, `staging`):** Runs an **env-scoped revert** (`devops`) for that environment only—**never** calls production `emergency-rollback`.
   - **Prod:** Opens `emergency-rollback`, which **always** requires mandatory human approval (`deploy.rollback.production` (101); never auto-executes a prod rollback).
3. **`iac-drift`, `iac-state`, `decommission` (Full):** Scheduled read-only drift/parity/GitOps plan (`iac-drift`); human-approved locked state op + empty plan (`iac-state`); inventory → drain & archive → human approval → IaC destroy → DNS/secret cleanup → docs (`decommission`).
4. **`host-maintenance`, `cert-watch`, `dns-change`, `access-change` (Full):** Wave patching/OS upgrade non-prod first (`host-maintenance`); daily TLS expiry check + renew/file + verify (`cert-watch`); lower TTL → prod human gate → apply → external verify → restore TTL (`dns-change`); `pentester` least-privilege check → owner approval → IaC apply → expiry reminder (`access-change`).

## Evidence & Contract Test

| Job | Measurable result | Failure case |
|---|---|---|
| `hosting` | Real IaC plan attached to PR, empty post-apply plan (`tool_proof`), QA/UAT/dev/staging/prod + prod-readiness checklist | Applying without attached plan or accepting non-empty post-apply drift |
| `deployment-pipeline` | Freeze check, change record, optional canary, mandatory smoke; non-prod smoke fail runs env-scoped revert (**0** `emergency-rollback` calls); prod smoke fail pauses on `emergency-rollback` human approval | Staging/QA/dev smoke failure invoking prod `emergency-rollback`, or prod rollback executing without human approval |
| `iac-drift` | Scheduled read-only drift/parity/GitOps plan files issue on non-empty diff | Mutating infra state during a drift check |
| `iac-state` | Human-approved locked state op completes with empty post-op plan (`tool_proof`) | Running state surgery without human approval or leaving plan drift |
| `decommission` | Inventory → drain & archive → human approval → IaC destroy → DNS/secret cleanup → docs | Destroying infra without human approval or leaving orphaned DNS/secrets |
| `host-maintenance` | Non-prod wave patched & verified before prod wave with zero unscheduled outage | Patching prod before non-prod wave passes health checks |
| `cert-watch` | Daily TLS expiry check renews or files issue and verifies live cert post-renew | Missing an expiring cert within threshold or failing to verify renewed cert |
| `dns-change` | Lower TTL → prod human gate → apply → external DNS verify → restore TTL | Applying prod DNS change without human approval or skipping external verify |
| `access-change` | `pentester` least-privilege check → owner approval → IaC apply → expiry reminder | Applying over-broad IAM grant or bypassing owner approval |

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-17](../story-D15-17/D15-17-incidents-rollback-support-runbooks.md), [D15-19](../story-D15-19/D15-19-onboarding-cicd-containers-previews.md)
