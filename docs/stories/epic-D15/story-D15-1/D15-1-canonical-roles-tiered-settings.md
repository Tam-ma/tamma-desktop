# Story D15-1: 12 Canonical Roles, Tiered Settings & Legacy Role Mapping

**Wave:** 0 (Triage Role Fix) · **Priority:** P0 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## User Story

As a **Tamma user configuring AI models**,  
I want Settings → Roles to show each role used by my active tier with its own model list (no grouping, no `"triager"`), while keeping my old saved configs working,  
So that every flow step runs on the exact role and model order I chose.

## Scope

- **`Tam-ma/tamma-brain` (`crates/tamma-brain-protocol/src/v1.rs`):**
  - Expand `Role` enum from 6 roles to all 12 canonical roles (`orchestrator`, `product_owner`, `developer`, `devops`, `sre`, `tester`, `architect`, `reviewer`, `pentester`, `tech_writer`, `ux_designer`, `researcher`).
  - Keep alias deserialization for legacy v1/v2 wire roles (`planner` → `architect`, `implementer`/`debugger`/`repairer` → `developer`, `analyst`/`triager` → `product_owner`, `security` → `pentester`).
  - Add `executed_role: Option<Role>` to `StepReceipt`.
- **`Tam-ma/tamma` (`apps/tamma-elsa/src/Tamma.ElsaServer/BrainCell/BrainCellDtos.cs`, `Tamma.Core/Agents/RolePhaseMap.cs`):**
  - Mirror all 12 roles in `BrainRole` and add `ExecutedRole` to `StepReceipt`.
  - Keep legacy alias normalization in `RolePhaseMap.NormalizeRole`.
- **`Tam-ma/tamma-desktop` (`tamma-brain-client/src/protocol.rs`, `tamma-providers/src/roles.rs`, `tammad/src/brain_exec.rs`, `apps/desktop/src/lib/settings/roles.ts`):**
  - Mirror 12 roles + `executed_role` (populated from the actual role resolved in `ProviderHub::select`, never blindly echoed).
  - Replace grouped `WORK_ROLES` (8 buckets) with 12 ungrouped roles filtered by active tier (`Local: 8`, `Lite: 9`, `Full: 12`).
  - Remove `"triager"` from active roles; migrate saved chains (`triager` → `product_owner`, `planner` → `architect`, `security` → `pentester`, `implementer`/`debugger`/`repairer` → `developer`, `lead` → `product_owner` + `researcher`, `chat` → `orchestrator`, `writer` → `tech_writer`).

## Acceptance Criteria

1. Settings → Roles shows **8** roles on Local, **9** on Lite (+`tech_writer`), and **12** on Full (+`devops`, `sre`, `pentester`), each with its own model list and zero grouping.
2. `"triager"` never appears in Settings or new step directives.
3. Upgrading from an existing saved config with `triager`, `planner`, `security`, `implementer`, or `lead` migrates cleanly without losing user rankings.
4. `StepReceipt.executed_role` and `STAGE.STARTED.role` record the exact canonical role selected in `ProviderHub`.

## Contract Test

- **`roles_tier_and_migration_contract` (all 3 repos):** Round-trips all 12 `Role` wire values across Rust (`tamma-brain-protocol`, `tamma-brain-client`) and C# (`BrainCellDtos`); asserts `Local roles ⊂ Lite roles ⊂ Full roles`; asserts legacy config migration maps `triager → product_owner` and `planner → architect` without data loss; asserts `DaemonExecutor` populates `executed_role` from the actual hub selection.

## Dependencies

- D13 (Model Routing)
