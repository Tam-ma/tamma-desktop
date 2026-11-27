# Implementation Plan — Story D2-5: Supervised TS Engine Bridge and Hot-Path Contracts

## Scope & Deliverable

Ship the `packages/ts-engine-bridge` worker, Rust supervisor, and shared IPC contract fixtures, wired through the supported CLI compatibility entry points. The target source paths below describe the planned workspace.

## Pre-Reading

- [Story D2-5](./D2-5-supervised-ts-engine-bridge-and-hot-path-contracts.md) — acceptance contract
- [Product specification](../../../spec/PRODUCT-SPEC.md)
- [Master system design](../../../architecture/SYSTEM-DESIGN.md)
- [Event sourcing and workflows](../../../architecture/EVENT-SOURCING-AND-WORKFLOWS.md)
- Tamma's package entry points and exports for [orchestrator](../../../../../Tamma/packages/orchestrator/package.json), [providers](../../../../../Tamma/packages/providers/package.json), and [platforms](../../../../../Tamma/packages/platforms/package.json).
- Tamma's CLI compatibility fixtures for [config precedence](../../../../../Tamma/packages/cli/src/config-layered.test.ts), [headless service mode](../../../../../Tamma/packages/cli/src/commands/start-service-mode.test.ts), and [process-issue](../../../../../Tamma/packages/cli/src/commands/process-issue.test.ts).

## Design Decisions

- **D1 — Spawn per lifecycle demand.** Pool only operations with compatible account isolation. Lazy startup is single-flight, and idle teardown waits for zero calls and no native state pinned to the worker.
- **D2 — Use inherited private handles.** The daemon starts a pinned Node/artifact tuple on private IPC handles. Reserve stdout/stderr for adopted protocol or bounded diagnostics according to the launcher contract.
- **D3 — Require an effect fence.** Record durable intent before delegated mutable operations. Do not redispatch unknown external effects without a reconciliation result.

## Implementation Steps

1. **Create `crates/tammad/src/bridge/supervisor.rs`** (AC1). Resolve artifact and Node version, maintain absent/starting/ready/draining states, track active calls/leases and apply an injectable idle timer. Close and reap the worker by owned handles.

2. **Create `packages/contracts/src/bridge` schemas and Rust DTOs** (AC2). Negotiate authoritative protocol and required operation features on startup. Bound frame size and diagnostics. Enforce descriptor-specific params and redact handles and secrets.

3. **Implement `packages/ts-engine-bridge/src/dispatch.ts`** (AC3). Bind a fixed operation registry to pinned package exports and send host-side Git, state and PTY requests through typed ports. Compare normalized CLI behavior to D1 fixtures through the daemon entry point.

4. **Wire `bridge/effects.rs` and lifecycle hooks** (AC4). Attach durable effect IDs and fences, terminate timed-out owned groups after a grace window and ask the effect reconciler for outcome. Pass definitive results to the writer and reject old generation replies.

5. **Add startup wiring and integration instrumentation** (AC5). Make bridge factories available only to callers declaring a legacy operation. Route native hot paths through their Rust services and bound worker stdout/stderr ingestion.

## Data & Schemas

`BridgeHello { major, minor, contract_digest, engine_version, capabilities }`. `BridgeCall { request_id, effect_id, attempt_fence, operation, params, deadline }`. Terminal call results carry normalized outcome and typed payload. Keep Rust and TS fixtures under `packages/contracts` for both message decoding and effect authorization. Windows subprocess isolation uses native restricted handle inheritance and job ownership.

## Events

Emit `BRIDGE.CALL.SUCCEEDED/FAILED/UNCERTAIN` with operation, effect ID and stable error category when relevant to execution. Normal idle/spawn diagnostics remain in bounded logs. Legacy operations emit canonical domain events through the writer.

## TDD Test Plan

Write the named fixtures with the affected contract or behavior first. Run them against the normal entry point in the relevant integration harness as well as the isolated unit seam where applicable.

- **`lazy_worker_singleflight_and_idle` (AC1).** Start daemon with Node probe fake, race two calls, hold one across idle expiry, then release and assert process teardown.
- **`bridge_schema_cross_language` (AC2).** Round-trip positive and negative Rust/TS fixtures including malformed responses, oversized frames and version skew.
- **`legacy_cli_parity_matrix` (AC3).** Exercise representative start/process-issue, approval and config precedence fixtures. Count actual external effects to prove dry-run performs none.
- **`bridge_kill_after_dispatch` (AC4).** Kill before and after scripted upstream effect, verify directly reconciled result vs uncertain bookmark, then attempt late callback after recreation.
- **`native_hot_paths_without_node` (AC5).** Remove Node from the test launch configuration and drive native reads, Git and PTY through IPC. Assert zero worker attempts and unaffected replay.

## Definition of Done

| AC | Satisfied by step | Verified by |
|---|---|---|
| 1 — Lazy spawn and idle teardown | 1 | `lazy_worker_singleflight_and_idle` |
| 2 — Contract compatibility | 2 | `bridge_schema_cross_language` |
| 3 — Legacy package parity | 3 | `legacy_cli_parity_matrix` |
| 4 — Cancellation and ambiguity recovery | 4 | `bridge_kill_after_dispatch` |
| 5 — Native hot-path independence | 5 | `native_hot_paths_without_node` |

## Dependencies & Sequencing

- [D2-1](../story-D2-1/D2-1-tammad-rust-daemon-and-local-ipc.md) — Negotiation and request framing
- [D2-2](../story-D2-2/D2-2-sqlite-wal-dcb-event-store-and-projections.md) — Effect reconciliation and canonical state
- [D2-3](../story-D2-3/D2-3-git-worktree-registry-and-turn-checkpoints.md) — Use the Git port for managed workspace effects
- [D2-4](../story-D2-4/D2-4-pty-conpty-terminal-supervisor-and-scrollback.md) — Terminal ownership remains in the native supervisor

Pin contracts first and implement fake-worker tests. Wire legacy adapters incrementally. Profiles and metering for D3 JS adapters layer onto this process boundary.

## Risks & Mitigations

- Version skew can produce incorrect behavior. Fail before dispatch on incompatible major or required capabilities and pin the daemon/worker package set.
- Repeated worker crashes can consume memory or replay effects. Apply backoff, fence stale replies, and resolve uncertain effects through the outbox path.
