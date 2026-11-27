# Story D2-1: tammad Rust Daemon and Local IPC

Status: drafted

## User Story

As a **terminal-first developer**,  
I want one background daemon that CLI and desktop can attach to and resume,  
So that closing a client or losing a reply preserves my work and I can retry commands safely.

## Priority

P0 — Every local execution and UI client needs the authenticated shared daemon entry point

## Scope

Headless lifecycle, single-instance arbitration, OS-local IPC, framing and negotiation, request routing, stream resumption, and durable mutation receipts. D2-2 owns persistence internals.

## Architectural Context

Tauri calls the local transport through its Rust host. The same method schema and handler dispatch serve the CLI. Remote admission and pairing are D7. [Event sourcing and workflows](../../../architecture/EVENT-SOURCING-AND-WORKFLOWS.md)

## Acceptance Criteria

1. **Headless lifecycle and instance lock.** Two processes targeting the same canonical state root yield one lock holder and one attachable existing instance. A killed owner releases the lock and the next startup safely recovers the endpoint.

2. **OS-local access.** Unix endpoint mode is 0600 under a private directory. Windows uses a user-SID Named Pipe DACL and explicitly rejects remote clients. Default boot creates no TCP listener.

3. **Framing and negotiation.** Frames above 1 MiB or malformed lengths and kinds are rejected before allocation or decode. An unsupported major version produces a structured error. Compatible clients round-trip JSON-RPC and negotiated CBOR fixture frames.

4. **Command routing and idempotency.** A duplicate mutation after restart returns its original response. Reusing the ID for another payload conflicts. Two devices responding to the same bookmark with distinct IDs produce one successful decision.

5. **Cursor synchronization.** A client applies each matching delta at most once and resumes after disconnect. A gap above 128 matching events or the byte budget returns a compact snapshot. CLI and desktop clients independently observe the same persisted state.

## Technical Notes

Use one canonical state root identity and isolate the socket path from untrusted filesystem traversal. On Windows, resolve the standard state root to the user-SID pipe and use a deterministic state-root suffix only for explicit alternate roots that are supported in the same OS session.

## Dependencies

- [D2-2](../story-D2-2/D2-2-sqlite-wal-dcb-event-store-and-projections.md) — Receipt and cursor transactions are required for the live integration. Develop transport against the store port first.

## Estimated Effort

6–8 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-26 | 1.0.0 | Initial story draft | Codex |
