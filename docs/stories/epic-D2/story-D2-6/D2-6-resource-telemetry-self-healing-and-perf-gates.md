# Story D2-6: Resource Telemetry, Self-Healing, and Performance Gates

Status: drafted

## User Story

As a **developer using the desktop alongside other development tools**,  
I want resource visibility, controlled recovery, and measured performance,  
So that a runaway child or a regression stays visible and the daemon preserves completed work.

## Priority

P1 — Resource accounting and recovery are release gates, with render verification consuming D5

## Scope

Native process-tree RSS/CPU sampling, process identity and resource attribution, runtime memory guards and subsystem recovery, and CI performance fixtures for supported desktop hosts.

## Architectural Context

Report daemon, UI/webview, Node bridge, and provider child families independently. A UI performance gate measures committed event through the observable render boundary. [Event sourcing and workflows](../../../architecture/EVENT-SOURCING-AND-WORKFLOWS.md)

## Acceptance Criteria

1. **Native attribution.** macOS, Windows and Linux report RSS and CPU for daemon, UI/webview, bridge and provider groups independently. PID reuse and permission denial do not misattribute samples.

2. **Memory ceiling response.** Sustained pressure trips configured limits once per episode, sheds expendable buffers/idle bridge, and fences any stopped provider. Transient peaks leave the active workflow running.

3. **Self-healing restart.** A daemon restarted with residual owned child state and an active bookmark recovers durable state, reconciles or cleans verified children, and resumes a valid pending command without re-running a completed effect.

4. **Idle and event-to-render release gates.** Native CI checks ≤40 MiB idle daemon RSS and ≤50 ms p95 local event-to-render. D5 measures production-path commit-to-visible UI, with headless fixture timings labeled separately.

5. **100k-event replay gate.** A generated 100,000-event history rebuilds the same states as incremental ingestion. CI publishes elapsed time and RSS across three platforms and fails a configured deterministic-integrity or established performance regression threshold.

## Technical Notes

Preserve raw per-group RSS metrics and specify how shared pages are counted. Normalize CPU to elapsed interval and report the convention. Sampling permission failures and races are explicit unknowns.

## Dependencies

- [D2-1](../story-D2-1/D2-1-tammad-rust-daemon-and-local-ipc.md) — IPC and lifecycle metrics
- [D2-2](../story-D2-2/D2-2-sqlite-wal-dcb-event-store-and-projections.md) — WAL/replay benchmarks and recovery
- [D2-4](../story-D2-4/D2-4-pty-conpty-terminal-supervisor-and-scrollback.md) — Process family ownership
- [D2-5](../story-D2-5/D2-5-supervised-ts-engine-bridge-and-hot-path-contracts.md) — Bridge lease and recovery telemetry

## Estimated Effort

7–9 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-26 | 1.0.0 | Initial story draft | Codex |
