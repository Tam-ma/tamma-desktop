# Story D15-14: Performance Investigation, Load Testing & CI Perf Gate

**Wave:** 3 · **Priority:** P1 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## Behaviour

1. **`perf-investigation` (Lite/Full; `kind`: `cpu`, `memory`, `startup`, `bundle`, `web-vitals`, or `db` [Full]):** Budget → N-run baseline (mean ± stdev) → profile (flamegraph/heap/allocs/or `db-profile`) → optimize (`developer`) → prove gain beyond noise (`tester`) → `review` (`reviewer`).
2. **`load-test` (Full):** Scenario (`tester`, `sre`) → mandatory human gate on prod-like envs → ramp run (p50/p95/p99, error %, RPS, saturation point) → optional soak (`sre`) → report.
3. **`perf-regression-gate` (Full):** `setup` adds CI benchmark gate with threshold (`devops`, `tester`); scheduled `check` verifies the job still runs.

## Evidence & Contract Test

- **Measurable result:** `perf-investigation` emits `perf_delta { before, after, stdev, beyond_noise: true }`; `load-test` records p50/p95/p99, error %, RPS, and saturation point; `perf-regression-gate` verifies CI fails on synthetic slowdown.
- **Failure cases:** Optimization within noise (`beyond_noise == false`), `load-test` targeting prod-like env without human approval, or disabled CI benchmark job fails closed.

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-8](../story-D15-8/D15-8-aligned-coding-debug-bisect-flake.md)
