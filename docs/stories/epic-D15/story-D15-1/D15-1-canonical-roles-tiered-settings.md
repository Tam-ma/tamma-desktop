# Story D15-1: 12 Canonical Roles, Exact Tiered Settings & Legacy Mapping

**Wave:** 0 · **Priority:** P0 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## Behaviour

1. Expand wire `Role` / `BrainRole` to all **12 canonical roles** (`orchestrator`, `product_owner`, `developer`, `devops`, `sre`, `tester`, `architect`, `reviewer`, `pentester`, `tech_writer`, `ux_designer`, `researcher`) across `tamma-brain-protocol/src/v1.rs`, `tamma-brain-client/src/protocol.rs`, and `Tamma.ElsaServer/BrainCell/BrainCellDtos.cs`.
2. Replace Desktop's 8 grouped `WORK_ROLES` (`tamma-providers/src/roles.rs`, `apps/desktop/src/lib/settings/roles.ts`) with 12 ungrouped roles filtered by active tier so visible Settings roles **exact-match** the tier's AI-turn roles (`Local: 8`, `Lite: 9`, `Full: 12`). Remove `"triager"` completely.
3. Keep legacy mapping for stored configs and v1/v2 wire runs (`triager`/`analyst` → `product_owner`, `planner` → `architect`, `security` → `pentester`, `implementer`/`debugger`/`repairer`/`senior_developer` → `developer`, `lead` → `product_owner` + `researcher`, `chat` → `orchestrator`, `writer` → `tech_writer`).
4. Separate logical `owner_role` (catalog metadata for deterministic/bookkeeping steps) from `StepReceipt.executed_role` (populated strictly from `ProviderHub::select` on AI turns; `None` on bookkeeping steps).

## Evidence & Contract Test (`CT-2`)

- **Measurable result:** Rust/C# round-trip for all 12 roles; `SettingsRoles(T) == Union(ai_turn_roles(T))` exact equality for Local, Lite, and Full; legacy upgrade fixture preserves rankings with zero data loss; AI turn reports `executed_role = Some(actual)` while bookkeeping step reports `executed_role = None` with zero provider calls.
- **Failure cases:** Adding an unused role to Settings or referencing an unranked role in a tier fails `CT-2`; passing `"triager"` as an active directive role fails validation; echoing `directive.role` instead of the hub-selected role fails the `executed_role` test.

## Dependencies

- D13 ([PR #855](https://github.com/Tam-ma/tamma-desktop/pull/855))
