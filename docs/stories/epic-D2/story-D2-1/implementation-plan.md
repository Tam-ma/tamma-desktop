# Implementation Plan — Story D2-1: tammad Rust Daemon and Local IPC

## Scope & Deliverable

Ship the `tammad` foreground/service entry and one client-compatible protocol with bounded resources, durable command results, and resumable streams. The target source paths below describe the planned workspace.

## Pre-Reading

- [Story D2-1](./D2-1-tammad-rust-daemon-and-local-ipc.md) — acceptance contract
- [Product specification](../../../spec/PRODUCT-SPEC.md)
- [Master system design](../../../architecture/SYSTEM-DESIGN.md)
- [Event sourcing and workflows](../../../architecture/EVENT-SOURCING-AND-WORKFLOWS.md)

## Design Decisions

- **D1 — The OS account is the local principal.** Bind the Unix socket inside an owner-only directory. Use Windows ACLs restricted to the target SID and reject remote pipe clients.
- **D2 — One frame grammar per negotiated connection.** Start with length-prefixed JSON control frames. Negotiate CBOR only for supported methods or stream frames and bind encoding to a frame kind. Reject incompatible major versions before dispatch.
- **D3 — Commit-before-response.** Read/write methods use distinct admission. The store serializes commits and identifies completed mutations by principal, command ID and canonical request digest.

## Implementation Steps

1. **Implement `crates/tammad/src/bootstrap.rs`** (AC1). Canonicalize the state root, take the advisory OS file lock, record PID, start identity and protocol metadata, and expose readiness only after store recovery and listener bind. Drain commits on graceful shutdown and unlink the owned endpoint before releasing the lock.

2. **Implement `crates/tammad/src/ipc/transport.rs`** (AC2). Create the Unix endpoint inside the private root and verify same-user peer credentials where available. Create the pipe with owner SID DACL and first-instance protection and verify the accepted client SID. Derive principal from transport credentials.

3. **Implement `ipc/codec.rs` and `packages/contracts/src/ipc`** (AC3). Perform lengths and codec agreement before decoding. Bound CBOR nesting and collection size, support partial frame reads, and reject trailing bytes. Generate shared cross-language fixtures.

4. **Wire `ipc/router.rs` to the command port** (AC4). Authorize and validate the request, pass normalized typed command to the writer, and return the committed receipt after the commit acknowledgement. Keep request ID separate from command ID and map conflicts to RPC application errors.

5. **Implement `ipc/subscriptions.rs`** (AC5). Register a bounded hint receiver before reading a consistent head. Replay or snapshot through that head, deduplicate later hints by seq and recover missed notification intervals from the store. On overflow disconnect with a recoverable cursor error.

## Data & Schemas

Use a big-endian u32 frame-body length, then a one-byte frame kind and payload. The length includes the frame kind and must be in [2, 1,048,576]. Use JSON-RPC 2.0 request IDs for response matching. Mutation params contain UUIDv7 `command_id`; the canonical digest covers the negotiated-semantic method and normalized mutation params. JSON cursors are decimal strings. `hello` negotiates protocol range, encodings and features. `sync.subscribe` accepts `scope, after_seq, store_id` and replies with a replay or snapshot plus high-water. Name typed errors for unsupported protocol, overload, ID reuse, and 409-style domain conflict.

## Events

Infrastructure startup and connection failures use bounded local diagnostics. Mutation handlers emit their domain events via D2-2. Transport sends committed deltas and cursor watermarks. Retry returns a receipt without adding a second domain event.

## TDD Test Plan

Write the named fixtures with the affected contract or behavior first. Run them against the normal entry point in the relevant integration harness as well as the isolated unit seam where applicable.

- **`daemon_lock_and_restart` (AC1).** Launch concurrent processes through a filesystem alias, kill the owner, then assert one writer and successful attach to its successor.
- **`local_access_policy` (AC2).** Assert Unix file mode and foreign-UID denial and inspect the Windows pipe DACL/SID and remote-client rejection in the native harness.
- **`bounded_codec_matrix` (AC3).** Exercise zero, max, max+1, partial, coalesced, malformed, and unnegotiated frames and verify that a bad frame cannot debit a handler.
- **`receipt_lost_reply_and_competing_command` (AC4).** Drop the reply after commit, restart, retry with new request ID, then race stale responses and assert exact event and receipt counts.
- **`subscription_snapshot_crossover` (AC5).** Inject writes during snapshot, live attach and queue overflow. Verify ordered coverage with exactly 128 and 129 matching events and an oversized delta.

## Definition of Done

| AC | Satisfied by step | Verified by |
|---|---|---|
| 1 — Headless lifecycle and instance lock | 1 | `daemon_lock_and_restart` |
| 2 — OS-local access | 2 | `local_access_policy` |
| 3 — Framing and negotiation | 3 | `bounded_codec_matrix` |
| 4 — Command routing and idempotency | 4 | `receipt_lost_reply_and_competing_command` |
| 5 — Cursor synchronization | 5 | `subscription_snapshot_crossover` |

## Dependencies & Sequencing

- [D2-2](../story-D2-2/D2-2-sqlite-wal-dcb-event-store-and-projections.md) — Receipt and cursor transactions are required for the live integration. Develop transport against the store port first.

Implement lock and transport first, then codec and router. Land D2-2's store-backed seam before enabling mutations and event subscriptions in release builds.

## Risks & Mitigations

- Stale PID/socket records can misidentify a healthy daemon. Hold an OS lock for the process lifetime, verify instance metadata, and clean stale IPC only while holding it.
- Slow clients can exhaust service memory. Limit connections, requests, queue and frame bytes, and cancel reads/subscriptions on disconnect while preserving admitted commits.
