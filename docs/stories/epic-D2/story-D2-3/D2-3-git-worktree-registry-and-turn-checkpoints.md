# Story D2-3: Git Worktree Registry and Turn Checkpoints

Status: drafted

## User Story

As a **developer running parallel workflows**,  
I want daemon-managed worktrees with turn-specific diffs and recoverable checkpoints,  
So that each workflow starts from the intended base and incoming changes never appear as agent edits.

## Priority

P0 — ADL coding, diff review, and provider handoffs require reproducible workspace identities

## Scope

System Git runner, worktree creation/reconciliation, repository locking, turn snapshots, diff reads and guarded rollback/fork inputs. Remote repository policy comes from the action catalog.

## Architectural Context

Keep checkouts under the daemon state root and let Git own repository objects. A checkpoint belongs to the canonical app turn and is independent of the provider account. [Event sourcing and workflows](../../../architecture/EVENT-SOURCING-AND-WORKFLOWS.md)

## Acceptance Criteria

1. **Base ref and worktree registry.** A worktree starts at the exact requested resolvable local, remote-tracking, or commit ref even when the repo defaults elsewhere. Invalid/ambiguous refs fail clearly. Two workflows have distinct worktree paths and refs.

2. **Coordination and restart.** Same-repo Git mutations serialize across path aliases. Different repos can progress concurrently. A restart reconciles a Git worktree created before the event transaction, while dirty and foreign paths survive.

3. **Turn checkpoint capture.** A turn captures before/after tracked and eligible untracked content, including staged changes, deletes, renames, symlinks and binary metadata. Capture preserves the user's index.

4. **Incoming changes excluded.** A pulled or merged file with no turn-authored edit is absent from turn diff. An agent edit before or after a managed integration remains represented. An unobserved external base transition returns attribution uncertainty.

5. **Bounded diff and restore guard.** Unified and split clients page the same normalized hunks. Large/binary files use bounded summaries. A rollback across an incompatible or changed worktree is refused before writing.

## Technical Notes

Never run arbitrary shell command strings for Git. Reject ambiguous user refs and pass pathspec separators. Define turn capture over tracked files and eligible nonignored untracked files, with explicit bounds and binary metadata.

## Dependencies

- [D2-1](../story-D2-1/D2-1-tammad-rust-daemon-and-local-ipc.md) — Workspace RPC
- [D2-2](../story-D2-2/D2-2-sqlite-wal-dcb-event-store-and-projections.md) — Registry, intent and checkpoint event transactions

## Estimated Effort

7–9 days

## Change Log

| Date | Version | Changes | Author |
|---|---|---|---|
| 2026-11-26 | 1.0.0 | Initial story draft | Codex |
