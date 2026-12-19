# Story D15-23: Documentation Maintenance, Diagrams, Onboarding & Meetings

**Wave:** 6 · **Priority:** P2 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## Behaviour

1. **`docs-task` (Lite/Full):** Keep existing SaaS `docs-task` workflow modes (`task`, `impact` in `DocsWork.cs:18-22`) and existing `docType` wire values (`user` [default per `DocsWorkTests.cs:11`, `plan-system-design.md:62`; `user-guide` may be added only as an alias], `api`, `runbook` in `DocsWork.cs:32-37`); add new `docType` values (`readme`, `contributing`, `migration-guide`, `architecture`, `code-comments`); add Lite pack & Full Desktop cell.
2. **`diagram-update` & `meeting-actions` (Lite/Full):** Mermaid draft (`architect`) → `diagram.render` exit 0 → review → commit (`diagram-update`); extract actions (`product_owner`, `tech_writer`) → mandatory human confirm → create linked issues (`meeting-actions`).
3. **`docs-drift-scan`, `onboarding`, `mentorship` (Full):** Scheduled merge-vs-doc drift scan filing issues or starting `docs-task` (`docs-drift-scan`); dev setup check + `CONTRIBUTING` refresh + good-first issues + `mentorship` (`onboarding`); remove simulated coverage fallback in `QualityGateCheckActivity.cs:137,247,314` (`mentorship`).

## Evidence & Contract Test

| Job | Measurable result | Failure case |
|---|---|---|
| `docs-task` | Supports `task` & `impact` modes plus all 8 `docType` wire values (`user` [default, optional alias `user-guide`], `api`, `runbook`, `readme`, `contributing`, `migration-guide`, `architecture`, `code-comments`) on Full and Lite (Lite uses only the roles of Lite-assigned flows) | Breaking existing `impact` mode or `user`/`runbook` `docType` wire values, or referencing non-Lite role on Lite |
| `diagram-update` | Mermaid draft passes `tool_proof` from real `diagram.render` exit 0, reviewed and committed | Invalid Mermaid syntax passing gate or committing unrendered diagram |
| `meeting-actions` | Extracted actions confirmed by human before linked tracker issues are created (Lite uses only the roles of Lite-assigned flows) | Creating unconfirmed issues or dropping action owners |
| `docs-drift-scan` | Scheduled scan compares recent merges vs. docs and files drift issues or starts `docs-task` | Schedule failing to trigger or filing empty no-drift issues |
| `onboarding` | Fresh dev setup verified, `CONTRIBUTING` refreshed, good-first issues labelled, `mentorship` linked | Failing fresh dev-setup check silently |
| `mentorship` | Real quality-gate coverage output recorded (simulated fallback in `QualityGateCheckActivity.cs:137,247,314` removed) | Returning simulated/hardcoded coverage when coverage tool fails |

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-7](../story-D15-7/D15-7-core-orchestrator-tools.md)
