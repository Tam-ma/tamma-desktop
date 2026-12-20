# Story D15-10: Solution Design, Design Principles, Refactor & UX Design

**Wave:** 2 · **Priority:** P0 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## Behaviour

1. **`refactor` (Local/Lite/Full):** Behaviour-preserving refactor with test files SHA-locked (`plan-refactor` → `characterization` → `apply-steps` → `prove-tests-unchanged` → `review`); Lite/Full add SOLID/KISS/YAGNI/DRY & pattern modes.
2. **`ux-design` (Local/Lite/Full):** Promote Desktop's `ux_design` stage to a standalone root (`user-flow` → token-grounded `ui-spec` + states → optional budgeted `mockup` → `a11y-audit` → `review`).
3. **`design-principles` (Lite `record`/`check`; Full adds scheduled `audit`):** Per-principle pass/fail table (SRP, OCP, LSP, ISP, DIP, KISS, YAGNI, DRY, pattern misuse, coupling, layering, immutability, error strategy, naming, domain boundaries).
4. **`adr` (Lite/Full):** Wire existing startable SaaS `adr-authoring` into Lite pack and Full Desktop cell.
5. **`solution-design` (Full — grows `design-proposal`):** NFRs, components, API contract & backward-compat check, data, topology, cost, failure modes & threat design (`architect`, skill `solution-architecture`), security & ops review (`pentester`, `devops`, `sre`, `reviewer`), ADR.

## Evidence & Contract Test

| Job | Measurable result | Failure case |
|---|---|---|
| `refactor` | `red_hash_match == true` (test files unchanged) + all tests green + mode metric improved | Editing any locked test file or breaking existing behaviour |
| `ux-design` | Every cited token/component verified in repo styles + all required UI states present | Inventing an unknown design token or omitting empty/loading/error/RTL state |
| `design-principles` | Structured verdict row emitted for every principle key; `record` persists to conventions store | Omitting a principle key or passing a diff with unresolved major violation |
| `adr` | Reviewed ADR doc accepted by human and stored with lineage across Lite & Full | Storing an unreviewed ADR or losing lineage parent |
| `solution-design` | NFRs, API compat verdict, cost, failure modes, threat design (`architect`) + review (`pentester`/`devops`/`sre`) + ADR | Drafting threat model under `pentester` instead of `architect` or skipping API compat check |

## Dependencies

- [D15-5](../story-D15-5/D15-5-skills-and-flow-selection.md), [D15-8](../story-D15-8/D15-8-aligned-coding-debug-bisect-flake.md)
