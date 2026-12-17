# Story D15-18: Security Audits, Threat Models, Secrets & Maintenance Sweeps

**Wave:** 4 (Review, Ship, Security & Support) · **Priority:** P1 · **Repos:** `tamma`, `tamma-brain`, `tamma-desktop`

## User Story

As a **security-conscious team operating repositories**,  
I want scheduled security audits, STRIDE threat modeling, quarterly access reviews, secret leak response & customer secret rotation, and working maintenance sweeps behind every allowlisted schedule ID,  
So that vulnerabilities, leaked credentials, stale grants, flaky tests, and tech debt are handled systematically.

## Scope

- **`security-audit` (Full — fulfills allowlisted `security-audit` schedule):** Full-repo SAST, dependency advisories, license policy check, secret history scan, and threat-model gap check (`pentester`, `architect`) → file issues by severity.
- **`security-scan` (Full):** Bring SaaS `security-scan` to Desktop cell + add container image-scan mode (`pentester`).
- **`threat-model` (Full):** Bind `ThreatModel` doc lifecycle (`pentester` drafts STRIDE → `architect` + `pentester` review → human accept → linked to plan/`solution-design`).
- **`access-review` (Full, quarterly):** Inventory collaborators, deploy keys, app tokens, CI secret names, server accounts (`orchestrator`) → least-privilege review (`pentester`) → file issue per stale grant (Tamma never revokes access silently).
- **`secret-leak-response` & `secret-rotation` (Full):**
  - `secret-leak-response`: triggered by `repo-hygiene` (`secret-tracked-rotate`) or scan → open private issue → call `secret-rotation` → human decides git history rewrite → verify old secret is revoked (`pentester`).
  - `secret-rotation`: customer secrets only (separate from platform `rotate-secret`) → find consumers by name (`researcher`) → human/provider rotates → verify every consumer (`sre`) → retire old secret.
- **`dependency-updates` (Full):** Bring to Desktop cell, include container base & CI runner images (`devops`), route breaking majors to `api-migration`.
- **`regression-management` (Full — fulfills allowlisted `regression-management` schedule):** Sweep quarantined tests → `flake-hunt` each → open re-enable PR after N green runs (`tester`, `developer`).
- **`tech-debt-triage` (Full — extends Story 41-11 `tech-debt-triage`):** Add repo-wide scan mode (complexity, TODOs, churn, deprecations) alongside existing open-issue triage; bridge to Desktop cell.

## Acceptance Criteria

1. All 5 previously empty allowlisted schedule IDs (`security-audit`, `regression-management`, `tech-debt-triage`, plus `pr-triage-sweep` in D15-16 and `capacity-review` in D15-21) have real Elsa workflows behind them.
2. `secret-leak-response` and `secret-rotation` never transmit or log raw secret values (names and verification status only).
3. `access-review` files issues for stale grants and never mutates permissions directly.

## Contract Test

- **`wave4_security_secrets_sweeps_contract` (all 3 repos):** Asserts `pentester` runs security review/audit steps (never `security` legacy wire string), tests zero-secret leakage on `secret-leak-response`/`secret-rotation` receipts (`CT-4`), and verifies all allowlisted schedule IDs resolve to registered Elsa workflows.

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-8](../story-D15-8/D15-8-aligned-coding-debug-bisect-flake.md), [D15-13](../story-D15-13/D15-13-ui-mobile-backend-concurrency-hygiene.md)
