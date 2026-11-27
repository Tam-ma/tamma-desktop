# Implementation Plan — Story D2-4: PTY/ConPTY Terminal Supervisor and Scrollback

## Scope & Deliverable

Ship `tamma-pty` terminal actors and D2-1 stream bindings with bounded output and lease fencing. The target source paths below describe the planned workspace.

## Pre-Reading

- [Story D2-4](./D2-4-pty-conpty-terminal-supervisor-and-scrollback.md) — acceptance contract
- [Product specification](../../../spec/PRODUCT-SPEC.md)
- [Master system design](../../../architecture/SYSTEM-DESIGN.md)
- [Event sourcing and workflows](../../../architecture/EVENT-SOURCING-AND-WORKFLOWS.md)

## Design Decisions

- **D1 — One actor per terminal.** The actor arbitrates writes, resize, fences and output sequence. Multiple viewers attach independently.
- **D2 — Bounded volatile hot output.** Keep the 5k-line / 8 MiB hot ring in daemon memory. Optional diagnostic snapshots use the capped blob store. Crash recovery reconciles a lost process rather than claiming session continuity across daemon death.
- **D3 — Use native process ownership.** Unix uses a session/foreground process group plus platform ownership tracking. Windows uses ConPTY and a kill-on-close Job Object with tested process admission.

## Implementation Steps

1. **Implement `crates/tamma-pty/src/unix.rs` and `windows.rs`** (AC1). Open PTY/ConPTY, set initial dimensions and cwd, attach the process to its session/job, and return supervised streams. Ensure failure paths close descriptors and terminate partial children.

2. **Implement `ring.rs`** (AC2). Track newline boundaries and monotonic offsets with a segmented bounded byte ring. Trim complete lines where possible and mark a partially retained leading segment. Limit each subscriber queue and disconnect or resync slow consumers.

3. **Wire `TerminalActor` to `terminal.attach`** (AC3). Keep actor independent of connection lifetime, register readers and return retained segment limit and precise cursor, then send live output without a replay/live race.

4. **Implement `lease.rs`** (AC4). Generate increasing fences in the actor, tie grants to connection and principal, enforce expiry on each write, and reject old or duplicate per-lease frame numbers before OS writes.

5. **Implement supervisor cleanup and shutdown** (AC5). Wait and reap owned children, disarm leases, and close handles with bounded graceful/force windows. Reconcile owned remnants by process birth identity on next daemon startup.

## Data & Schemas

`TerminalSession { terminal_id, workflow_id, worktree_id, epoch, state, process_birth, exit_status? }`. `ReadCursor { epoch, byte_offset }` returns `head, retained_from, truncated, segments`. `WriterLease { principal_id, connection_id, epoch, fence, expires_at }`. Input and resize include lease fence and monotonically increasing per-lease frame sequence. Acknowledgements describe accepted frames, with no auto-replay across leases.

## Events

Emit bounded `TERMINAL.SPAWN.SUCCEEDED/FAILED`, `TERMINAL.EXIT.RECORDED` and `TERMINAL.LEASE.CHANGED` state through D2-2, tagged by workflowId and terminalId. Output, keystrokes and resize traffic use ephemeral streams and omit contents from event/log payloads.

## TDD Test Plan

Write the named fixtures with the affected contract or behavior first. Run them against the normal entry point in the relevant integration harness as well as the isolated unit seam where applicable.

- **`native_spawn_resize_and_failed_start` (AC1).** Run an interactive fixture printing cwd and terminal dimensions, then inject process creation failure and check OS handles and process count.
- **`ring_bounds_and_resume_gap` (AC2).** Push 5,001 lines, 8 MiB + one byte, a long line and fragmented Unicode. Assert memory/data caps and exact gap metadata for each.
- **`reattach_after_view_exit` (AC3).** Start a shell, consume a prefix, close first UI, then connect a second client and verify same process identity, no duplicate bytes and explicit reset on a fabricated epoch.
- **`competing_terminal_writers` (AC4).** Race writers, inject a stale input after transfer, and assert the shell observed exactly the authorized input.
- **`process_tree_exit_cleanup` (AC5).** Launch a child/grandchild tree and test natural exit, Stop, daemon exit, and PID reuse simulation on native harnesses.

## Definition of Done

| AC | Satisfied by step | Verified by |
|---|---|---|
| 1 — Native terminal startup | 1 | `native_spawn_resize_and_failed_start` |
| 2 — Bounded scrollback | 2 | `ring_bounds_and_resume_gap` |
| 3 — Detach and resume | 3 | `reattach_after_view_exit` |
| 4 — Single-writer fencing | 4 | `competing_terminal_writers` |
| 5 — Exit and cleanup | 5 | `process_tree_exit_cleanup` |

## Dependencies & Sequencing

- [D2-1](../story-D2-1/D2-1-tammad-rust-daemon-and-local-ipc.md) — Session IPC and binary framing
- [D2-2](../story-D2-2/D2-2-sqlite-wal-dcb-event-store-and-projections.md) — Terminal lifecycle metadata and optional capped artifact references

Land OS spawn/cleanup first, then actor and ring tests. Implement read resume before lease-controlled write/resize and final CLI reattach test.

## Risks & Mitigations

- Child processes may outlive a shell or PID reuse may target another process. Use native handles or birth identity tracking, reap with bounded escalation, and report ambiguous identity.
- Holding a blocking PTY read on Tokio starves IPC. Run platform I/O through cancellable blocking workers or native async facilities and cap fan-out buffers.
