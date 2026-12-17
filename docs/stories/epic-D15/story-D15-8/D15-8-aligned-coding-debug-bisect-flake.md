# Story D15-8: Aligned Coding, Debug, Bisect & Flake-Hunt

**Wave:** 2 · **Priority:** P0 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## Behaviour

1. **`coding` (Local/Lite/Full):** Align stages (`design` → `red` [multi-cycle TDD option] → `green` → `red_review` → `refactor` → `verify` → `self_review`); add `format`, `typecheck`, targeted-first tests, and measured diff/line/branch coverage to `verify`; add diff-triggered `concurrency`, `async`, `i18n`, `a11y`, `flags`, and `design_principles` checks to `self_review`; retire SaaS 1-turn coding gap.
2. **`debug` (Local/Lite/Full):** Replace simulated git blame (`CollectGitHistoryActivity.cs:106`) and placeholder snippets (`CollectRelevantCodeActivity.cs:115`) in SaaS with real git/file reads; add env-diff artifact, `minimise-repro`, `concurrent` repro path, browser/core-dump evidence, and Full follow-ups (`db` data-fix, `add-logging`, `perf-investigation`).
3. **`bisect` & `flake-hunt` (Local/Lite/Full):** `bisect` verifies good/bad SHAs with repro script → `git bisect run` → culprit SHA; `flake-hunt` runs N varied-order/seed/parallelism trials → classify → fix → prove 0/N.

## Evidence & Contract Test

| Job | Measurable result | Failure case |
|---|---|---|
| `coding` | Computed `test_counts`, `red_hash_match == true`, and `coverage.threshold_met == true`; `executed_role` verified per stage | Diff coverage below bar not returning to `red`, or unapproved red-test edit |
| `debug` | Real git commits & file lines cited; repro fails on base & passes on fix with zero masking signs | Simulated blame/snippet output or masking fix (`catch`-all / skipped test) |
| `bisect` | Repro passes on `good`, fails on `bad`, returns exact culprit SHA where repro flips | Accepting bounds where repro does not flip between `good` and `bad` |
| `flake-hunt` | Computed `stability` reports `failures_before > 0` and `failures_after == 0` over N varied runs | Marking fixed while `failures_after > 0` |

## Dependencies

- [D15-4](../story-D15-4/D15-4-contract-catalog-nesting-and-events.md), [D15-5](../story-D15-5/D15-5-skills-and-flow-selection.md), [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md)
