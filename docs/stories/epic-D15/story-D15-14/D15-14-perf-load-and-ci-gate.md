# Story D15-14: Performance Investigation, Load Testing & CI Perf Gate

**Wave:** 3 (Testing Breadth, Performance & Databases) · **Priority:** P1 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## User Story

As an **engineer fixing slow code, memory leaks, or latency regressions**,  
I want measurement-driven performance workflows with N-run baselines, profiling, load/soak testing, and CI benchmark gates,  
So that every optimization proves a real gain beyond measurement noise.

## Scope

- **`perf-investigation` (Lite & Full; `kind = cpu | memory | startup | bundle | web-vitals | db`):**
  - `budget` (`architect`; Full adds `sre`) → `baseline` (`developer`, N runs mean ± stdev) → `profile` (`developer`: flamegraph, heap snapshot diff, allocations, startup/bundle/vitals, or calls `db-profile` for `db` on Full) → `analyse` (`developer`) → `optimise` (`developer`) → `prove-delta` (`tester`, fails if improvement is within noise) → `review` (`reviewer`).
- **`load-test` (Full):**
  - `scenario` (`tester`, `sre`) → `env-gate` (mandatory human gate for prod-like envs) → `ramp-run` (`tester`, p50/p95/p99, error %, RPS, saturation point) → optional `soak` (`sre`) → `report` (`sre`).
- **`perf-regression-gate` (Full):**
  - `setup` mode: add benchmark job + regression threshold to CI (`devops`) → verify (`tester`) → PR. `check` mode (scheduled): verify gate still executes.

## Acceptance Criteria

1. `perf-investigation` refuses to pass unless `perf_delta.beyond_noise == true` computed by Tamma from real before/after N-run measurements.
2. `load-test` never drives traffic against a prod/prod-like environment without explicit human approval and reports p50/p95/p99, error %, RPS, and saturation point.
3. `perf-regression-gate` adds a real CI benchmark check and monitors its continued execution on schedule.

## Contract Test

- **`wave3_performance_flows_contract` (all 3 repos):** Feeds noisy vs. statistically significant benchmark fixtures into `perf-investigation` asserting noisy changes fail and real gains pass; verifies `load-test` human gate; validates `perf_delta` zero-code privacy and `executed_role`.

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-8](../story-D15-8/D15-8-aligned-coding-debug-bisect-flake.md)
