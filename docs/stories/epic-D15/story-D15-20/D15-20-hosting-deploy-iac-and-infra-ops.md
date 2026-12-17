# Story D15-20: Hosting, Deployments, IaC Lifecycle & Infrastructure Operations

**Wave:** 5 (DevOps, SRE & Infrastructure) · **Priority:** P1 · **Repos:** `tamma`, `tamma-brain`, `tamma-desktop`

## User Story

As a **DevOps / infrastructure engineer managing live environments**,  
I want safe IaC-driven hosting, multi-environment deployments with smoke tests and canaries, drift detection, state ops, decommissioning, patching, cert renewal, DNS changes, and IAM access changes,  
So that infrastructure stays in sync with code and every production mutation is gated and verified.

## Scope

- **`hosting` (Full — extends SaaS `hosting`):** Attach real IaC tool plan (`terraform plan` / `pulumi preview`) to PR, add post-apply empty-plan verification, cover Dockerfiles/k8s/Helm manifests, deploy QA and UAT alongside dev/staging/prod, and add a prod-readiness checklist stage (`sre`, `tester`).
- **`deployment-pipeline` (Full — extends SaaS `deployment-pipeline`):** Add Helm/compose-aware deploy, mandatory post-deploy smoke test after every environment (`tester`) triggering `emergency-rollback` on failure, optional canary stage (`sre`), change record per prod deploy, and `change-freeze` check.
- **`iac-drift` (Full, scheduled):** Read-only plan + env parity & GitOps sync check per env (`devops`) → classify manual change vs. pending code → file issue or reconcile PR.
- **`iac-state` (Full):** Plan state move/import/migrate (`devops`) → mandatory human approval → execute under lock → verify empty plan.
- **`decommission` (Full):** Inventory infra/DNS/secrets/data/dashboards/alerts (`sre`, `devops`) → drain traffic & archive data (`sre`) → mandatory human approval → destroy via IaC & clean up DNS/secrets (`devops`) → update docs (`tech_writer`).
- **`host-maintenance` (Full):** Modes `patch` / `os-upgrade`: roll out in waves (non-prod first) → approval per env → apply (`devops`) → health & smoke (`sre`) → continue or halt.
- **`cert-watch` (Full, daily):** Check days to expiry per domain (`sre`) → auto-renew where supported else file issue (`devops`/`orchestrator`) → verify new cert served (`sre`).
- **`dns-change` (Full):** Lower TTL (`devops`) → mandatory human approval for prod → apply record → verify external resolution (`sre`) → restore TTL (`devops`).
- **`access-change` (Full):** Permanent IAM/repo/cloud access request → least-privilege check (`pentester`) → owner/admin approval → apply via IaC (`devops`) → audit record + expiry reminder.

## Acceptance Criteria

1. `hosting` and `iac-state` verify an empty post-apply plan (`tool_proof.passed == true`); `iac-drift` never mutates live state on its read-only check.
2. `deployment-pipeline` runs smoke tests after every env, respects active `change-freeze` windows, and auto-triggers `emergency-rollback` on smoke failure.
3. `decommission`, `iac-state`, `access-change`, prod `dns-change`, and prod `host-maintenance` always enforce human approval before applying.

## Contract Test

- **`wave5_hosting_deploy_iac_ops_contract` (all 3 repos):** Tests human-gate enforcement on prod destroy/state/DNS/IAM/patch, empty-plan proof validation, freeze-window hold behavior, `executed_role` (`devops`, `sre`, `pentester`, `tester`), and `CT-6` Studio editability.

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-17](../story-D15-17/D15-17-incidents-rollback-support-runbooks.md), [D15-19](../story-D15-19/D15-19-onboarding-cicd-containers-previews.md)
