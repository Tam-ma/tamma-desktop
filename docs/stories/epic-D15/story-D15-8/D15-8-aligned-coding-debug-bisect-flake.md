# Story D15-8: Aligned Coding & Debug Flows Across All Tiers (Plus Bisect & Flake-Hunt)

**Wave:** 2 (Owner's First Four) · **Priority:** P0 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## User Story

As an **engineer building features and fixing bugs**,  
I want `coding`, `debug`, `bisect`, and `flake-hunt` aligned across Local, Lite, and Full with real git/code evidence, multi-cycle TDD, measured verify checks, and real root-cause follow-ups,  
So that coding and debugging work consistently on every tier with computed proofs instead of fake inputs.

## Scope

- **`coding` (Local `adl.coding`, Lite `lite-coding`, Full `desktop-coding` + SaaS):**
  - Align stages across engines (`design` → `red` [multi-cycle TDD option] → `green` → `red_review` → `refactor` → `verify` → `self_review`); retire one-turn SaaS `implement` fallback gap.
  - `verify` (`tester`): add `format`, `typecheck`, targeted-tests-first then full suite, and computed diff/line/branch coverage gate (back to `red` on shortfall).
  - `self_review` (`developer`): add diff-triggered checks for `concurrency`, `async`, `i18n`, `a11y`, `flags`, and `design_principles` (evidence or checked n/a).
- **`debug` (Local `adl.debug`, Lite `bugfix-fast`/`lite-debug`, Full `desktop-debug` + SaaS):**
  - Replace simulated git blame (`CollectGitHistoryActivity.cs:106`) and placeholder snippets (`CollectRelevantCodeActivity.cs:115`) in SaaS `debugging` with real git/file reads.
  - Add env-diff artifact, `minimise-repro` sub-step, `concurrent` repro path, browser/core-dump evidence, and Full follow-ups (`db` data-fix, `add-logging`, `perf-investigation`).
- **`bisect` & `flake-hunt` (Local, Lite, Full — standalone & children of `debug`):**
  - `bisect`: verify good/bad SHAs with repro script (`tester`) → `git bisect run` (`developer`) → record culprit SHA (`orchestrator`).
  - `flake-hunt`: N-run baseline with varied order/seed/parallelism (`tester`) → classify → fix (`developer`) → prove 0/N (`tester`) → review (`reviewer`).

## Acceptance Criteria

1. `coding`, `debug`, `bisect`, and `flake-hunt` exist on Local, Lite, and Full (`Local < Lite < Full` expansion: Lite adds format/coverage/principles & env-diff; Full adds remote telemetry, `sre`, and follow-up flows).
2. SaaS `debugging` has zero simulated git blame or placeholder code snippets.
3. `bisect` proves the repro script flips at the culprit SHA; `flake-hunt` proves failure rate dropped from >0/N to 0/N.

## Contract Test

- **`wave2_coding_debug_bisect_flake_contract` (all 3 repos):** Verifies `flow-catalog.v1.json` purpose mapping across Local/Lite/Full, asserts `executed_role` per stage, asserts `verify` computes real coverage receipt, asserts `bisect` & `flake-hunt` return computed `stability`/culprit proofs, and asserts SaaS collectors never emit simulated strings.

## Dependencies

- [D15-4](../story-D15-4/D15-4-contract-catalog-nesting-and-events.md), [D15-5](../story-D15-5/D15-5-skills-and-flow-selection.md), [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md)
