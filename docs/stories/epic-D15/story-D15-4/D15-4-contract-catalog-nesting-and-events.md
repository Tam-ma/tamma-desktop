# Story D15-4: Contract Catalog, Planned/Executable Nesting, Events & Studio Seeding

**Wave:** 1 · **Priority:** P0 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## Behaviour

1. **Checked-in catalog (`schemas/flow-catalog.v1.json`, mirrored in all 3 repos):** Lists all 119 jobs with `job_id`, `area`, `local_id?`, `lite_id?`, `full_id`, `implemented_tiers[]`, `reach`, `pool` (`Desktop`, `Saas`, or `Both`), `ai_roles_by_tier`, and stage/wait/end vocabularies.
2. **Unified end & event vocabulary (`COMPLETENESS.md` A1–A11, C1–C12, **D-7**):** Terminal ends (`completed`, `failed`, `cancelled`, `halted`) with `terminal: true/false`, attempt `generation`, explicit `RUN.REOPENED`, separate `definitionId`/`runId`, single `turnId`, `status` vs. `outcome`, closed `reasonCode`, required `STAGE.STARTED.role`, and `schema_version` bumps.
3. **Studio seeding migration (`WorkflowSeeder.cs:81-110` vs. `Program.cs:195-211`):** Migrate catalog workflows out of read-only CLR registration (`Program.cs:204-209`, which today leaves everything outside 6 types uneditable in Elsa Studio) into pool-scoped DB-seeded JSON definitions (`Desktop`, `Saas`, `Both`), and replace the 7-entry `RootWorkflows` map in `BrainCellBridgeService.cs` with `BrainCellFlowRegistry`.

## Evidence & Contract Test (`CT-1a`, `CT-1b`, `CT-2`, `CT-4`, `CT-6`)

- **Measurable result:** `CT-1a` verifies planned purpose mapping & `16 < 39 < 119` counts; `CT-1b` verifies every job marked implemented resolves to real executable definitions; `CT-2` asserts `SettingsRoles(T) == ai_roles_by_tier[T]`; `CT-6` boots Desktop-pool and SaaS-pool hosts and verifies every catalog workflow in its intended pool is DB-seeded (`IsReadonly = false`), absent from the wrong pool, and preserves a Studio edit across restart.
- **Failure cases:** Emitting two terminal events in one generation, seeding a SaaS-only flow into a Desktop pool, leaving a catalog workflow read-only CLR, or dropping a Local job's Lite/Full planned counterpart fails CI.

## Dependencies

- [D15-3](../story-D15-3/D15-3-lite-triage-and-role-contract-test.md) · D14-1 ([PR #856](https://github.com/Tam-ma/tamma-desktop/pull/856)) · Lawh decisions **D-7**, **D-8**
