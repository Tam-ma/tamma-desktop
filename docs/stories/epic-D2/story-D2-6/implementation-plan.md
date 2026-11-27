# Implementation Plan — Story D2-6: Resource Telemetry, Self-Healing, and Performance Gates

## Scope & Deliverable

Ship a bounded resource sampler and supervisor policy with a cross-platform benchmark harness that emits machine-readable release artifacts. The target source paths below describe the planned workspace.

## Pre-Reading

- [Story D2-6](./D2-6-resource-telemetry-self-healing-and-perf-gates.md) — acceptance contract
- [Product specification](../../../spec/PRODUCT-SPEC.md)
- [Master system design](../../../architecture/SYSTEM-DESIGN.md)
- [Event sourcing and workflows](../../../architecture/EVENT-SOURCING-AND-WORKFLOWS.md)

## Design Decisions

- **D1 — Use native collectors with canonical ownership.** Use macOS process APIs, Linux procfs, and Windows process/Job APIs. Bind a process to a start identity and classify it from launch ownership when possible.
- **D2 — Preserve the writer during recovery.** Use sustained pressure and a grace window. Shed caches and idle workers first, throttle admission next, then stop a fenced owned helper when policy permits.
- **D3 — Gate reproducibility.** Use clean reference runners and deterministic fixtures, publish all repetitions and host metadata, and keep benchmarks independent of network or live providers.

## Implementation Steps

1. **Create `crates/tammad/src/telemetry/{macos,linux,windows}.rs`** (AC1). Collect native counters by PID and birth identity and combine them with supervision records. Aggregate by the nearest owned component and exclude daemon siblings from daemon RSS.

2. **Implement `telemetry/guards.rs`** (AC2). Evaluate per-component time windows, apply recovery actions in order, record causal reason and reset only after a lower watermark. Hold dispatch while uncertain mutations reconcile.

3. **Wire bootstrap and supervisor reconciliation** (AC3). Restore last WAL head, reconcile process identities and pending effects, discard stale leases, then re-enable admission per safe subsystem. Publish typed status for unresolved outcomes.

4. **Add `bench/perf` workload runners and CI gate** (AC4). Sample fresh release builds after warm-up, exclude spawned provider workloads from daemon idle runs, and measure commit through normal IPC and instrumented render completion. Record cold open and full idle tree RSS for the product gate suite.

5. **Add `bench/perf/replay` fixture and comparison gate** (AC5). Generate deterministic events with tag fanout and checkpoints. Measure cold fold, indexed seek, and rebuild time against a digest and approved versioned baseline. Fail missing required baselines in release mode.

## Data & Schemas

`ResourceSample { collected_at, interval_ms, groups[] };` each group has component, optional instance id, RSS bytes, CPU delta, process count, completeness and reason. `PerfRun` captures OS/build/runner, workload digest, warm-up and sampling counts, RSS, timing percentiles, and replay hash. Product gates are daemon idle RSS ≤40 MiB and local event-to-render p95 ≤50 ms. Include the 100k-event fixture, replay integrity gate, and a proposed 10% per-platform p95 regression threshold after a stable baseline is recorded.

## Events

Emit `RUNTIME.GUARD.TRIPPED`, `RUNTIME.RECOVERY.SUCCEEDED/FAILED` when policy changes state. Telemetry samples are ephemeral or retained as bounded diagnostics. Approval and effect re-entry reads continue through the WAL store.

## TDD Test Plan

Write the named fixtures with the affected contract or behavior first. Run them against the normal entry point in the relevant integration harness as well as the isolated unit seam where applicable.

- **`native_process_attribution` (AC1).** Use spawned nested workloads, a simulated reused PID, and partial access. Verify non-overlapping component membership and explicit completeness.
- **`memory_pressure_hysteresis` (AC2).** Feed a fake clock and samples through threshold, recovery and retry. Verify deterministic order and a single state transition per crossing.
- **`restart_recovery_with_pending_effect` (AC3).** Kill daemon with an open bookmark and scripted abandoned child. Assert same bookmark, safe cleanup, and one completed effect after retry.
- **`memory_and_render_release_gate` (AC4).** Run on three native reference platforms. Verify a seeded threshold exceedance fails, while artifacts retain raw timings and exact build/fixture identity.
- **`replay_100k_release_gate` (AC5).** Check incremental versus rebuilt digest, bounded memory, indexed and genesis parity, and a controlled baseline regression fixture.

## Definition of Done

| AC | Satisfied by step | Verified by |
|---|---|---|
| 1 — Native attribution | 1 | `native_process_attribution` |
| 2 — Memory ceiling response | 2 | `memory_pressure_hysteresis` |
| 3 — Self-healing restart | 3 | `restart_recovery_with_pending_effect` |
| 4 — Idle and event-to-render release gates | 4 | `memory_and_render_release_gate` |
| 5 — 100k-event replay gate | 5 | `replay_100k_release_gate` |

## Dependencies & Sequencing

- [D2-1](../story-D2-1/D2-1-tammad-rust-daemon-and-local-ipc.md) — IPC and lifecycle metrics
- [D2-2](../story-D2-2/D2-2-sqlite-wal-dcb-event-store-and-projections.md) — WAL/replay benchmarks and recovery
- [D2-4](../story-D2-4/D2-4-pty-conpty-terminal-supervisor-and-scrollback.md) — Process family ownership
- [D2-5](../story-D2-5/D2-5-supervised-ts-engine-bridge-and-hot-path-contracts.md) — Bridge lease and recovery telemetry

Land headless sampler and benchmark first. Connect D5 render instrumentation for the signed release gate. Use measured reference-host evidence to pin final replay time thresholds.

## Risks & Mitigations

- UI process attribution can miss detached webview children. Record ownership at launch where possible and mark incomplete measurements instead of undercounting.
- Cloud CI noise can trigger false failures. Pin runner class and modes, collect repeated samples, and require an attributable comparison for baseline changes.
