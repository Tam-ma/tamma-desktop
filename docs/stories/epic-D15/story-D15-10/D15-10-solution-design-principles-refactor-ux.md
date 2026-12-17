# Story D15-10: Solution Design, Design Principles, Refactor & UX Design

**Wave:** 2 (Owner's First Four) · **Priority:** P0 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## User Story

As an **engineer designing systems and keeping code clean**,  
I want structured flows for solution design, SOLID/KISS/YAGNI/DRY design principles, behaviour-preserving refactors, ADRs, and UX design,  
So that architectural quality and UI craft are checked step by step instead of left to ad-hoc prompts.

## Scope

- **`refactor` (Local `adl.refactor`, Lite `lite-refactor`, Full `refactor`):**
  - `plan-refactor` (`architect`) → `characterization-tests` (`tester`) → `apply-steps` (`developer`) → `prove-tests-unchanged` (`tester`, red-hash lock) → `review` (`reviewer`).
  - Lite/Full add principle modes: `split-responsibility`, `extract-interface`, `replace-conditional`, `split-interface`, `simplify` (KISS/YAGNI), `deduplicate`, `apply-pattern`, `remove-pattern`, `reduce-complexity`, `add-test-seams`.
- **`ux-design` (Local `adl.ux-design`, Lite `lite-ux-design`, Full `ux-design`):**
  - Promote Desktop's `ux_design` stage into a standalone root across all 3 tiers (`user-flow` → `ui-spec-tokens-states` → optional budgeted `mockup` → `a11y-audit` → `review` with `ux_designer` + `reviewer` + `product_owner`).
- **`design-principles` (Lite `record`/`check`; Full adds scheduled `audit`):**
  - `record`: `infer` (`architect`, skill `design-principles`) → human confirm → store.
  - `check` (callable from `plan` and `pr-review`): per-principle pass/fail table covering SRP, OCP, LSP, ISP, DIP, KISS, YAGNI, DRY, pattern misuse, coupling, layering, immutability, error strategy, naming, domain boundaries.
  - `audit` (Full schedule): detect codebase drift → file debt issues.
- **`adr` (Lite & Full):** Wire standalone root & final step of design flows (growing SaaS `adr-authoring`).
- **`solution-design` (Full — grows SaaS `design-proposal`):**
  - `nfrs` (`product_owner`, `architect`) → `components-apis-compat` (`architect`, skill `solution-architecture`) → `data-topology-cost` (`architect`, `devops`, `sre`) → `failures-threats` (`architect`, `pentester`) → `diagram` (`architect`) → `review-panel` (`reviewer`, `devops`, `sre`, `pentester`) → `adr`.

## Acceptance Criteria

1. `design-principles` produces a structured verdict row per principle (SRP/OCP/LSP/ISP/DIP/KISS/YAGNI/DRY/patterns/layering/domain) and can send back a plan or diff on major violations.
2. `refactor` proves existing tests remain unchanged and green across every mode.
3. `solution-design` checks API backward compatibility, NFRs, cost, failure modes, and threat model before writing an ADR.
4. `ux-design` grounds every component/token in real repo styles and checks all UI states (empty/loading/error/RTL).

## Contract Test

- **`wave2_design_principles_refactor_ux_contract` (all 3 repos):** Asserts `design-principles` verdict schema covers every principle key; asserts `refactor` fails if test-file SHA changes; asserts `solution-design` attaches `skill: "solution-architecture"` to `architect` (no extra Settings role); asserts `ux-design` exists on Local/Lite/Full with `executed_role` verified.

## Dependencies

- [D15-5](../story-D15-5/D15-5-skills-and-flow-selection.md), [D15-8](../story-D15-8/D15-8-aligned-coding-debug-bisect-flake.md)
