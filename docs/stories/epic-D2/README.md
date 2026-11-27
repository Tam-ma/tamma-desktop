# Epic D2: Local Daemon, SQLite DCB Event Sourcing, and Execution Runtime

Status: drafted  
Release: v0.1 Foundation & CLI Parity

## Overview

One headless Rust daemon owns durable commands, workflow event history, Git worktrees, and terminal processes. CLI and desktop attach to the same execution state and can disconnect independently. The daemon supports legacy CLI behavior through a lazily started worker while Rust owns commit, streaming, Git, and PTY hot paths. [Product specification](../../spec/PRODUCT-SPEC.md) · [System design](../../architecture/SYSTEM-DESIGN.md) · [Event sourcing and workflows](../../architecture/EVENT-SOURCING-AND-WORKFLOWS.md)

## Design Principles

- Local OS identity controls socket or named-pipe access. The daemon serializes durable commits and emits sequence cursors after commit.
- Canonical history is append-only. Replay can reconstruct projections without dispatching Git, terminal, or provider effects.
- Git checkpoints track turn-authored changes and keep the observed base/incoming updates explicit. PTY ownership lives in the daemon across client exits.
- Signed release candidates satisfy measured resource and latency limits on macOS, Windows, and Linux. Runtime admission and recovery degrade per subsystem with visible status.

## Scope & Release Demonstration

Run a workflow from the CLI, attach a second client, and drive the same worktree and PTY. Reconnect both at saved cursors, replay a historical position, retry a lost command response, and confirm one durable result. Terminate the daemon mid-effect, restart with the same SQLite store, and show an effect reconciled or explicitly marked uncertain. The release harness captures idle memory, end-to-end local event-to-render latency, and 100k-event replay parity.

## Stories

| Story | Title | Plan | Priority | Status | Est. Effort |
|---|---|---|---|---|---|
| D2-1 | [tammad Rust Daemon and Local IPC](./story-D2-1/D2-1-tammad-rust-daemon-and-local-ipc.md) | [Implementation plan](./story-D2-1/implementation-plan.md) | P0 | drafted | 6–8 days |
| D2-2 | [SQLite WAL DCB Event Store and Projections](./story-D2-2/D2-2-sqlite-wal-dcb-event-store-and-projections.md) | [Implementation plan](./story-D2-2/implementation-plan.md) | P0 | drafted | 8–10 days |
| D2-3 | [Git Worktree Registry and Turn Checkpoints](./story-D2-3/D2-3-git-worktree-registry-and-turn-checkpoints.md) | [Implementation plan](./story-D2-3/implementation-plan.md) | P0 | drafted | 7–9 days |
| D2-4 | [PTY/ConPTY Terminal Supervisor and Scrollback](./story-D2-4/D2-4-pty-conpty-terminal-supervisor-and-scrollback.md) | [Implementation plan](./story-D2-4/implementation-plan.md) | P0 | drafted | 6–8 days |
| D2-5 | [Supervised TS Engine Bridge and Hot-Path Contracts](./story-D2-5/D2-5-supervised-ts-engine-bridge-and-hot-path-contracts.md) | [Implementation plan](./story-D2-5/implementation-plan.md) | P0 | drafted | 6–8 days |
| D2-6 | [Resource Telemetry, Self-Healing, and Performance Gates](./story-D2-6/D2-6-resource-telemetry-self-healing-and-perf-gates.md) | [Implementation plan](./story-D2-6/implementation-plan.md) | P1 | drafted | 7–9 days |

## Dependencies & Sequencing

- D1 supplies legacy CLI behavior and migration fixtures. Develop the D2-1 transport and D2-2 writer against a shared appended-command seam. Ship command receipt and live replay ACs only with the real store wired.
- D2-3, D2-4, and D2-5 consume the command/service boundaries and can progress independently after their shared schemas are pinned. D2-6 begins with a headless harness and closes its full rendering gate against the D5 client.
- D3 consumes the writer, execution and checkpoint seams. D4 implements the typed-work-document lifecycle and ADL on this substrate. D7 reuses cursor resumption and the PTY writer lease across transports.
