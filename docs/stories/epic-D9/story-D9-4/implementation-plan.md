# Implementation Plan — Story D9-4: Thread Tree Inspector, Provider Matrix, and Config Studio

## Scope & Deliverable

D5 supplies desktop workspace and lazy streams, D6 supplies quota and approval UX, and D7 supplies remote projections. D9-4 uses D9-1 through D9-3 daemon contracts from both clients. Planned source locations are `apps/desktop/src/features/threads/`, `apps/desktop/src/features/config-studio/`, `apps/cli/src/commands/`, `packages/contracts/`.

## Pre-Reading

- [Story D9-4](./D9-4-thread-tree-inspector-provider-matrix-and-config-studio.md)
- [Master system design and ADR-D7](../../../architecture/SYSTEM-DESIGN.md#adr-d7-local-direct-execution-agent-runtime-replacing-saas-ci-runner-dispatch)
- [Thread and config architecture](../../../architecture/ORCHESTRATOR-THREADS-AND-CONFIG-SYSTEM.md)
- [Local event sourcing and workflow execution](../../../architecture/EVENT-SOURCING-AND-WORKFLOWS.md)
- [Provider contracts and failover](../../../architecture/MULTI-ACCOUNT-PROVIDERS-AND-FAILOVER.md)

## Design Decisions

- Reuse existing workspace and composer surfaces. Keep list and detail subscriptions independent.
- Drive both clients from daemon validation and command receipts.

## Implementation Steps

1. **Live tree inspector** (AC1). desktop_tree_resubscribe

2. **Provider matrix** (AC2). desktop_matrix_chain_edit

3. **Config Studio** (AC3). studio_layered_edit_roundtrip

4. **CLI parity** (AC4). cli_config_thread_parity

## Data & Schemas

`ThreadSummary { thread_id, parent_thread_id, provider_instance_id, model_id, branch, state, timestamps, last_seq }`; `ConfigDraft { project_id, layer, base_generation, path_digest, text_or_patch }`; `Diagnostic { code, source, pointer, range?, severity }`. Reuse D3 observation windows and D2 command receipts.

## Events

Subscribe to scoped thread, provider and config deltas with snapshot/cursor recovery. Mutations use daemon receipts and expected revisions. Show failover by sequence and thread ID to prevent repeated announcements after reconnect.

## TDD Test Plan

Write fixtures against the acceptance contract and exercise the normal daemon entry point alongside isolated reducers or adapters.

- **`Use a virtualized tree with stable IDs, keyboard navigation, accessible text labels and stable selection. Bind summaries at a common cursor and attach detail streams only to selection. Handle gaps, cancellation, reconnect and expired artifacts. Reuse the existing decision inbox and reassignment controls.` (AC1).** Use a deep mixed-state fixture with reconnect beyond replay window, fast focus changes and failover. Assert order, selection, scoped stream disposal and screen-reader feedback.
- **`Bind D9-2 inventory and D9-3 save commands. Offer drag-and-drop plus keyboard reorder; validate eligible instances, disambiguate same-provider accounts and show cooldown, stale and unsupported data. Route manual switches through the D3 handoff pipeline and show the committed result.` (AC2).** Edit a chain concurrently from CLI and desktop, reorder by keyboard and attempt a blocked/manual switch. Assert conflict handling, quota semantics and state convergence.
- **`Bind raw and visual editing to the same draft and daemon validation API. Expose read-only built-in assets and explicit target for overrides/ejection. Render DAG from compiled graph and pin by version. Keep runtime overrides visible, secrets redacted and locked floors apparent. Preserve authored comments and unknown supported fields on structured edits.` (AC3).** Edit a role visually and raw, inspect provenance at all four layers, save a valid workflow pin, reject a cyclic draft and stale concurrent edit, and inspect MCP health and policy locks.
- **`Implement thin IPC commands and share target-layer, generation and diagnostic semantics with Studio. Support `threads --tree` with live subscription in interactive mode, `agents edit <role>` through the configured editor, `templates eject <template>` to an explicit user/repo layer, `workflows run <workflow> --issue TAM-12`, and `config show --resolved --project <path>`. Keep redirected output deterministic and errors actionable.` (AC4).** Drive all command families against the daemon, verify Studio reflects each committed edit, and exercise collision-safe ejection, invalid editor save, redacted provenance and offline daemon failure.

## Definition of Done

| AC | Satisfied by step | Verified by |
|---|---|---|
| 1 — Live tree inspector | 1 | `Use a virtualized tree with stable IDs, keyboard navigation, accessible text labels and stable selection. Bind summaries at a common cursor and attach detail streams only to selection. Handle gaps, cancellation, reconnect and expired artifacts. Reuse the existing decision inbox and reassignment controls.` |
| 2 — Provider matrix | 2 | `Bind D9-2 inventory and D9-3 save commands. Offer drag-and-drop plus keyboard reorder; validate eligible instances, disambiguate same-provider accounts and show cooldown, stale and unsupported data. Route manual switches through the D3 handoff pipeline and show the committed result.` |
| 3 — Config Studio | 3 | `Bind raw and visual editing to the same draft and daemon validation API. Expose read-only built-in assets and explicit target for overrides/ejection. Render DAG from compiled graph and pin by version. Keep runtime overrides visible, secrets redacted and locked floors apparent. Preserve authored comments and unknown supported fields on structured edits.` |
| 4 — CLI parity | 4 | `Implement thin IPC commands and share target-layer, generation and diagnostic semantics with Studio. Support `threads --tree` with live subscription in interactive mode, `agents edit <role>` through the configured editor, `templates eject <template>` to an explicit user/repo layer, `workflows run <workflow> --issue TAM-12`, and `config show --resolved --project <path>`. Keep redirected output deterministic and errors actionable.` |

## Dependencies & Sequencing

- [D9-1 thread runtime](../story-D9-1/D9-1-thread-subthread-tree-runtime-and-context-transfer.md)
- [D9-2 capabilities and delegation](../story-D9-2/D9-2-orchestrator-multi-provider-delegation-and-panels.md)
- [D9-3 config resolver](../story-D9-3/D9-3-layered-tamma-config-agents-templates-and-workflows.md)
- [Desktop workspace design](../../../design/DESKTOP-UI-UX-DESIGN.md)
- [CLI design](../../../design/CLI-MODE-AND-HANDOFF-DESIGN.md)

Develop read-only views against D9 contracts first, then connect edits after D9-3 generation checks and validate the end-to-end CLI/Studio round trip.

## Risks & Mitigations

- Out-of-order stream data can cross selected nodes. Fence delivery by stream identity and drop old subscriptions on focus change.
- A raw editor can overwrite a newer save. Apply expected generation and source digests and show the conflicting diff.
