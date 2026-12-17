# Epic D15: Engineer Flow Catalog, Tiered Roles & Owner Sign-Off

**Status:** drafted (awaiting Lawh decisions D-1 through D-9; Wave 0 Local/Lite/Full triage roles and `Local < Lite < Full` nesting already approved)  
**Owner:** workflows & orchestration (`Tamma.ElsaServer`, `tamma-brain`, `tamma-desktop`)  
**Companion docs:** [Product Spec](../../spec/FLOW-CATALOG.md) · [Architecture](../../architecture/FLOW-CATALOG.md) · [Full Mode Spec](../../spec/FULL-MODE-BRAIN-DRIVEN.md) · [Model Routing Spec](../../spec/MODEL-ROUTING.md)

---

## 1. Overview

Epic D15 delivers **119 engineering jobs** across three strictly nested tiers (**Local 16 < Lite 39 < Full 119**), fixes triage roles first (Wave 0), rolls out the **12 ungrouped tiered roles** (`Local 8 ⊆ Lite 9 ⊆ Full 12`), adds shared escalation and computed proofs, and gates final completion on **one-by-one owner approval in Lawh** (Wave 7 — one item per job showing all tier versions side by side with real run evidence).

---

## 2. Build Order by Wave

```mermaid
flowchart LR
    W0["Wave 0: Triage Role Fix<br/>(D15-1..3)"] --> W1["Wave 1: Shared Base<br/>(D15-4..7)"]
    W1 --> W2["Wave 2: First Four<br/>(D15-8..12)"]
    W2 --> W3["Wave 3: Test, Perf & DB<br/>(D15-13..15)"]
    W2 --> W4["Wave 4: Review, Ship, Sec & Support<br/>(D15-16..18)"]
    W2 --> W5["Wave 5: DevOps, SRE & Infra<br/>(D15-19..21)"]
    W2 --> W6["Wave 6: Arch, Docs, Scrum & PM<br/>(D15-22..24)"]
    W3 --> W7["Wave 7: Owner Lawh Review<br/>(D15-25 · 119 jobs)"]
    W4 --> W7
    W5 --> W7
    W6 --> W7
```

---

## 3. Story Index (25 Stories)

