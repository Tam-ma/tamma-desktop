# Story D15-12: Requirements, Plan, Spec, Split-Work & Work Alignment (Completing Local ⊂ Lite)

**Wave:** 2 (Owner's First Four) · **Priority:** P0 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## User Story

As a **Tamma user on any tier**,  
I want `work`, `requirements`, `plan`, `spec`, and `split-work` aligned across Local, Lite, and Full with zero missing Local counterparts in Lite,  
So that upgrading from Local → Lite → Full adds power without losing any core flow.

## Scope

- **`requirements` (Local `adl.requirements`, Lite `lite-requirements`, Full `desktop-requirements`):**
  - Add explicit **Scope (in/out/later)** and **NFR** sections; add `lite-requirements` to Lite pack.
- **`plan` (Local `adl.plan`, Lite `lite-plan`, Full `plan`):**
  - Add `design-principles` check stage (`architect`) and `test-spec` binding (`tester`); promote to Full cell root and add `lite-plan` to Lite pack.
- **`spec` (Local `adl.spec`, Lite `lite-spec`, Full `spec`):**
  - Bring Desktop's `adl.spec` (PR #825: research → epic → stories → files → PR) to Lite (adding `tech_writer` polish) and Full (adding Brain review panel & lineage).
- **`split-work` (Lite & Full):**
  - Unify SaaS `triage-split` + `issue-decomposition` + `create-issues` under one job using the team split mechanics decided in **D-1**.
- **`work` (Local `adl.issue-to-pr`, Lite `issue-to-pr`, Full `desktop-work`):**
  - Align with D14 `desktop-work` and wire to the updated `requirements`, `plan`, `coding`/`debug`, `ux-design`, and review stages.

## Acceptance Criteria

1. Every one of the **16 Local jobs** now has a live, tested counterpart in Lite (`pack-1.2.0.json`) and Full (`Tamma.ElsaServer`).
2. `requirements` validates presence of Scope and NFR sections; `plan` runs the design-principles check before task creation.
3. `spec` runs identically in purpose on Local, Lite, and Full.

## Contract Test

- **`wave2_local_lite_full_parity_contract` (all 3 repos):** Runs `CT-1` across all 16 Local jobs, asserting every Local job resolves to an executable Lite playbook and Full Elsa workflow, and asserting `local_count < lite_count < full_count` with `executed_role` verified per step.

## Dependencies

- [D15-8](../story-D15-8/D15-8-aligned-coding-debug-bisect-flake.md), [D15-9](../story-D15-9/D15-9-test-authoring-coverage-golden.md), [D15-10](../story-D15-10/D15-10-solution-design-principles-refactor-ux.md), [D15-11](../story-D15-11/D15-11-research-spike-tech-selection.md) · D14-2
