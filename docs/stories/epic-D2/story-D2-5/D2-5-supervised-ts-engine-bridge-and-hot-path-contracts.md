# Story D2-5: Supervised TS Engine Bridge and Hot-Path Contracts

Status: drafted

## User Story

As a **existing Tamma CLI user**,  
I want legacy engine and provider calls to keep their behavior through a supervised daemon,  
So that I keep CLI parity while the daemon stays lightweight when legacy components are idle.

## Priority

P0 — v0.1 preserves legacy entry points while the native runtime takes ownership

## Scope

Lazy Node worker for legacy orchestrator/providers/platforms, private bidirectional protocol, supervised lifecycle, and versioned IPC contracts. Owned Rust hot paths stay resident.

## Architectural Context

The bridge receives typed compatibility calls from the daemon and reports results. Rust owns DCB state, Git checkpoints, PTY, scheduling, and admission. The bridge cannot independently mutate SQLite. [Event sourcing and workflows](../../../architecture/EVENT-SOURCING-AND-WORKFLOWS.md)

## Acceptance Criteria

1. **Lazy spawn and idle teardown.** Headless idle starts no Node process. Concurrent compatible requests share one startup. The worker exits after the configured idle timeout only when calls and leases reach zero.

2. **Contract compatibility.** Shared `@tamma/contracts` fixtures decode on both sides. Compatible minor changes work and incompatible major/capability returns before any effect executes.

3. **Legacy package parity.** Scripted legacy orchestrator, providers and platforms resolve through the supported CLI paths, including dry-run and approval round-trip. Tests assert the native store still owns canonical workflow state.

4. **Cancellation and ambiguity recovery.** Worker disconnect or timeout settles the transport request. Safe read retry is bounded, an uncertain mutation is surfaced, and stale responses cannot commit after replacement.

5. **Native hot-path independence.** With the bridge absent, project and workflow reads, event replay, Git diff and PTY output continue. Worker failure and diagnostics cannot stall the writer.

## Technical Notes

Reuse D1 command fixtures for config precedence, service/interactive execution, dry-run and approvals. Resolve only package exports available in the pinned legacy build.

## Dependencies

- [D2-1](../story-D2-1/D2-1-tammad-rust-daemon-and-local-ipc.md) — Negotiation and request framing
- [D2-2](../story-D2-2/D2-2-sqlite-wal-dcb-event-store-and-projections.md) — Effect reconciliation and canonical state
- [D2-3](../story-D2-3/D2-3-git-worktree-registry-and-turn-checkpoints.md) — Use the Git port for managed workspace effects
- [D2-4](../story-D2-4/D2-4-pty-conpty-terminal-supervisor-and-scrollback.md) — Terminal ownership remains in the native supervisor

## Estimated Effort

6–8 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-26 | 1.0.0 | Initial story draft | Codex |
