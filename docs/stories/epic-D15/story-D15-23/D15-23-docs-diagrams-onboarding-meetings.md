# Story D15-23: Documentation Maintenance, Diagrams, Onboarding & Meetings

**Wave:** 6 · **Priority:** P2 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## Behaviour

1. **`docs-task` (Lite/Full):** Extend existing SaaS `docs-task` (`DocsWork.cs:32-37` already has `user-guide`, `api`, `runbook`, `impact`) with `readme`, `contributing`, `migration-guide`, `architecture`, and `code-comments`; add Lite pack & Full Desktop cell.
2. **`diagram-update` & `meeting-actions` (Lite/Full):** Mermaid draft (`architect`) → `diagram.render` exit 0 → review → commit (`diagram-update`); extract actions (`product_owner`, `tech_writer`) → mandatory human confirm → create linked issues (`meeting-actions`).
3. **`docs-drift-scan`, `onboarding`, `mentorship` (Full):** Scheduled merge-vs-doc drift scan filing issues or starting `docs-task` (`docs-drift-scan`); dev setup check + `CONTRIBUTING` refresh + good-first issues + `mentorship` (`onboarding`); remove simulated coverage fallback in `QualityGateCheckActivity.cs:137,247,314` (`mentorship`).

## Evidence & Contract Test

- **Measurable result:** `diagram-update` passes `tool_proof` from real Mermaid renderer; `meeting-actions` creates issues strictly matching human-confirmed items; `docs-task`, `diagram-update`, `meeting-actions` use only the 9 Lite roles on Lite; `mentorship` records real gate output.
- **Failure cases:** Invalid Mermaid syntax passing `diagram-update`, `meeting-actions` creating unconfirmed issues, or `mentorship` returning simulated coverage on tool failure fails CI.

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-7](../story-D15-7/D15-7-core-orchestrator-tools.md)
