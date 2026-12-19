# Epic D15: Engineer Flow Catalog, Tiered Roles & Owner Sign-Off

**Status:** Ready for implementation (Owner Lawh decisions recorded: 7 decided, 6 withdrawn — `project-manager` D-3 withdrawn pending owner clarification before Wave 6; `status-answer` + right-pane Overview added as `D15-26`)  
**Owner:** workflows & orchestration (`Tamma.ElsaServer`, `tamma-brain`, `tamma-desktop`)  
**Companion docs:** [Product Spec](../../spec/FLOW-CATALOG.md) · [Architecture](../../architecture/FLOW-CATALOG.md) · [Full Mode Spec (PR #856)](https://github.com/Tam-ma/tamma-desktop/pull/856) · [Model Routing Spec (PR #855)](https://github.com/Tam-ma/tamma-desktop/pull/855)

---

## 1. Build Order by Wave

```mermaid
flowchart LR
    W0["Wave 0: Triage Roles & No Overrides<br/>(D15-1, D15-2, D15-2b, D15-3; D15-26 starts)"] --> W1["Wave 1: Shared Base & status-answer Routing<br/>(D15-4..6b, D15-7, D15-26)"]
    W1 --> W2["Wave 2: First Four<br/>(D15-8..12)"]
    W2 --> W3["Wave 3: Test, Perf & DB<br/>(D15-13..15)"]
    W2 --> W4["Wave 4: Review, Ship, Sec & Support<br/>(D15-16..18)"]
    W2 --> W5["Wave 5: DevOps, SRE & Infra<br/>(D15-19..21)"]
    W2 --> W6["Wave 6: Arch, Docs, Scrum & PM<br/>(D15-22..24)"]
    W3 --> W7["Wave 7: Owner Lawh Review<br/>(D15-25 · 120 jobs)"]
    W4 --> W7
    W5 --> W7
    W6 --> W7
```

---

## 2. Story Index (28 Stories)

| Wave | Story | Title | Scope | Repos | Priority |
|---|---|---|---|---|---|
| **0** | [D15-1](story-D15-1/D15-1-canonical-roles-tiered-settings.md) | 15 Canonical Roles, Incremental Tiered Settings & Legacy Mapping | 15 wire roles (`+ dba, scrum_master, support`), `CT-2` dynamic tier-derived exact match over implemented flows, remove `triager`, `executed_role` from `run_turn_streaming`→`run_turn_inner` | All 3 | P0 |
| **0** | [D15-2](story-D15-2/D15-2-full-and-local-triage-roles.md) | Full & Local Triage Role Fix & Specialist Vote Extraction | Fix `DesktopTriagePolicy` to `triage-item-cycle` + 5-role triage-team draft & vote split (D-1 decided), separate review op from `Role::Reviewer`, end-to-end `executed_role` serialization (`ReceiptJsonFor`), Local `adl.triage` on `orchestrator` | All 3 | P0 |
| **0** | [D15-2b](story-D15-2b/D15-2b-remove-desktop-full-mode-overrides.md) | Remove Desktop Full-Mode Fork, Split & Label Overrides | Delete `triage.rs:524-527` split rewrite, `triage.rs:380-385` `drop_draft()`, and Full-mode Desktop Jev forks; Brain supplies final labels | `tamma-desktop`, `tamma` | P0 |
| **0** | [D15-3](story-D15-3/D15-3-lite-triage-and-role-contract-test.md) | Lite Triage Playbook & Wave 0 Role Contract Test | Add `lite-triage` (`product_owner`) in Lite pack; cross-engine `executed_role` contract test | All 3 | P0 |
| **0/1** | [D15-26](story-D15-26/D15-26-status-answer-and-right-pane-overview.md) | Live `status-answer` Flow & Right-Pane Overview | `status-answer` (Local/Lite/Full + SaaS WS chat, mandatory flow-selection rule, computed claim-source check, reconcile/fix-stale) + Right-pane Overview tab (Diff/PR hidden behind Settings toggle, live status, tasks by user, epics/stories status tree, queue subway line map, active docs; own PR) | All 3 | P0 |
| **1** | [D15-4](story-D15-4/D15-4-contract-catalog-nesting-and-events.md) | Contract Catalog, Planned/Executable Nesting, Events & Studio Seeding | `flow-catalog.v1.json`, CT-1a/1b dynamic per-flow tier nesting, CT-2 dynamic implemented-set equality, terminal ends + `REOPENED`, migrate CLR workflows to pool-scoped `WorkflowSeeder` (CT-6 implemented-so-far) | All 3 | P0 |
| **1** | [D15-5](story-D15-5/D15-5-skills-and-flow-selection.md) | Skills Attachment, `status-answer` Routing & Unconditional Removal of Jev Model Sizing | `skill` on turns/stages, mandatory `status-answer` flow-selection rule, remove `hub/model_size.rs` unconditionally, `TaskSignals` feeding D14-2 (CT-5) | All 3 | P0 |
| **1** | [D15-6](story-D15-6/D15-6-escalation-and-computed-proofs.md) | Escalation Backbone, Stop Guard, Control Plane Parity & Proofs | `escalation` flow (never auto-resumes Stopped runs), Local/Lite/Full control-plane parity (CT-7), computed proof receipts (CT-4) | All 3 | P0 |
| **1** | [D15-6b](story-D15-6b/D15-6b-concurrent-orch-subthreads.md) | Concurrent Orchestrator Flows in Sub-Threads | One sub-thread per orchestrator-started flow (nested flows share parent's); move `requirements` off `orc:<project>`, remove `orc.rs:2394-2408` refusal, replace hardcoded `MAX_LIVE_SIDE_QUESTS = 4` with hardware/user-driven concurrency (D-9 decided) | `tamma-desktop`, `tamma` | P0 |
| **1** | [D15-7](story-D15-7/D15-7-core-orchestrator-tools.md) | Core Orchestrator Tools Parity | Git, PR, CI, search, owners, pinned docs, diagram render, logbook, escalation, cloud, one-shot text tools + SaaS parity | `tamma`, `tamma-desktop` | P1 |
| **2** | [D15-8](story-D15-8/D15-8-aligned-coding-debug-bisect-flake.md) | Aligned Coding, Debug, Bisect & Flake-Hunt | `coding`, `debug`, `bisect`, `flake-hunt` (Local/Lite/Full); remove fake SaaS blame/snippets | All 3 | P0 |
| **2** | [D15-9](story-D15-9/D15-9-test-authoring-coverage-golden.md) | Test Authoring, Measured Coverage & Golden Updates | `test-authoring` (Local/Lite/Full); `coverage-audit`, `golden-update` (Lite/Full); `coverage-policy` (Full) | All 3 | P0 |
| **2** | [D15-10](story-D15-10/D15-10-solution-design-principles-refactor-ux.md) | Solution Design, Design Principles, Refactor & UX | `refactor`, `ux-design` (Local/Lite/Full); `design-principles`, `adr` (Lite/Full); `solution-design` (Full) | All 3 | P0 |
| **2** | [D15-11](story-D15-11/D15-11-research-spike-tech-selection.md) | Unified Research, Spike & Tech Selection | `research` (Local/Lite/Full); `spike`, `tech-selection` (Lite/Full) | All 3 | P0 |
| **2** | [D15-12](story-D15-12/D15-12-requirements-plan-spec-split-work.md) | Requirements, Plan, Spec, Lite/Full Split-Work & Work | `work`, `requirements`, `plan`, `spec` (Local/Lite/Full); `split-work` (Lite-only team / Full 5-role triage-team draft & vote); CT-1b for baseline Local jobs | All 3 | P0 |
| **3** | [D15-13](story-D15-13/D15-13-ui-mobile-backend-concurrency-hygiene.md) | UI, Mobile, Backend Testing, Concurrency & Code Hygiene | `ui-test`, `backend-test`, `concurrency`, `test-plan`, `api-migration`, `feature-flag` (Lite/Full); `mobile-test` (Full) | All 3 | P1 |
| **3** | [D15-14](story-D15-14/D15-14-perf-load-and-ci-gate.md) | Performance Investigation, Load Testing & CI Perf Gate | `perf-investigation` (Lite/Full); `load-test`, `perf-regression-gate` (Full) | All 3 | P1 |
| **3** | [D15-15](story-D15-15/D15-15-database-flows-and-access.md) | Database Operations, Profiling, Health, Restore & Access | `data-model-design` (Lite/Full); `db`, `db-profile`, `db-health`, `restore-drill`, `add-logging`, `server-access`, `user-data-access` (Full; `dba` role) | All 3 | P1 |
| **4** | [D15-16](story-D15-16/D15-16-pr-review-git-parity-and-release.md) | PR Review, Git Parity & Two-Phase Release/Ship | `git-commit-push`, `repo-hygiene` (Local/Lite/Full); `branch-sync`, `branch-cleanup`, `pr-review-feedback`, `revert`, `backport` (Lite/Full); `pr-review`, `hotfix`, `release` (`prepare`/`publish`), `flag-rollout` (Full) | All 3 | P1 |
| **4** | [D15-17](story-D15-17/D15-17-incidents-rollback-support-runbooks.md) | Incidents, Rollback, Support Triage, Runbooks & Handover | `incident-response`, `emergency-rollback`, `postmortem`, `support-triage` (`support` role), `runbook`, `shift-handover` (Full) | All 3 | P1 |
| **4** | [D15-18](story-D15-18/D15-18-security-audits-secrets-sweeps.md) | Security Audits, Threat Models, Secrets & Sweeps | `security-audit`, `security-scan`, `threat-model` (`architect` design / `pentester` review), `access-review`, `secret-leak-response`, `secret-rotation`, `dependency-updates`, `regression-management`, `tech-debt-triage` (Full) | All 3 | P1 |
| **5** | [D15-19](story-D15-19/D15-19-onboarding-cicd-containers-previews.md) | Onboarding, CI/CD, Containers, Artifacts & Previews | `new-project` (Local/Lite/Full, **CT-1b 100% Local parity**); `pipeline-setup`, `ci-health`, `ci-maintenance`, `toolchain-upgrade`, `artifact-publish`, `container-image`, `preview-env` (Full) | All 3 | P1 |
| **5** | [D15-20](story-D15-20/D15-20-hosting-deploy-iac-and-infra-ops.md) | Hosting, Deployments (Env-Scoped Recovery), IaC & Infra Ops | `hosting`, `deployment-pipeline` (non-prod revert vs. prod human-gated `emergency-rollback`), `iac-drift`, `iac-state`, `decommission`, `host-maintenance`, `cert-watch`, `dns-change`, `access-change` (Full) | All 3 | P1 |
| **5** | [D15-21](story-D15-21/D15-21-sre-reliability-slos-resilience-freeze.md) | SRE Reliability, SLOs, Capacity, Resilience & Freezes | `prod-logging-setup`, `slo-setup`, `reliability-review`, `capacity-review`, `resilience-test`, `toil-automation`, `oncall-setup`, `compliance-evidence`, `change-freeze` (Full) | All 3 | P1 |
| **6** | [D15-22](story-D15-22/D15-22-domain-network-cloud-enterprise-arch.md) | Domain, Network, Cloud & Enterprise (TOGAF) Architecture | `domain-model`, `network-design`, `cloud-architecture`, `enterprise-architecture` (Full; `architect` skills) | All 3 | P2 |
| **6** | [D15-23](story-D15-23/D15-23-docs-diagrams-onboarding-meetings.md) | Docs Maintenance, Diagrams, Onboarding & Meetings | `docs-task`, `diagram-update`, `meeting-actions` (Lite/Full); `docs-drift-scan`, `onboarding`, `mentorship` (Full) | All 3 | P2 |
| **6** | [D15-24](story-D15-24/D15-24-scrum-and-project-management.md) | Scrum Ceremonies & Project Management Suite | 8 Scrum (`scrum_master` role) + 8 PM jobs (Full; PM role pending D-3 clarification; `release-train` prepares all → joint go/no-go → publishes); **final gates: CT-1b dynamic tier nesting, CT-2 dynamic 15-role equality, CT-6 all 120** | All 3 | P2 |
| **7** | [D15-25](story-D15-25/D15-25-owner-lawh-review-and-signoff.md) | Owner One-by-One Flow Review & Lawh Sign-Off | All 120 jobs (1 Lawh section per job with per-flow tier choice & real run evidence; each job done on its own approval; all 120 = epic exit; does not hold earlier build waves) | All 3 | P0 |

> **PR sizing note:** Multi-flow area stories in Waves 3–6 split into PR-sized slices (1–3 flows per PR), each landing with its `flow-catalog.v1.json` entry, Studio seed test, and contract test.
