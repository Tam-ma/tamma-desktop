# Story D15-12: Requirements, Plan, Spec, Lite/Full Split-Work & Work Alignment

**Wave:** 2 · **Priority:** P0 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## Behaviour

1. **`requirements` (Local/Lite/Full):** Add required Scope (in/out/later) and NFR sections; add `lite-requirements` to Lite pack.
2. **`plan` (Local/Lite/Full):** Add `design-principles` check (`architect`) and `test-spec` binding (`tester`); add `lite-plan` and Full Desktop cell root.
3. **`spec` (Local/Lite/Full):** Bring Desktop `adl.spec` (PR #825) to Lite (`lite-spec` with `tech_writer` polish) and Full (`spec`).
4. **`split-work` (Lite/Full):**
   - **Lite:** Runs with a **Lite-only team** drawn strictly from the 9 Lite roles (`developer` drafts 2–8 ordered children; `product_owner` and `tester` review & vote; majority accepts, `product_owner` breaks ties; `orchestrator` creates children). Zero Full-only roles (`pentester`, `devops`, `sre`).
   - **Full:** Uses the Full team mechanics decided in **D-1**.
5. **`work` (Local/Lite/Full):** Align Local `adl.issue-to-pr`, Lite `issue-to-pr`, and Full `desktop-work` (D14) to the updated sub-flows.

## Evidence & Contract Test (`CT-1b` Wave 2 Gate)

- **Measurable result:** `CT-1b` verifies executable Local → Lite → Full parity for all **13** Wave 0–2 Local jobs (`git-commit-push`, `repo-hygiene` gated at Wave 4 `D15-16`; `new-project` at Wave 5 `D15-19`); `requirements` validates Scope & NFR presence; Lite `split-work` runs strictly within the 9 Lite roles.
- **Failure cases:** Lite `split-work` referencing `pentester`/`devops`, missing Scope/NFR in `requirements`, or any of the 13 Wave 0–2 Local jobs lacking an executable Lite or Full counterpart fails CI.

## Dependencies

- [D15-8](../story-D15-8/D15-8-aligned-coding-debug-bisect-flake.md)–[D15-11](../story-D15-11/D15-11-research-spike-tech-selection.md) · D14-2 ([PR #856](https://github.com/Tam-ma/tamma-desktop/pull/856)) · Lawh decision **D-1** (Full only)
