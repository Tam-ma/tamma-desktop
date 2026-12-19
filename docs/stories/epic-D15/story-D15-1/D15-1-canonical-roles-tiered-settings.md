# Story D15-1: 15 Canonical Roles, Incremental Tiered Settings & Legacy Mapping

**Wave:** 0 · **Priority:** P0 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## Behaviour

1. Expand wire `Role` / `BrainRole` to all **15 canonical roles** (`orchestrator`, `product_owner`, `developer`, `devops`, `sre`, `tester`, `architect`, `reviewer`, `pentester`, `tech_writer`, `ux_designer`, `researcher`, `dba`, `scrum_master`, `support`) across `tamma-brain-protocol/src/v1.rs`, `tamma-brain-client/src/protocol.rs`, and `Tamma.ElsaServer/BrainCell/BrainCellDtos.cs`.
2. Replace Desktop's 8 grouped `WORK_ROLES` (`tamma-providers/src/roles.rs`, `apps/desktop/src/lib/settings/roles.ts`) with 15 ungrouped roles filtered dynamically by active tier so visible Settings roles **exact-match** the AI-turn roles of flows **implemented for that tier** (`SettingsRoles(T) == Union(ai_turn_roles(implemented(T)))` — per Lawh `tier-split`, roles follow dynamically from each tier's flows, never hardcoded counts). Remove `"triager"` completely.
3. Keep legacy mapping for stored configs and v1/v2 wire runs (`triager`/`analyst` → `product_owner`, `planner` → `architect`, `security` → `pentester`, `implementer`/`debugger`/`repairer`/`senior_developer` → `developer`, `lead` → `product_owner` + `researcher`, `chat` → `orchestrator`, `writer` → `tech_writer`; `scrum_master` stays canonical `scrum_master`).
4. Separate logical `owner_role` (catalog metadata for deterministic/bookkeeping steps) from `StepReceipt.executed_role`, captured strictly from the real dispatch admission path **`brain_exec.rs:584` `hub.run_turn_streaming` → `hub.rs:8465` `run_turn_inner` admission (including failover)**; bookkeeping steps report `executed_role: None`.

## Evidence & Contract Test (`CT-2`)

| Deliverable | Measurable result | Failure case |
|---|---|---|
| 15-role wire enum | Rust (`tamma-brain-protocol`, `tamma-brain-client`) & C# (`BrainCellDtos`) JSON round-trip all 15 roles | Active directive carrying `"triager"` or unknown role rejected |
| Incremental tiered Settings (`CT-2`) | `SettingsRoles(T) == Union(ai_turn_roles(implemented(T)))` exact match per tier (derived dynamically from each tier's flows) | Showing an unimplemented/unused role or omitting a used AI role fails `CT-2` |
| Legacy migration | Upgrade fixture with `triager`, `planner`, `security`, `implementer`, `lead` preserves rankings with zero data loss | Dropping a saved user ranking or keeping `"triager"` in Settings fails |
| Dispatch `executed_role` | AI turn (including failover to 2nd account) reports `executed_role` from `run_turn_streaming` → `run_turn_inner`; bookkeeping step reports `None` with 0 provider calls | Echoing `directive.role` without admission or calling provider on a bookkeeping step fails |

## Dependencies

- D13 ([PR #855](https://github.com/Tam-ma/tamma-desktop/pull/855))
