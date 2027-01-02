---
schema: 1
kind: pr
pr: 1411
title: Sandbox worktree, shared, and orch thread turns
date: 2027-01-01
session: 29b06e35-0097-4f7e-9d2a-40df4d9c2891
agent: antigravity
---

## What happened

Thread turns in `worktree`, `shared`, and `orch` modes passed `cwd` to `ProviderHub` without a scratch folder, so `sandbox_candidate` stayed `None` and Claude Code shell commands ran unconfined (or failed closed when `TAMMA_SANDBOX_WRITE_ROOTS` was set). Fixes #1126 (TAM-172).

- Added `scratch_dir: Option<PathBuf>` to `tamma_threads::TurnRequest` (matching PR #1108's field name and shape) and forwarded it to `spec.approval_policy.scratch_dir` in `HubProviders::turn`.
- Prepared a `0700` private scratch folder before each turn in `Threads::drive_inner`: `Workspace::scratch_dir(worktree_id)` for `worktree` threads (and `shared` children working inside a parent's managed worktree), `OrcWorkdir::scratch_dir` (a per-turn `PrivateDirGuard` inside the orch worktree's `Workspace::scratch_dir`) for `orch` threads, and `<threads_root>/temp/<thread_id>` (kept separate from `scratch` threads' `<threads_root>/scratch/<thread_id>`) for `shared` threads in the project folder.
- Failed closed with `THREAD.WORKSPACE_UNAVAILABLE` (without running any turn) when the scratch folder cannot be created or verified.
- Cleaned up `shared` threads' private temp folders without following symlinks on `thread.cancel` (while keeping the checkout cleanup outcome `shared_untouched`), on terminal transitions (`completed`/`failed`), and during `Threads::recover`.
- Extended `ClaudeDriver`'s `tamma` MCP bypass check to allow `--tools read_only` alongside `--tools agent` so sandboxed thread turns with agent messaging disabled still reach Tamma's read-only MCP bridge.
- Added 6 end-to-end tests in `crates/tammad/tests/thread_turn_sandbox.rs` (including real macOS Seatbelt enforcement across `worktree`, `shared`, and `orch` modes).

## What we learned

- `tamma_workflows::orc::workdir::acquire` already creates a per-turn `0700` `PrivateDirGuard` inside `Workspace::scratch_dir(&rec.worktree_id)`, but `tamma-threads` was binding it to `_orch` and ignoring its `scratch_dir`. Using that per-turn subdir avoids collisions between concurrent `orch` turns and prevents unbounded temp growth on long-lived orch worktrees.
- `HubProviders::turn` passes `--tools read_only` on the injected `tamma` MCP server when a thread has no agent token; `ClaudeDriver`'s MCP bypass check previously only matched empty extra args or `--tools agent`, which only surfaced once thread turns received a sandbox launcher.
- `shared` children of a `worktree` parent store `worktree_path = parent.worktree_path` with `worktree_id = NULL`, so checking `Workspace::worktree_containing(cwd)` routes them to the managed worktree's scratch folder rather than creating an orphan per-thread folder.

## Keep doing

- Keep `shared` threads' per-thread temp folders under `<threads_root>/temp/<thread_id>`, separate from `<threads_root>/scratch/<thread_id>`, so `scratch`-mode threads' working directories and `shared`-mode temp directories never collide.
- Verify `cargo metadata --no-deps` before running `cargo clean` when disk space is tight so only the current worktree's build directory is cleared.

## Open

- `tamma_git_commit` (`orc.tool.git.commit` / `git-commit-push`) requires files to be staged with `git add` first, which writes `.git/index` and is blocked inside the sandbox (same as in workflow stage turns). Delegated `worktree` children land edits via `thread.merge_back` outside the sandbox, but standalone `worktree` and `shared` threads have no daemon-side staging route yet; deciding whether to add one is a separate product choice.
- Thread turns currently carry no `allowed_tools` or `sandbox_read_only` restriction (matching existing thread behavior and Orchestrator chat turns); deciding whether read-only thread roles should opt into `sandbox_read_only` is a separate product choice.
