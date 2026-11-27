# Implementation Plan — Story D2-2: SQLite WAL DCB Event Store and Projections

## Scope & Deliverable

Deliver `tamma-store` with real WAL transactions, a crash-recoverable blob store, cursor views and deterministic as-of replay. The target source paths below describe the planned workspace.

## Pre-Reading

- [Story D2-2](./D2-2-sqlite-wal-dcb-event-store-and-projections.md) — acceptance contract
- [Product specification](../../../spec/PRODUCT-SPEC.md)
- [Master system design](../../../architecture/SYSTEM-DESIGN.md)
- [Event sourcing and workflows](../../../architecture/EVENT-SOURCING-AND-WORKFLOWS.md)

## Design Decisions

- **D1 — One blocking writer.** A bounded Tokio channel feeds a dedicated SQLite writer thread. Readers use short snapshot transactions.
- **D2 — Tag predicates define consistency.** Use typed tag/type selector groups, an observed committed head, and a writer recheck to prevent a first-event race.
- **D3 — Versioned reducers and blob guarantees.** Pin mandatory workflow data. Keep seek indexes rebuildable and redact diagnostics before serialization.

## Implementation Steps

1. **Create `crates/tamma-store/src/migrations` and `writer.rs`** (AC1). Apply transactional migrations before opening IPC. Set WAL/FULL on the writer and foreign keys on all connections. Add typed event envelopes, bounded batch sizes, and a tag lookup with indexed keyset reads.

2. **Implement `boundary.rs` and `projection.rs`** (AC2). Begin immediate on the writer, check the principal/ID receipt, seek matching events beyond expected head, and stage reducer writes with the receipt and effect intent. A failed reducer rolls back the complete transaction. Publish commit hints after success.

3. **Implement `blob.rs`** (AC3). Stage private files and fsync before atomic content-addressed publish, transactionally pin live references, recheck collection candidates under coordinator fencing, and perform bounded startup orphan reconciliation.

4. **Implement `replay.rs` and versioned reducer adapters** (AC4). Create read-only tag seeks, sparse checkpoints every 512 relevant events as a provisional spacing, and fixed-head bucket counts. Select compatible checkpoints then fold to the target. Rebuild shadow projections and swap only at an exact writer head.

5. **Add `backup.rs` and store diagnostics** (AC5). Pin the exported manifest's artifacts, use SQLite backup, and exercise restore on a fresh state root. Record passive checkpoint and busy metrics. Reject unknown reducer versions before mutating affected projections.

## Data & Schemas

Use the architecture's `events`, `event_tags`, `projections`, `document_instances`, `workflow_instances`, `bookmarks`, `command_receipts`, `effect_intents` and `replay_checkpoints` layouts. Add a blob index `(digest, size, retention_class, ref_count, last_access)` with bounded size accounting. Use a named migration ledger and shadow projection generations with an atomic active-pointer swap. APIs are `event.query`, `replay.timeline`, and `replay.stateAt` plus the D2-1 read snapshot port.

## Events

Validate registered `AGGREGATE.ACTION.STATUS` and payload versions on append. Replay consumes events without effects. Storage health and optional cache eviction use bounded diagnostics. Domain fields for required artifact references include digest, size and retention class.

## TDD Test Plan

Write the named fixtures with the affected contract or behavior first. Run them against the normal entry point in the relevant integration harness as well as the isolated unit seam where applicable.

- **`wal_append_migration_and_tag_index` (AC1).** Assert PRAGMA values, reopen a previous-version fixture, capture EXPLAIN QUERY PLAN for tag paging, and verify event and tag values after kill/restart.
- **`dcb_first_append_and_crash_matrix` (AC2).** Race a previously empty scope twice and two independent scopes, then kill subprocesses immediately before and after commit using barriers.
- **`blob_publish_eviction_and_recovery` (AC3).** Interrupt after temporary write, publish and commit in separate fixtures. Verify required body checksum, optional eviction, out-of-space error and orphan recovery.
- **`historical_replay_and_shadow_projection` (AC4).** Check genesis, checkpoint boundary, clock reversal and historical before/after states. Verify 100k-event incremental/replay hash parity and absence of effect dispatch.
- **`backup_restore_and_version_gate` (AC5).** Write while exporting and compare restored head and artifact hashes. Inject an unsupported version and assert no advance and actionable failure.

## Definition of Done

| AC | Satisfied by step | Verified by |
|---|---|---|
| 1 — WAL and append path | 1 | `wal_append_migration_and_tag_index` |
| 2 — DCB concurrency and atomic projections | 2 | `dcb_first_append_and_crash_matrix` |
| 3 — Blob caps and retention | 3 | `blob_publish_eviction_and_recovery` |
| 4 — Point-in-time replay and timeline | 4 | `historical_replay_and_shadow_projection` |
| 5 — Recovery and consistent export | 5 | `backup_restore_and_version_gate` |

## Dependencies & Sequencing

- [D2-1](../story-D2-1/D2-1-tammad-rust-daemon-and-local-ipc.md) — Consume the command/cursor interface agreed with the transport. The writer can be tested in-process before transport integration.

Establish event and tag migrations, then transaction tests and receipt integration. Build blob and replay readers against the real store and complete wire tests once D2-1 connects.

## Risks & Mitigations

- Reader stalls can grow WAL indefinitely. Bound transaction time and page reads, publish WAL/checkpoint health, and use a patched bundled SQLite release.
- Disk failure can leave an orphan file or make an optional artifact unavailable. Order file durability before references, verify digests, and reconcile files using the blob index.
