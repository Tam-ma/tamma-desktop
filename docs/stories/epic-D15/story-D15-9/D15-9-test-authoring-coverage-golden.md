# Story D15-9: Test Authoring, Measured Coverage & Golden Updates

**Wave:** 2 (Owner's First Four) · **Priority:** P0 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## User Story

As an **engineer improving test suites**,  
I want dedicated flows to add tests to untested code with mutation proof, audit coverage gaps, update golden snapshots safely, and enforce coverage in CI,  
So that test-only tasks produce verified, high-signal tests instead of dead-ending or weakening assertions.

## Scope

- **`test-authoring` (Local `adl.test-authoring`, Lite `lite-test-authoring`, Full `test-authoring`):**
  - Route ticket kind `test` directly here (fixing Local non-code drop and SaaS doc-only gap).
  - Steps: `pick-targets` (`tester`) → `characterization` (`tester`) → `write-tests` (`tester`, unit/integration/snapshot/property/component) → `mutation-proof` (`tester`, Lite/Full) → `coverage` (`tester`) → `review` (`reviewer`).
- **`coverage-audit` (Lite & Full; monthly schedule Full):**
  - `measure` line & branch coverage (`tester`) → `rank-critical-gaps` (`tester`, `developer`) → `test-authoring` → `mutation-kill` (`tester`) → `prune-useless-tests` (`tester`, requiring per-test `reviewer` approval so `tests_kept` stays safe) → `review-exclusions` (`reviewer`).
- **`golden-update` (Lite & Full):**
  - `run-updater` (`tester`) → `diff-snapshots` (`orchestrator`) → per-file `reviewer` + human approval → `verify` (`tester`).
- **`coverage-policy` (Full):**
  - `baseline` (`tester`) → human approves threshold → `configure-ci-job` (`devops`) → `verify-ci` (`tester`).

## Acceptance Criteria

1. `test-authoring` runs on Local, Lite, and Full with computed test counts, diff/line coverage, and (Lite/Full) seeded-mutation kill proof.
2. `golden-update` lets intended snapshot updates pass safely with per-file approval without disabling `tests_kept` globally.
3. `coverage-audit` ranks critical uncovered paths, kills surviving mutants, and requires reviewer sign-off for any removed test.
4. `coverage-policy` opens a verified CI PR enforcing the human-approved threshold.

## Contract Test

- **`wave2_test_authoring_and_coverage_contract` (all 3 repos):** Runs `test-authoring` against a fixture repo with a seeded bug and asserts the computed `mutation` and `coverage` receipts catch the break; verifies `golden-update` rejects unapproved snapshot edits; validates `executed_role` and tier nesting (`Local` → `Lite` → `Full`).

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-8](../story-D15-8/D15-8-aligned-coding-debug-bisect-flake.md)
