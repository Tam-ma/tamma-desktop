# Story D15-18: Security Audits, Threat Models, Secrets & Maintenance Sweeps

**Wave:** 4 · **Priority:** P1 · **Repos:** `tamma`, `tamma-brain`, `tamma-desktop`

## Behaviour

1. **`security-audit` & `security-scan` (Full):** Full-repo SAST, advisories, licenses, secret history, and threat gaps (`pentester`, `architect`) fulfilling allowlisted `security-audit`; bring `security-scan` to Desktop cell + add image-scan mode (`pentester`).
2. **`threat-model` (Full):** Strict security role split — **`architect`** (skill `security-design`) drafts the STRIDE `ThreatModel` design; **`pentester`** runs the independent security review; human accepts; links to plan/`solution-design`. (Security code fixes run as `developer`.)
3. **`access-review` (Full, quarterly):** Inventory collaborators, deploy keys, tokens, CI secret names, server accounts → `pentester` review → file issue per stale grant (never auto-revokes).
4. **`secret-leak-response` & `secret-rotation` (Full):** `repo-hygiene` tracked secret → private issue → customer `secret-rotation` (find consumers by name → human/provider rotates → `sre` verifies consumers → retire old) → human history-rewrite choice → `pentester` verifies old credential dead.
5. **`dependency-updates`, `regression-management`, `tech-debt-triage` (Full):** Desktop cell bridge; include container/CI images & route breaking majors to `api-migration`; sweep quarantined tests via `flake-hunt` (fulfills `regression-management`); add repo scan mode to Story 41-11 `tech-debt-triage`.

## Evidence & Contract Test

- **Measurable result:** `threat-model` reports `executed_role: architect` on draft and `executed_role: pentester` on security review; `secret-leak-response` verifies old credential revoked with zero raw secret values on wire (`CT-4`); all allowlisted schedule IDs resolve to registered Elsa workflows.
- **Failure cases:** `threat-model` drafting under `pentester` or reviewing under `architect`, raw secret value in any receipt/log, or `access-review` mutating permissions directly fails CI.

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-8](../story-D15-8/D15-8-aligned-coding-debug-bisect-flake.md), [D15-13](../story-D15-13/D15-13-ui-mobile-backend-concurrency-hygiene.md)
