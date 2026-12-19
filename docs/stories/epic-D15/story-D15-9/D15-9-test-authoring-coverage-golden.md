# Story D15-9: Test Authoring, Measured Coverage & Golden Updates

**Wave:** 2 · **Priority:** P0 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## Behaviour

1. **`test-authoring` (Local/Lite/Full):** Route kind `test` here (`pick-targets` → `characterization` → `write-tests` → `mutation-proof` [Lite/Full] → `coverage` → `review`).
2. **`coverage-audit` (Lite/Full; monthly schedule Full):** Measure line/branch coverage → rank critical gaps → call `test-authoring` → mutation-kill survivors → prune useless tests with per-test `reviewer` approval → review exclusions.
3. **`golden-update` (Lite/Full):** Re-record snapshots for intended output change with per-file `reviewer` + human approval (safe exception to `tests_kept`).
4. **`coverage-policy` (Full):** Baseline (`tester`) → human approves threshold → PR adding CI coverage enforcement (`devops`) → verify CI (`tester`).

## Evidence & Contract Test

| Job | Measurable result | Failure case |
|---|---|---|
| `test-authoring` | Computed `coverage` rises + `mutation.killed > 0` on seeded bug (Lite/Full) | Assertion-free test that passes against a seeded mutant |
| `coverage-audit` | Ranked uncovered critical paths covered + surviving mutants killed + per-test approval recorded for any deletion | Removing a test without per-test `reviewer` approval or lowering mutation score |
| `golden-update` | Every changed snapshot file carries explicit `reviewer` + human approval and test suite passes | Updating an unapproved snapshot file or bypassing `tests_kept` globally |
| `coverage-policy` | Human-approved threshold stored + CI PR fails on synthetic coverage drop | Writing CI threshold without human approval or CI job passing below bar |

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-8](../story-D15-8/D15-8-aligned-coding-debug-bisect-flake.md)