| Wave | Story | Title | Flows / Scope | Repos | Priority |
|---|---|---|---|---|---|
| **Wave 0** | [D15-1](story-D15-1/D15-1-canonical-roles-tiered-settings.md) | 12 Canonical Roles, Tiered Settings & Legacy Mapping | Protocol/Desktop/Elsa 12 roles, Settings tier filter, remove `triager`, `executed_role` | `tamma-brain`, `tamma`, `tamma-desktop` | P0 |
| **Wave 0** | [D15-2](story-D15-2/D15-2-full-and-local-triage-roles.md) | Full & Local Triage Role Fix | Fix `desktop-triage` to match `triage-item-cycle` + team split (D-1); Local `adl.triage` on `orchestrator` | `tamma`, `tamma-desktop` | P0 |
| **Wave 0** | [D15-3](story-D15-3/D15-3-lite-triage-and-role-contract-test.md) | Lite Triage Playbook & Executed-Role Contract Test | Add `lite-triage` (`product_owner`) in Lite pack; cross-engine `executed_role` contract test | `tamma-brain`, `tamma`, `tamma-desktop` | P0 |
| **Wave 1** | [D15-4](story-D15-4/D15-4-contract-catalog-nesting-and-events.md) | Contract Catalog, Tier Nesting & End/Event Vocabulary | `flow-catalog.v1.json`, CT-1 (`Local < Lite < Full`), CT-2 (`roles×tier`), terminal ends + `REOPENED`, `BrainCellFlowRegistry` | `tamma-brain`, `tamma`, `tamma-desktop` | P0 |
| **Wave 1** | [D15-5](story-D15-5/D15-5-skills-and-flow-selection.md) | Skills Attachment & Flow Selection (Retire Model Sizing) | `skill` on turns/stages, retire `hub/model_size.rs`, `TaskSignals` + Jev flow fork feeding D14-2 | `tamma-brain`, `tamma`, `tamma-desktop` | P0 |
| **Wave 1** | [D15-6](story-D15-6/D15-6-escalation-and-computed-proofs.md) | Shared Escalation Backbone & Computed Proof Primitives | `escalation` flow (replaces 13 one-way events); coverage, mutation, benchmark, stability, DB & tool proofs | `tamma-brain`, `tamma`, `tamma-desktop` | P0 |
| **Wave 1** | [D15-7](story-D15-7/D15-7-core-orchestrator-tools.md) | Core Orchestrator Tools Parity | Git, PR, CI, search, owners, pinned docs, diagram render, logbook, escalation, cloud, one-shot text tools + SaaS parity | `tamma`, `tamma-desktop` | P1 |
| **Wave 2** | [D15-8](story-D15-8/D15-8-aligned-coding-debug-bisect-flake.md) | Aligned Coding & Debug Flows (Plus Bisect & Flake-Hunt) | `coding`, `debug`, `bisect`, `flake-hunt` (Local/Lite/Full); fix fake SaaS blame/snippets; multi-cycle TDD | `tamma-brain`, `tamma`, `tamma-desktop` | P0 |
| **Wave 2** | [D15-9](story-D15-9/D15-9-test-authoring-coverage-golden.md) | Test Authoring, Measured Coverage & Golden Updates | `test-authoring` (Local/Lite/Full); `coverage-audit`, `golden-update` (Lite/Full); `coverage-policy` (Full) | `tamma-brain`, `tamma`, `tamma-desktop` | P0 |
| **Wave 2** | [D15-10](story-D15-10/D15-10-solution-design-principles-refactor-ux.md) | Solution Design, Design Principles, Refactor & UX Design | `refactor`, `ux-design` (Local/Lite/Full); `design-principles`, `adr` (Lite/Full); `solution-design` (Full) | `tamma-brain`, `tamma`, `tamma-desktop` | P0 |
| **Wave 2** | [D15-11](story-D15-11/D15-11-research-spike-tech-selection.md) | Unified Research, Spike & Tech Selection | `research` (Local/Lite/Full); `spike`, `tech-selection` (Lite/Full) | `tamma-brain`, `tamma`, `tamma-desktop` | P0 |
| **Wave 2** | [D15-12](story-D15-12/D15-12-requirements-plan-spec-split-work.md) | Requirements, Plan, Spec, Split-Work & Work Alignment | `work`, `requirements`, `plan`, `spec` (Local/Lite/Full); `split-work` (Lite/Full) | `tamma-brain`, `tamma`, `tamma-desktop` | P0 |
| **Wave 3** | [D15-13](story-D15-13/D15-13-ui-mobile-backend-concurrency-hygiene.md) | UI, Mobile, Backend Testing, Concurrency & Code Hygiene | `ui-test`, `backend-test`, `concurrency`, `test-plan`, `api-migration`, `feature-flag` (Lite/Full); `mobile-test` (Full) | `tamma-brain`, `tamma`, `tamma-desktop` | P1 |
| **Wave 3** | [D15-14](story-D15-14/D15-14-perf-load-and-ci-gate.md) | Performance Investigation, Load Testing & CI Perf Gate | `perf-investigation` (Lite/Full); `load-test`, `perf-regression-gate` (Full) | `tamma-brain`, `tamma`, `tamma-desktop` | P1 |
| **Wave 3** | [D15-15](story-D15-15/D15-15-database-flows-and-access.md) | Database Operations, Profiling, Health, Restore & Access | `data-model-design` (Lite/Full); `db`, `db-profile`, `db-health`, `restore-drill`, `add-logging`, `server-access`, `user-data-access` (Full) | `tamma-brain`, `tamma`, `tamma-desktop` | P1 |
| **Wave 4** | [D15-16](story-D15-16/D15-16-pr-review-git-parity-and-release.md) | PR Review, Git Parity & Release/Ship Flows | `git-commit-push`, `repo-hygiene` (Local/Lite/Full); `branch-sync`, `branch-cleanup`, `pr-review-feedback`, `revert`, `backport` (Lite/Full); `pr-review`, `hotfix`, `release`, `flag-rollout` (Full) | `tamma-brain`, `tamma`, `tamma-desktop` | P1 |
| **Wave 4** | [D15-17](story-D15-17/D15-17-incidents-rollback-support-runbooks.md) | Incidents, Rollback, Support Triage, Runbooks & Handover | `incident-response`, `emergency-rollback`, `postmortem`, `support-triage`, `runbook`, `shift-handover` (Full) | `tamma`, `tamma-brain`, `tamma-desktop` | P1 |
| **Wave 4** | [D15-18](story-D15-18/D15-18-security-audits-secrets-sweeps.md) | Security Audits, Threat Models, Secrets & Sweeps | `security-audit`, `security-scan`, `threat-model`, `access-review`, `secret-leak-response`, `secret-rotation`, `dependency-updates`, `regression-management`, `tech-debt-triage` (Full) | `tamma`, `tamma-brain`, `tamma-desktop` | P1 |
| **Wave 5** | [D15-19](story-D15-19/D15-19-onboarding-cicd-containers-previews.md) | Onboarding, CI/CD, Containers, Artifacts & Previews | `new-project` (Local/Lite/Full); `pipeline-setup`, `ci-health`, `ci-maintenance`, `toolchain-upgrade`, `artifact-publish`, `container-image`, `preview-env` (Full) | `tamma-brain`, `tamma`, `tamma-desktop` | P1 |
| **Wave 5** | [D15-20](story-D15-20/D15-20-hosting-deploy-iac-and-infra-ops.md) | Hosting, Deployments, IaC Lifecycle & Infra Ops | `hosting`, `deployment-pipeline`, `iac-drift`, `iac-state`, `decommission`, `host-maintenance`, `cert-watch`, `dns-change`, `access-change` (Full) | `tamma`, `tamma-brain`, `tamma-desktop` | P1 |
| **Wave 5** | [D15-21](story-D15-21/D15-21-sre-reliability-slos-resilience-freeze.md) | SRE Reliability, SLOs, Capacity, Resilience & Freezes | `prod-logging-setup`, `slo-setup`, `reliability-review`, `capacity-review`, `resilience-test`, `toil-automation`, `oncall-setup`, `compliance-evidence`, `change-freeze` (Full) | `tamma`, `tamma-brain`, `tamma-desktop` | P1 |
| **Wave 6** | [D15-22](story-D15-22/D15-22-domain-network-cloud-enterprise-arch.md) | Domain, Network, Cloud & Enterprise (TOGAF) Architecture | `domain-model`, `network-design`, `cloud-architecture`, `enterprise-architecture` (Full) | `tamma`, `tamma-brain`, `tamma-desktop` | P2 |
| **Wave 6** | [D15-23](story-D15-23/D15-23-docs-diagrams-onboarding-meetings.md) | Docs Maintenance, Diagrams, Onboarding & Meetings | `docs-task`, `diagram-update`, `meeting-actions` (Lite/Full); `docs-drift-scan`, `onboarding`, `mentorship` (Full) | `tamma-brain`, `tamma`, `tamma-desktop` | P2 |
| **Wave 6** | [D15-24](story-D15-24/D15-24-scrum-and-project-management.md) | Scrum Ceremonies & Project Management Suite | 8 Scrum flows + 8 PM flows (Full) | `tamma`, `tamma-brain`, `tamma-desktop` | P2 |
| **Wave 7** | [D15-25](story-D15-25/D15-25-owner-lawh-review-and-signoff.md) | Owner One-by-One Flow Review & Lawh Sign-Off | All 119 jobs (one Lawh section per job, all tier versions side by side + real run evidence) | `tamma-desktop`, `tamma`, `tamma-brain` | P0 |

> **PR sizing note:** Stories in Waves 3–6 that span multiple area flows split cleanly into one PR per flow (or 2–3 closely related flows) during execution, each landing with its `flow-catalog.v1.json` entry, Studio seed test, and contract test.

---

## 4. Mandatory Cross-Repo Verification Rules

1. **No flow merges without a contract test** validating its `flow-catalog.v1.json` entry, `executed_role` per step, zero-code wire receipts, and `Local < Lite < Full` nesting.
2. **No flow counts as done until Wave 7 Lawh approval:** Every job is published to Lawh as one section (all tier versions side by side with real run evidence) and approved by the owner.
3. **Depends on D13 & D14:** Model resolution uses D13's per-role model order; Full-mode runtime uses D14's Protocol v3, narration, Stop/Intervene, and zero hardcoded Desktop flow rules.
