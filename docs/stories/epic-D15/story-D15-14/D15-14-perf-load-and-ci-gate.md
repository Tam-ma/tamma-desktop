# Story D15-14: Performance Investigation, Load Testing & CI Perf Gate

**Wave:** 3 · **Priority:** P1 · **Repos:** `tamma-brain`, `tamma`, `tamma-desktop`

## Behaviour

1. **`perf-investigation` (Lite/Full; `kind`: `cpu`, `memory`, `startup`, `bundle`, `web-vitals`, or `db` [Full]):** Budget → N-run baseline (mean ± stdev) → profile (flamegraph/heap/allocs/or `db-profile`) → optimize (`developer`) → prove gain beyond noise (`tester`) → `review` (`reviewer`).
2. **`load-test` (Full):** Scenario (`tester`, `sre`) → mandatory human gate on prod-like envs → ramp run (p50/p95/p99, error %, RPS, saturation point) → optional soak (`sre`) → report.
3. **`perf-regression-gate` (Full):** `setup` adds CI benchmark gate with threshold (`devops`, `tester`); scheduled `check` verifies the job still runs.

## Evidence & Contract Test

| Job | Measurable result | Failure case |
|---|---|---|
| `perf-investigation` | Computed `perf_delta { before, after, stdev, beyond_noise: true }` + green test suite | Optimization within measurement noise (`beyond_noise == false`) passing |
| `load-test` | Report records p50/p95/p99, error %, RPS, saturation point (and flat soak trend if enabled) | Running load against prod-like env without human approval |
| `perf-regression-gate` | CI benchmark job fails on synthetic slowdown > threshold; scheduled `check` confirms active | Disabled CI bench job going unreported or passing synthetic regression |

## Dependencies

- [D15-6](../story-D15-6/D15-6-escalation-and-computed-proofs.md), [D15-8](../story-D15-8/D15-8-aligned-coding-debug-bisect-flake.md)
