# Project folders and delegated threads

Investigated against 1524247 before implementation.

- Settings renders projected projects without a registration action in `apps/desktop/src/lib/components/settings/ProjectsSection.svelte:15`. The reducer already understands registration events in `apps/desktop/src/lib/stores/projection.ts:281`.
- Desktop chat sends only the project ID and text in `apps/desktop/src/lib/stores/daemon.svelte.ts:396`. The daemon dispatches it directly to the workflow runtime in `crates/tammad/src/ipc/workflows.rs:69`. Root creation is a separate operation in `crates/tamma-threads/src/tree.rs:650`.
- Delegation checks out a worktree in `crates/tamma-threads/src/delegation.rs:569`, but the turn assembled at `crates/tamma-threads/src/tree.rs:1411` carries no working directory.
- Merge-back writes a context transfer in `crates/tamma-threads/src/tree.rs:1866`. Its Git commands at lines 1904 and 1911 only inspect changes.
- Review requests a checkpoint ID in `apps/desktop/src/lib/components/right/CheckpointsPanel.svelte:41` even though the diff operation accepts a worktree ID.
- The settled output is clipped at `crates/tamma-threads/src/tree.rs:1599`. Messaging displays a fixed acknowledgement in `apps/desktop/src/lib/stores/daemon.svelte.ts:420`.
- The inspector loads roots once in `apps/desktop/src/lib/components/dock/ThreadTreeInspector.svelte:53`. Workflow stages live in the desktop subthread projection.
