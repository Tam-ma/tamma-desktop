# Story D15-23: Documentation Maintenance, Diagrams, Onboarding & Meeting Actions

**Wave:** 6 (Architecture Depth, Docs, Scrum & PM) · **Priority:** P2 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## User Story

As a **team keeping docs accurate and onboarding new engineers**,  
I want `docs-task`, `diagram-update`, and `meeting-actions` on Lite/Full plus scheduled `docs-drift-scan`, `onboarding`, and real-gated `mentorship` on Full,  
So that documentation stays synced with code, diagrams render cleanly, and meeting actions turn into tracked issues.

## Scope

- **`docs-task` (Lite & Full — extends SaaS `docs-task`):** Add `docType` values `readme`, `contributing`, `migration-guide`, `architecture`, `code-comments`, and `runbook` alongside `user-guide`, `api`, and `impact`; bring to Lite pack and Full Desktop cell.
- **`diagram-update` (Lite & Full):** Draft Mermaid sequence/component/data-flow diagram (`architect`) → render validation check (`orchestrator` via `diagram.render`) → review (`reviewer`) → commit.
- **`meeting-actions` (Lite & Full):** Extract action items from raw notes (`product_owner`, `tech_writer`) → human confirms list → create linked issues with owners (`orchestrator`).
- **`docs-drift-scan` (Full, scheduled):** Collect merges since last scan (`orchestrator`) → review each affected doc (`tech_writer`, `researcher`) → file issues or trigger `docs-task`.
- **`onboarding` (Full):** Verify dev setup (`developer`) → refresh `CONTRIBUTING` via `docs-task(contributing)` (`tech_writer`) → pick good-first issues (`product_owner`) → start `mentorship`.
- **`mentorship` (Full — fixes SaaS `mentorship`):** Remove simulated coverage-gate fallback (`QualityGateCheckActivity.cs:137,247,314`) so mentorship uses real computed gates; wire starter from `onboarding`.

## Acceptance Criteria

1. `diagram-update` fails closed if Mermaid syntax does not render cleanly (`tool_proof.passed == true` required).
2. `meeting-actions` never creates tracker issues until a human confirms the extracted list.
3. `mentorship` has zero simulated quality-gate fallbacks.
4. `docs-task`, `diagram-update`, and `meeting-actions` work on both Lite (using only the 9 Lite roles) and Full.

## Contract Test

- **`wave6_docs_diagrams_onboarding_contract` (all 3 repos):** Tests `diagram-update` failing on invalid Mermaid, verifies `meeting-actions` human gate, verifies `mentorship` fails loudly instead of fabricating coverage on error, and validates `executed_role` and Lite/Full tier roles (`CT-2`).

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-7](../story-D15-7/D15-7-core-orchestrator-tools.md)
