# Story D15-10: Solution Design, Design Principles, Refactor & UX Design

**Wave:** 2 · **Priority:** P0 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## Behaviour

1. **`refactor` (Local/Lite/Full):** Behaviour-preserving refactor with test files SHA-locked (`plan-refactor` → `characterization` → `apply-steps` → `prove-tests-unchanged` → `review`); Lite/Full add SOLID/KISS/YAGNI/DRY & pattern modes.
2. **`ux-design` (Local/Lite/Full):** Promote Desktop's `ux_design` stage to a standalone root (`user-flow` → token-grounded `ui-spec` + states → optional budgeted `mockup` → `a11y-audit` → `review`).
3. **`design-principles` (Lite `record`/`check`; Full adds scheduled `audit`):** Per-principle pass/fail table (SRP, OCP, LSP, ISP, DIP, KISS, YAGNI, DRY, pattern misuse, coupling, layering, immutability, error strategy, naming, domain boundaries).
4. **`adr` (Lite/Full):** Wire existing startable SaaS `adr-authoring` into Lite pack and Full Desktop cell.
5. **`solution-design` (Full — grows `design-proposal`):** NFRs, components, API contract & backward-compat check, data, topology, cost, failure modes & threat design (`architect`, skill `solution-architecture`), security & ops review (`pentester`, `devops`, `sre`, `reviewer`), ADR.

## Evidence & Contract Test

- **Measurable result:** `refactor` proves `red_hash_match == true` with all tests green; `design-principles` emits verdict per principle key; `ux-design` verifies every token exists in repo CSS/theme; `solution-design` produces API compat + NFR + threat review + ADR.
- **Failure cases:** `refactor` editing a locked test file, `ux-design` inventing an unknown design token, `solution-design` assigning threat-model drafting to `pentester` instead of `architect`, or `design-principles` omitting a principle key fails CI.

## Dependencies

- [D15-5](../story-D15-5/D15-5-skills-and-flow-selection.md), [D15-8](../story-D15-8/D15-8-aligned-coding-debug-bisect-flake.md)
