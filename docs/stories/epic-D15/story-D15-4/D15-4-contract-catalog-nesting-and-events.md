# Story D15-4: Flow Contract Catalog, Tier Nesting & Unified End/Event Vocabulary

**Wave:** 1 (Shared Base) · **Priority:** P0 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## User Story

As a **Tamma engineer adding new flows across three engines**,  
I want one checked-in contract catalog defining jobs, tier mappings, end states, and events, with CI tests enforcing `Local < Lite < Full` nesting and Studio editability,  
So that engines never drift and every run has clean, unambiguous lifecycle events.

## Scope

- **Shared schema (`schemas/flow-catalog.v1.json`, mirrored across all 3 repos):**
  - Declare all catalog jobs with `job_id`, `area`, `local_id?`, `lite_id?`, `full_id`, `added_in_tier`, `roles_by_tier`, and stage/wait/end vocabularies.
- **Unified end & event vocabulary (`COMPLETENESS.md` A1–A11, C1–C12, **D-8**):**
  - Standardize terminal end states (`completed`, `failed`, `cancelled`, `halted`) with `terminal: true/false`, attempt `generation`, and explicit `RUN.REOPENED` event.
  - Separate `definitionId` vs. `runId`, standardize `turnId`, `status` (run state) vs. `outcome` (event result), closed `reasonCode`, required `STAGE.STARTED.role`, and `schema_version` bumping.
  - Express `brief` fast path and `premerge`/`completion` checks as named catalog stages/variants.
- **Brain registry (`Tam-ma/tamma`):**
  - Replace hardcoded 7-entry `RootWorkflows` in `BrainCellBridgeService.cs` with `BrainCellFlowRegistry` validated against `flow-catalog.v1.json`.
  - Verify `WorkflowSeeder` seeds every Full flow with `IsReadonly = false` and preserves Studio edits.

## Acceptance Criteria

1. `flow-catalog.v1.json` is the single source of truth for job tier mapping, end-state lists, and role visibility across all 3 repos.
2. Every run attempt emits at most one terminal event; resuming a finished run emits `RUN.REOPENED` with `generation + 1`.
3. `BrainCellFlowRegistry` loads all registered Full roots dynamically with no hardcoded 7-name list.

## Contract Test

- **`CT-1` (`tier_nesting_and_count_contract`) & `CT-2` (`roles_by_tier_contract`) & `CT-6` (`studio_seed_roundtrip`):**
  - Asserts every Local job maps to a real Lite playbook and a real Full Elsa definition (by purpose, allowing different IDs/steps), every Lite job maps to a real Full Elsa definition, and counts obey `local_count < lite_count < full_count`.
  - Asserts every step role in a tier belongs to that tier's Settings role list and no legacy role names remain.
  - Asserts `WorkflowSeeder` preserves a simulated Elsa Studio edit across restart.

## Dependencies

- [D15-3](../story-D15-3/D15-3-lite-triage-and-role-contract-test.md) · D14-1 · Lawh decision **D-8**, **D-9**
