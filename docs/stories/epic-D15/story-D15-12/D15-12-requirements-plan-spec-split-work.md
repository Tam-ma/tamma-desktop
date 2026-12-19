# Story D15-12: Requirements, Plan, Spec, Lite/Full Split-Work & Work Alignment

**Wave:** 2 · **Priority:** P0 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## Behaviour

1. **`requirements` (Local/Lite/Full):** Add required Scope (in/out/later) and NFR sections; add `lite-requirements` to Lite pack.
2. **`plan` (Local/Lite/Full):** Add `design-principles` check (`architect`) and `test-spec` binding (`tester`); add `lite-plan` and Full Desktop cell root.
3. **`spec` (Local/Lite/Full):** Bring Desktop `adl.spec` (PR #825) to Lite (`lite-spec` with `tech_writer` polish) and Full (`spec`).
4. **`split-work` (Lite/Full):**
   - **Lite:** Runs with a **Lite-only team** drawn strictly from Lite-tier active roles (`developer` drafts 2–8 ordered children; `product_owner` and `tester` review & vote; majority accepts, `orchestrator` decides on a tie or no agreement; `orchestrator` creates children). Zero roles absent from Lite-assigned flows.
   - **Full:** 5-role triage team drafts & votes (Lawh D-1 Option A decided: `developer` drafts 2–8 ordered children; `product_owner`, `tester`, `pentester`, `devops` review & vote on their own model lists, majority ≤2 rounds; `orchestrator` decides on tie or no agreement).
5. **`work` (Local/Lite/Full):** Align Local `adl.issue-to-pr`, Lite `issue-to-pr`, and Full `desktop-work` (D14) to the updated sub-flows.

## Evidence & Contract Test (`CT-1b` Wave 2 Baseline Local Parity)

| Job | Measurable result | Failure case |
|---|---|---|
| `requirements` | Accepted Requirements doc contains non-empty AC, Scope (in/out/later), and NFRs | Accepting a doc missing Scope or NFRs |
| `plan` | Ordered task plan passes `design-principles(check)` + every task bound to ≥1 test case | Skipping principles check or leaving a task without test intent |
| `spec` | Reviewed epic + ordered story files written to repo with AC across Local, Lite, Full | Missing story file or AC mismatch against epic scope |
| `split-work` | 2–8 ordered children filed with parent & blocked-by links; Lite uses strictly Lite roles | Lite `split-work` referencing `pentester`/`devops`, or filing <2 / >8 children |
| `work` | Single root run completes end-to-end across Local, Lite, Full; `CT-1b` passes for all Wave 0–2 Local-assigned jobs | Two-run Desktop wrapper in Full or any Wave 0–2 Local-assigned job missing executable Lite/Full counterpart |

## Dependencies

- [D15-8](../story-D15-8/D15-8-aligned-coding-debug-bisect-flake.md)–[D15-11](../story-D15-11/D15-11-research-spike-tech-selection.md) · D14-2 ([PR #856](https://github.com/Tam-ma/tamma-desktop/pull/856))
