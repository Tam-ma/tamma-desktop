# Story D15-18: Security Audits, Threat Models, Secrets & Maintenance Sweeps

**Wave:** 4 · **Priority:** P1 · **Repos:** `tamma`, `tamma-brain`, `tamma-desktop`

## Behaviour

1. **`security-audit` & `security-scan` (Full):** Full-repo SAST, advisories, licenses, secret history, and threat gaps (`pentester`, `architect`) fulfilling allowlisted `security-audit`; bring `security-scan` to Desktop cell + add image-scan mode (`pentester`).
2. **`threat-model` (Full):** Strict security role split — **`architect`** (skill `security-design`) drafts the STRIDE `ThreatModel` design; **`pentester`** runs the independent security review; human accepts; links to plan/`solution-design`. (Security code fixes run as `developer`.)
3. **`access-review` (Full, quarterly):** Inventory collaborators, deploy keys, tokens, CI secret names, server accounts → `pentester` review → file issue per stale grant (never auto-revokes).
4. **`secret-leak-response` & `secret-rotation` (Full):** `repo-hygiene` tracked secret → private issue → customer `secret-rotation` (find consumers by name → human/provider rotates → `sre` verifies consumers → retire old) → human history-rewrite choice → `pentester` verifies old credential dead.
5. **`dependency-updates`, `regression-management`, `tech-debt-triage` (Full):** Desktop cell bridge; include container/CI images & route breaking majors to `api-migration`; sweep quarantined tests via `flake-hunt` (fulfills `regression-management`); add repo scan mode to Story 41-11 `tech-debt-triage`.

## Evidence & Contract Test

| Job | Measurable result | Failure case |
|---|---|---|
| `security-audit` | Full-repo SAST, advisory, license, secret-history, and threat-gap report with allowlisted schedule ID resolving in Elsa | Missing scan category or unresolvable schedule ID |
| `security-scan` | Desktop cell runs SAST/dependency/image scan under `pentester` with structured findings | Failing to block on critical CVE or running under wrong role |
| `threat-model` | STRIDE draft reports `executed_role: architect` (skill `security-design`) and review reports `executed_role: pentester`; human accepts | Drafting under `pentester` or reviewing under `architect` |
| `access-review` | Collaborators, deploy keys, tokens, CI secret names, and server accounts inventoried; issue filed per stale grant | Auto-revoking any permission or printing raw secret values |
| `secret-leak-response` | Private issue opened, `secret-rotation` completed, history-rewrite choice gated, `pentester` verifies old credential dead (`CT-4` zero raw secrets) | Raw secret value in any receipt/log or closing before old credential is verified revoked |
| `secret-rotation` | Consumers located by secret name only, human/provider rotates, `sre` verifies consumers healthy, old secret retired | Retiring old secret before consumers verify healthy or sending raw secret over wire |
| `dependency-updates` | Patch/minor PRs opened with tests green (incl. container/CI images); breaking majors routed to `api-migration` | Auto-merging a breaking major or skipping test verification |
| `regression-management` | Allowlisted schedule sweeps quarantined tests via `flake-hunt` and reports fix/keep counts | Schedule ID missing from Elsa or silently un-quarantining failing tests |
| `tech-debt-triage` | Repo scan ranks debt items with impact/effort and files prioritized issues | Closing sweep without ranked output or skipping allowlisted schedule registration |

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-8](../story-D15-8/D15-8-aligned-coding-debug-bisect-flake.md), [D15-13](../story-D15-13/D15-13-ui-mobile-backend-concurrency-hygiene.md)
