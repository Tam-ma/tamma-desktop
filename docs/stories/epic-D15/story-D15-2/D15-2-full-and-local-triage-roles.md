# Story D15-2: Full & Local Triage Role Fix

**Wave:** 0 (Triage Role Fix) · **Priority:** P0 · **Repos:** `tamma`, `tamma-desktop`

## User Story

As a **user triaging issues on Local or Full**,  
I want Local triage to run under `orchestrator` (removing `"triager"`) and Full triage to follow `triage-item-cycle` with each specialist review lens running under its own role and model list,  
So that triage uses the right models instead of running `Planner` everywhere and `Reviewer` four times.

## Scope

- **`Tam-ma/tamma` (`apps/tamma-elsa/src/Tamma.ElsaServer/BrainCell/DesktopTriagePolicy.cs`, `Workflows/DesktopTriageWorkflow.cs`, `Tamma.Core/Agents/RolePhaseMap.cs`):**
  - Fix `DesktopTriagePolicy.StepFor` to match `TriageItemCycleWorkflow.cs` + `RolePhaseMap.GetTriageActionForRole`:
    - `triage.mark`, `split.create`, `labels.write`, `triage.unmark` → `BrainRole.Orchestrator`
    - `triage.context` → `BrainRole.Developer` (`triage-context-scan`)
    - `ambiguity.score`, `ambiguity.ask`, `ambiguity.fold`, `decision.ac`, `decision.draft` → `BrainRole.ProductOwner`
    - `decision.review.developer` → `BrainRole.Developer` (`triage-defect`)
    - `decision.review.tester` → `BrainRole.Tester` (`triage-defect`)
    - `decision.review.pentester` → `BrainRole.Pentester` (`assess-vulnerability`)
    - `decision.review.devops` → `BrainRole.Devops` (`diagnose-incident`)
    - `split.decompose` → team split workflow (replaces `Planner` and SaaS `senior_developer`, following the owner's Lawh choice on **D-1**).
  - Update `Tamma.Core/Agents/RolePhaseMap.cs` so `Pentester` maps to `AssessVulnerability` on the triage panel (keeping legacy `security` alias).
- **`Tam-ma/tamma-desktop` (`crates/tamma-workflows/src/engine.rs`, `role_prompts.rs`, `crates/tammad/src/brain_exec/triage.rs`):**
  - Update Local `adl.triage` (`engine.rs:679-684`) to run as `"orchestrator"` and remove `"triager"` completely.
  - Ensure `brain_exec/triage.rs` dispatches each `decision.review.*` stage to `directive.role` (so `developer`, `tester`, `pentester`, and `devops` each select from their own Settings model list).

## Acceptance Criteria

1. Full `desktop-triage` never emits `Planner` or `Reviewer` on any triage stage; each of the 4 review seats dispatches under its own specialist role (`developer`, `tester`, `pentester`, `devops`) and uses that role's Settings model list.
2. Full `split.decompose` runs as the team flow chosen in **D-1** (never single-role `senior_developer` or `planner`).
3. Local `adl.triage` runs strictly under `orchestrator` with zero references to `"triager"`.

## Contract Test

- **`triage_full_and_local_executed_roles_contract` (`tamma` + `tamma-desktop`):** Drives a full `desktop-triage` run (including ambiguous → ask → fold → draft → 4-seat review → team split → labels) and a Local `adl.triage` run; asserts every step's `StepReceipt.executed_role` and `STAGE.STARTED.role` matches the exact expected role and that each review seat queried its own role's `ProviderChain`.

## Dependencies

- [D15-1](../story-D15-1/D15-1-canonical-roles-tiered-settings.md) · Lawh decision **D-1** (for `split.decompose` team mechanics)
