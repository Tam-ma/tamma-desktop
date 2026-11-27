# Story D2-4: PTY/ConPTY Terminal Supervisor and Scrollback

Status: drafted

## User Story

As a **developer using CLI and desktop together**,  
I want a durable terminal session with resumable output and one input owner,  
So that I can leave one client and reattach from another without restarting the shell.

## Priority

P0 — Core local execution depends on correct process ownership and bounded terminal streaming

## Scope

Daemon-owned Unix PTY and Windows ConPTY sessions, lifecycle, ring buffer, output cursors, input and resize lease, and cleanup. D7 authenticates remote readers/writers.

## Architectural Context

Terminal traffic uses D2-1 negotiated frames with PTY epoch and byte offset. The supervisor owns OS process handles and buffers independently of connected clients. [Event sourcing and workflows](../../../architecture/EVENT-SOURCING-AND-WORKFLOWS.md)

## Acceptance Criteria

1. **Native terminal startup.** Interactive shell input/output and resize work via Unix PTY and Windows ConPTY in the selected workspace. Spawn failure propagates without leaving an orphan.

2. **Bounded scrollback.** A burst exceeding 5,000 lines or 8 MiB is bounded, reports exact retained offset, and leaves a slow client recoverable. Long lines and split multibyte input do not panic.

3. **Detach and resume.** Closing one or all UI clients leaves a live shell usable from another client. Reattach from a retained cursor receives only newer bytes. Expired or wrong-epoch cursors return reset metadata.

4. **Single-writer fencing.** Two simultaneous acquisitions grant one lease. Disconnect, timeout, or transfer invalidates prior input and resize frames. Read-only clients still receive output.

5. **Exit and cleanup.** Stopping or losing an owned terminal cleans known process descendants. Normal exit records its status once, supports bounded post-exit scrollback, and rejects further input.

## Technical Notes

Store raw terminal bytes and count logical LF-delimited lines. An overlong partial line may be truncated at the byte limit. A new viewer gets explicit decoder/reset metadata on truncation and handles split UTF-8 and escape sequences.

## Dependencies

- [D2-1](../story-D2-1/D2-1-tammad-rust-daemon-and-local-ipc.md) — Session IPC and binary framing
- [D2-2](../story-D2-2/D2-2-sqlite-wal-dcb-event-store-and-projections.md) — Terminal lifecycle metadata and optional capped artifact references

## Estimated Effort

6–8 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-26 | 1.0.0 | Initial story draft | Codex |
