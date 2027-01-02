---
schema: 1
kind: pr
pr: 1411
title: Sandbox worktree, shared, and orch thread turns and add daemon-side commit staging
date: 2027-01-01
session: 29b06e35-0097-4f7e-9d2a-40df4d9c2891
agent: antigravity
---

## What happened

Thread turns in `worktree`, `shared`, and `orch` modes passed `cwd` to `ProviderHub` without a scratch folder, so `sandbox_candidate` stayed `None` and Claude Code shell commands ran unconfined. Fixes #1126 (TAM-172).

- Added `scratch_dir: Option<PathBuf>` to `tamma_threads::TurnRequest` (matching PR #1108's field name and shape) and `require_command_sandbox` on `TurnSpec`, forwarding both through `HubProviders::turn`. Thread turns fail closed if their scratch folder is missing and cannot be recreated under `state_root` or if sandbox verification fails.
- Prepared `0700` private scratch folders per thread: `Workspace::scratch_dir(worktree_id)` for `worktree` threads (with per-thread subfolders under `threads/<thread_id>` for `shared` children of a managed worktree), `OrcWorkdir::scratch_dir` for `orch` threads, and `<threads_root>/temp/<thread_id>` for `shared` threads in the project folder.
- Delayed temp-folder and managed-worktree removal until active turns release them (via `CancelTurnGuard` + `run_owned_unless` with cancel/generation checks), cleaned up temp folders after `process_wakes` / `settle_drained`, kept folders on DB lookup errors during recovery, and scanned managed worktrees' per-thread subfolders during recovery.
- Extended `tamma_git_commit` (`orc.tool.git.commit` / `git-commit-push`) with optional `paths` so sandboxed agents can commit changes while `.git` stays write-denied. The daemon validates checkout-only paths (no `..`, symlink escapes, `.git`, nested repos, multi-hard-link files, or paths outside a sparse-checkout cone), refuses repo-only filter drivers while preserving global filters (e.g. Git LFS), stages into a private `0700` temp index seeded from the real index, runs secret checks/hooks/approvals on the temp index, verifies exact tree/content parity after hooks, commits via `git commit-tree` + CAS `git update-ref`, and syncs only the committed paths into the real index under one `index.lock` without disturbing anything the person staged.
- Hardened every sandboxed Claude turn (flows and threads) so repository settings in the checkout cannot alter sandbox setup: `--settings` pins wrapper/temp/PATH and clears hijack vars, checkouts with untrusted `.claude/settings*.json` (env or command helpers; `hooks` and `statusLine` alone do not trigger it because `disableAllHooks: true` blocks hooks and `-p` mode does not run `statusLine`) fall back to `--setting-sources=user`, supply safe `CLAUDE.md`/rules text, and post a plain-English once-per-thread notice; `gate_confirmed_with_sandbox` refuses tampered settings before dispatch; the sandbox launcher and `tamma mcp` bypass run with strict env allowlists; and Seatbelt/Linux bwrap deny writes/creations/renames to `.claude`, `.mcp.json`, and `.tamma` in the checkout and active write roots.
- Added shared-lock/exclusive-cleanup management for Linux bwrap empty mount points (`crates/tamma-sandbox/src/mounts.rs`) wired into `Sandbox::prepare` / `VerifiedChild` so every Linux bwrap caller keeps missing `.git`, `.claude`, `.mcp.json`, and `.tamma` blocked during execution and cleans up empty folders after `bwrap` exits (with `SIGTERM` waiting in `run_confined`, unblocked signal mask restored in `probe::start`, and startup cleanup limited to verified lock files in `sandbox-mounts`). On Linux, symlinks at `.claude`, `.mcp.json`, or `.tamma` are allowed inside read-only folders (with any writable target denied) and refused inside writable folders with `Unavailable::ProtectedSymlink` naming the link.
- Preserved exact index mtimes on temp-index copies (`copy_index_preserving_mtime`), built path-parity checks from only the named tree entries (`ls-tree -r -z` -> `update-index -z --index-info` -> `update-index -q --refresh` + chunked `diff-files`/`ls-files`), reported unknown post-commit working-tree status explicitly, and fixed `git sparse-checkout check-rules -z` (dropping invalid `--stdin`).
- Made `approval_journal_r3::f13` progress-driven across restarts instead of using a fixed 10-restart cap.
- Extended `ClaudeDriver`'s `tamma` MCP bypass check to allow `--tools read_only` alongside `--tools agent` for sandboxed turns with agent messaging disabled.
- Added macOS Seatbelt and unit/integration tests across `tamma-sandbox`, `tamma-git`, `tamma-mcp`, `tamma-providers`, `tamma-threads`, `tamma-workflows`, and `tammad/tests/thread_turn_sandbox.rs`, and added `thread_turn_sandbox` to the macOS sandbox CI job.

## What we learned

- `tamma_workflows::orc::workdir::acquire` already creates a per-turn `0700` `PrivateDirGuard` inside `Workspace::scratch_dir(&rec.worktree_id)`, which `tamma-threads` had previously ignored.
- On macOS Seatbelt, `(remote tcp "localhost:*")` matches local host interface IPs as well as `127.0.0.1` when `local_servers` is enabled; turning `local_servers` off blocks both while they remain reachable outside Seatbelt.
- `thread.get` recursively redacts any JSON key whose name contains `token`, including test summary fields returned through `thread.summary`.
- Building commits from a private temp index and updating only the committed paths in the real index under one `index.lock` eliminates both crash-time orphaned staging and clobbering concurrent user staging.
- Claude Code `--setting-sources=user` stops loading project `CLAUDE.md` and `.claude/skills/` along with `.claude/settings.json`; confirmed live on Claude Code 2.1.358 that `disableAllHooks: true` + pinned `--settings` `env` stops hooks and `statusLine` while keeping project skills loaded, so only env/helper keys need `--setting-sources=user`.
- `git diff-files` and `git ls-files` do not accept `--pathspec-from-file`, and `git sparse-checkout check-rules` does not accept `--stdin` (it reads stdin unconditionally); `read-tree` + `update-index --refresh` on the full tree re-reads every tracked file, whereas `ls-tree -r -z` into `update-index -z --index-info` scopes refresh to only the named paths.
- On Linux, `std::fs::copy` does not preserve `.git/index` mtime, which can hide same-size same-second edits unless the mtime is explicitly copied; and Linux `mount(2)` always follows symlinks at the mount point (`LOOKUP_FOLLOW`), so `bwrap` cannot protect a symlink inside a writable directory from `unlink`/`rename`.

## Keep doing

- Keep `shared` threads' per-thread temp folders under `<threads_root>/temp/<thread_id>`, separate from `<threads_root>/scratch/<thread_id>`.
- Always verify `cargo metadata --no-deps` before running `cargo clean`, and run targeted crate builds with `CARGO_INCREMENTAL=0` when disk space is tight.
- Panic only with method name and `e.stable_code()` in test helpers so CodeQL does not flag secret-blocked error messages as cleartext logging.

## Open

- Other coding drivers (Codex, etc.), Claude `agent_sdk`, and Windows still lack command sandboxing; failover from Claude to an unsandboxed driver drops confinement.
- `scratch`-mode threads are handled separately in PR #1108.
- Read-only thread roles do not yet opt into `sandbox_read_only`; deciding whether they should is a separate product choice.
- Remaining Git mutations unavailable inside the sandbox without a dedicated Tamma tool (branch/checkout/switch, stash, restore/reset, merge/rebase/cherry-pick, tag, push outside `tamma_git_commit`) are documented in PR #1411.
