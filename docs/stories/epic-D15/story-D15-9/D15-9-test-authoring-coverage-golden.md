# Story D15-9: Test Authoring, Measured Coverage & Golden Updates

**Wave:** 2 · **Priority:** P0 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## Behaviour

1. **`test-authoring` (Local/Lite/Full):** Route kind `test` here (`pick-targets` → `characterization` → `write-tests` → `mutation-proof` [Lite/Full] → `coverage` → `review`).
2. **`coverage-audit` (Lite/Full; monthly schedule Full):** Measure line/branch coverage → rank critical gaps → call `test-authoring` → mutation-kill survivors → prune useless tests with per-test `reviewer` approval → review exclusions.
3. **`golden-update` (Lite/Full):** Re-record snapshots for intended output change with per-file `reviewer` + human approval (safe exception to `tests_kept`).
4. **`coverage-policy` (Full):** Baseline (`tester`) → human approves threshold → PR adding CI coverage enforcement (`devops`) → verify CI (`tester`).

## Evidence & Contract Test

- **Measurable result:** `test-authoring` returns computed `coverage` + `mutation.killed > 0`; `coverage-audit` raises coverage/mutation score on fixture repo; `golden-update` records per-file approvals; `coverage-policy` verifies CI fails below threshold.
- **Failure cases:** Assertion-free test failing to kill a seeded mutant, `golden-update` mutating an unapproved snapshot, removing a test without per-test reviewer sign-off, or setting CI threshold without human approval fails CI.

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-8](../story-D15-8/D15-8-aligned-coding-debug-bisect-flake.md)
