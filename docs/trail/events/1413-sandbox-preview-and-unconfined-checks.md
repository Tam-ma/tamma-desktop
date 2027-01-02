---
schema: 1
kind: pr
pr: 1413
title: Confine app preview commands in the OS sandbox (macOS) and gate unconfined checks on every OS (TAM-121, TAM-122)
date: 2027-01-01
session: 905a2320-ec98-4f63-8100-62a8d20df70b
agent: antigravity
---

## What happened
Closed two gaps where agent-edited project code ran outside the OS sandbox without asking:
- **TAM-122 (app preview commands — macOS confined, Linux/Windows gated):** Added `CommandRunner::confining_sandbox` and `local_servers_enabled` (reusing `ProcessRunner.confine_with`) and explicit `PreviewSandbox` / `PreviewStartError` on `start_preview_command*`. On macOS Seatbelt (`LocalServerReach::HostLoopback`) when the person's local-server setting is on, explicit `preview_command` and every auto-detected candidate run inside `CommandSandbox::preview_policy(..., true)` + `CommandSandbox::check_command` with a per-preview scratch directory dropped after process-group kill, `$PORT` injection, listener ownership checks, PID registration, `long_lived::started`, and `com.apple.FSEvents` enabled strictly for previews (`Network::file_watch`, never for ordinary shell commands or checks). When the preview cannot run inside a browser-reachable sandbox (Linux bubblewrap `LocalServerReach::Private`, Landlock `Unsupported`, local-server setting disabled, no sandbox, or a runtime sandbox failure — with no "clean at base" exception for previews), each individual launch checks for a missing project folder first, then asks a one-time wait-in-place computer-only approval (`authorize_cloud_action_computer_only_answer`) right before spawning: one card covers one launch and is never reused (not after editing `vite.config.js` and not for a second auto-detected candidate), skips cleanly when declined or unattended (`person == false`), and always tries the sandbox first when available. Early exits inside the sandbox state that sandbox limits may be why. Updated Settings "Local servers" copy in English and Arabic.
- **TAM-121 (unconfined project checks):** Verified all 12 local-runner check call sites (`engine.rs`, `completion.rs`, `devruns/driver.rs`) plus `brain_exec.rs`'s `verify_gate`. Renamed `authorize_windows_check` to `authorize_unconfined_check`, removed `!cfg!(windows)` so confinement alone (`is_confined()`, now defaulting to `false` on the trait) decides, kept the existing clean-at-base exception for pinned `test.run` in `brain_exec.rs` only, returned three outcomes (`Allowed`, `Declined`, `NotAsked` — reading the bookmark before checking shutdown/cancel so just-arrived approvals are kept, accepting a `waiting` parent workflow whose child devrun is `active`, and propagating `Stopping` / `Cancelled` cleanly through `BaseProofError` / `FloorOutcome::Interrupted` / `DEVRUN_CANCELLED` / `DAEMON_STOPPING` / `STOPPING` instead of recording a failed receipt or decline). Restart recovery (`Workflows::recover`) retires pending wait-in-place (`inline_wait`) cards so leftover cards never block completion and resumed runs ask fresh. Desktop's `task_respond` op (`daemon_ops.rs`) now defaults `wait` to `false` so answering one card returns immediately while the daemon drives to the next card.

## What we learned
- Without `(allow mach-lookup (global-name "com.apple.FSEvents"))`, Node `fs.watch(dir, { recursive: true })` (used by Vite, Next.js, chokidar) crashes immediately at startup with `EMFILE` inside macOS Seatbelt. A live macOS CoreServices `FSEventStreamCreate` test under Seatbelt confirmed `fseventsd` enforces Seatbelt's `file-read*` rules: watching an allowed run folder delivered the event (`TOTAL_EVENTS=1`), while watching an outside secret folder, parent temp folder, and `/` delivered zero events (`TOTAL_EVENTS=0`, no outside file names leaked). Even so, `com.apple.FSEvents` is scoped strictly to `preview_policy` (`file_watch`), not ordinary `local_servers` policies.
- Using one-time wait-in-place computer-only approval for unconfined preview launches is far simpler and safer than revision-keyed checkout content hashing: one card covers exactly one launch, never covers a second auto-detected candidate, and never leaves a reusable approval across edits.
- A coding/debug child devrun asks through its parent workflow while the parent is in `status = 'waiting'` (waiting for the active child in `dev_runs`), so checking only `current.status == "running"` in `authorize_cloud_action_inner` wrongly returned `NotAsked` for child checks.
- Retiring interrupted inline wait-in-place cards on restart must filter specifically on `subject.inline_wait == true` (not all `computer_only` cards), because `deps.rs` uses persisted `computer_only` bookmark-waiting cards that intentionally survive restart.
- Seatbelt profiles are static at spawn time and cannot express "outbound only to whichever port the preview picks at runtime", so confined previews share `check_policy`'s `local_servers` rule (with Tamma's registered ports denied) as a known macOS limit.
- `DaemonConfig::new` disables `default_sandbox_probe()` in Rust test binaries (`is_test_binary_path`), and placing a test fixture repo inside `home.dir` (`state_root`) causes `worktree_git_read_roots` to skip `repo/.git`; placing fixture repos in `home.tools()` beside `state_root` matches real projects.
- `apps/desktop/src-tauri/Cargo.lock` is separate from root `Cargo.lock` and `golden_path.rs` includes `crates/tammad/tests/common/mod.rs` via `#[path]` (where `env!("CARGO_BIN_EXE_tammad")` is unset, so `option_env!` is required).

## Keep doing
- Gate unconfined-execution safety rules on actual confinement (`is_confined()` defaulting to `false`), never on `cfg!(windows)`.
- Preserve three-way authorization (`Allowed` / `Declined` / `NotAsked`) and propagate stopping/cancelled distinctly all the way through floor proofs and receipts.
- Use one-time wait-in-place computer-only cards for unconfined launches rather than caching approvals across edits or candidates.

## Open
- Linux sandboxed previews: bubblewrap isolates local servers in a private network (`LocalServerReach::Private`) unreachable from Tamma's host browser, so TAM-122 is delivered on macOS only; Linux needs a follow-up for netns-to-host preview forwarding.
- Unconfined check UX (clicking ~9 times per run on Windows / unsandboxed Linux): tracked as a separate follow-up after owner decision between tree-scoped vs run-scoped check approval.
