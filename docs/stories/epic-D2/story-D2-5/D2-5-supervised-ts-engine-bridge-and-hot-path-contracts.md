# Story D2-5: Versioned `@tamma/document-contracts` & Pure-Rust Wire Parity (TS Bridge Retired)

Status: drafted

## User Story

As a **developer running Pure-Rust TammaDesktop alongside Tamma SaaS**,  
I want a versioned `@tamma/document-contracts` JSON Schema package with automated Rust (`serde`) and TypeScript (`zod`) codegen and zero Node.js runtime sidecars,  
So that TammaDesktop stays 100% Pure Rust from Day 1 (`≤40 MiB` daemon idle, `<15 ms` CLI startup) while preserving strict wire compatibility with `Tam-ma/tamma` SaaS across all 17 Typed Work Documents, DCB envelopes, and Action Catalog keys.

## Priority

P0 — Locks Pure-Rust Day 1 (`pure-rust-day-1` + `versioned-schema-package` Lawh decisions) and retires any transitional Node.js runtime bridge before implementation starts.

## Scope

Versioned `@tamma/document-contracts` JSON Schema source of truth, automated Rust/TS type & validator generation, golden round-trip fixture suite, and versioned IPC capability negotiation between `tammad`, `tamma-cli`, Desktop (Svelte 5), and Mobile (Expo). **Explicitly out of scope / retired:** spawning or supervising any Node.js worker bridge process.

## Architectural Context

Per Owner Decision (`pure-rust-day-1`), Rust owns 100% of `tammad` (DCB state, workflow engine, Git checkpoints, PTY, providers, connectors, scheduling, admission) and `tamma-cli` (`clap` + `ratatui`). Zero Node.js runtime is bundled or spawned by `tammad`. [Event sourcing and workflows](../../../architecture/EVENT-SOURCING-AND-WORKFLOWS.md)

## Acceptance Criteria

1. **Zero Node.js runtime bridge.** `tammad` and `tamma-cli` execute with zero Node.js processes, zero JS worker sidecars, and zero external runtime dependencies. Headless idle RSS remains `≤40 MiB`.

2. **Canonical `@tamma/document-contracts` schemas & dual codegen.** All 17 Typed Work Documents, DCB event envelopes (`AGGREGATE.ACTION.STATUS`), `ContextHandoff`, `ServerProviderUsageLimits`, and Action Catalog keys are defined once as versioned JSON Schemas and generate both Rust (`tamma-core` `serde` structs + validators) and TypeScript (`zod` schemas + types for Desktop Svelte 5, Mobile Expo, and `Tam-ma/tamma` SaaS).

3. **Golden fixture wire parity & schema drift CI gate.** Automated round-trip tests assert byte/semantic parity between Rust `serde` and TypeScript `zod` parsers across valid, edge, and invalid fixtures; incompatible major schema versions fail closed during IPC handshake before any effect executes.

4. **Versioned IPC & Tauri typegen (`tauri-specta`).** Daemon RPC methods and multiplexed event payloads expose versioned capability negotiation; `tauri-specta` generates strictly typed TypeScript bindings for the Tauri 2 + Svelte 5 frontend directly from Rust definitions.

5. **Native hot-path independence.** Project/workflow reads, event replay, Git diff, provider supervision, and PTY streaming run 100% natively in Rust with deterministic cancellation and bounded memory.

## Technical Notes

Replaces the original transitional Node bridge scope per locked Lawh decisions `pure-rust-day-1`, `pure-rust-cli`, and `versioned-schema-package`. Keep filename stable for existing relative link integrity across sprint docs.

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
