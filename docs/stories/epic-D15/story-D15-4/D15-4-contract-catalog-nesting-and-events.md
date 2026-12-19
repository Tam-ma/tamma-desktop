# Story D15-4: Contract Catalog, Planned/Executable Nesting, Events & Studio Seeding

**Wave:** 1 · **Priority:** P0 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## Behaviour

1. **Checked-in catalog (`schemas/flow-catalog.v1.json`, mirrored in all 3 repos):** Declares all 120 jobs (including `status-answer`) with `job_id`, `area`, `local_id?`, `lite_id?`, `full_id`, `implemented_tiers[]`, `reach`, `pool` (`Desktop`, `Saas`, or `Both`), `ai_roles_by_tier`, and stage/wait/end vocabularies.
2. **Unified end & event vocabulary (`COMPLETENESS.md` A1–A11, C1–C12):** Terminal ends (`completed`, `failed`, `cancelled`, `halted`) with `terminal: true/false`, attempt `generation`, explicit `RUN.REOPENED`, separate `definitionId`/`runId`, single `turnId`, `status` vs. `outcome`, closed `reasonCode`, required `STAGE.STARTED.role`, and `schema_version` bumps.
3. **Studio seeding migration (`WorkflowSeeder.cs:81-110,181-185` vs. `Program.cs:195-211`):** Replace the hardcoded 4 shared + 2 Desktop-only code-seeded lists (plus separate non-Desktop disk JSON importer) with a pool-aware DB-seeded registry driven by `flow-catalog.v1.json`, migrating implemented catalog workflows out of read-only CLR registration in `Program.cs:204-209` and replacing `BrainCellBridgeService.RootWorkflows` with `BrainCellFlowRegistry`.

## Evidence & Contract Test (`CT-1a`, `CT-1b`, `CT-2`, `CT-4`, `CT-6`)

| Gate | Measurable result | Failure case |
|---|---|---|
| `CT-1a` (planned nesting) | Every Local job maps to planned Lite & Full counterparts; planned counts obey `local_count < lite_count < full_count` (initial baseline `17 < 40 < 120`, derived dynamically from per-flow tier assignments) | Missing planned counterpart or equal/inverted tier counts |
| `CT-1b` (executable nesting) | Every job in `implemented_tiers` resolves to a real executable Local/Lite/Full definition | Catalog marks a tier implemented without an executable definition |
| `CT-2` (incremental roles) | `SettingsRoles(T) == Union(ai_turn_roles(implemented(T)))` derived dynamically from each tier's implemented flows over the 15 canonical roles | Unused role in Settings or unranked AI role in implemented flow |
| `CT-4` (terminal ends) | Max 1 terminal event per `(run_id, generation)`; resume after terminal emits `RUN.REOPENED` (`generation + 1`) | Two terminal events on one generation or missing `STAGE.STARTED.role` |
| `CT-6` (Studio seeding — implemented so far) | Every **implemented** Full catalog workflow is DB-seeded (`IsReadonly = false`) in its intended pool (`Desktop`/`Saas`/`Both`), absent from wrong pool, and preserves Studio edits across restart (all 120 gated at `D15-24`) | Implemented catalog workflow still read-only CLR, seeded in wrong pool, or overwritten after Studio edit |

## Dependencies

- [D15-3](../story-D15-3/D15-3-lite-triage-and-role-contract-test.md) · D14-1 ([PR #856](https://github.com/Tam-ma/tamma-desktop/pull/856))
