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
- **TAM-122 (app preview commands — macOS confined, Linux/Windows gated):** Added `CommandRunner::confining_sandbox` and `local_servers_enabled` (reusing `ProcessRunner.confine_with`) and explicit `PreviewSandbox` / `PreviewStartError` on `start_preview_command*`. On macOS Seatbelt (`LocalServerReach::HostLoopback`) when the person's local-server setting is on, explicit `preview_command` and every auto-detected candidate run inside `CommandSandbox::check_policy(..., true)` + `CommandSandbox::check_command` with a per-preview scratch directory dropped after process-group kill, `$PORT` injection, listener ownership checks, PID registration, `long_lived::started`, and `com.apple.FSEvents` enabled for `local_server` policies so recursive `fs.watch` works. When the preview cannot run inside a browser-reachable sandbox (Linux bubblewrap `LocalServerReach::Private`, Landlock `Unsupported`, local-server setting disabled, or no sandbox — with no "clean at base" exception for previews), Tamma requires computer-only approval bound to the checkout's exact content digest (committed tree + uncommitted edits/untracked files), skips cleanly when declined or unattended (`person == false`), and always retries the sandbox first if it recovers rather than reusing a fallback approval. Early exits inside the sandbox state that sandbox limits may be why.
- **TAM-121 (unconfined project checks):** Verified all 12 local-runner check call sites (`engine.rs`, `completion.rs`, `devruns/driver.rs`) plus `brain_exec.rs`'s `verify_gate`. Renamed `authorize_windows_check` to `authorize_unconfined_check`, removed `!cfg!(windows)` so confinement alone (`is_confined()`, now defaulting to `false` on the trait) decides, kept the existing clean-at-base exception for pinned `test.run` in `brain_exec.rs` only, returned three outcomes (`Allowed`, `Declined`, `NotAsked` — reading the bookmark before checking shutdown/cancel so just-arrived approvals are kept and shutdown returns `DAEMON_STOPPING`/`STOPPING` rather than recording a decline), and made `task.respond` stop waiting as soon as another card opens or an active drive is running so Desktop approvals never hang.

## What we learned
- Without `(allow mach-lookup (global-name "com.apple.FSEvents"))`, Node `fs.watch(dir, { recursive: true })` (used by Vite, Next.js, chokidar) crashes immediately at startup with `EMFILE` inside macOS Seatbelt; enabling `com.apple.FSEvents` only under `local_server` fixes live watching while Seatbelt's `file-read*` rules still deny watching folders outside readable roots (`EPERM`).
- Seatbelt profiles are static at spawn time and cannot express "outbound only to whichever port the preview picks at runtime" (no `same-sandbox` socket rule, no port ranges, `(local ip "localhost:0")` does not compile), so confined previews share `check_policy`'s `local_servers` rule (with Tamma's registered ports denied) as a known macOS limit.
- Returning `bool` from `authorize_unconfined_check` / `allowed_computer_only` collapsed daemon shutdown (`NotAsked`) into a person's decline (`IMPLEMENT.CHECK.DECLINED` / `governance.denied`), which broke `verify_optional_checks::a_project_check_the_closing_gate_turned_away_says_tamma_is_stopping` on Windows CI and could mark interrupted runs failed instead of resumable.
- `DaemonConfig::new` disables `default_sandbox_probe()` in Rust test binaries (`is_test_binary_path`), and placing a test fixture repo inside `home.dir` (`state_root`) causes `worktree_git_read_roots` to skip `repo/.git`; placing fixture repos in `home.tools()` beside `state_root` matches real projects.
- `apps/desktop/src-tauri/Cargo.lock` is separate from root `Cargo.lock` and `golden_path.rs` includes `crates/tammad/tests/common/mod.rs` via `#[path]` (where `env!("CARGO_BIN_EXE_tammad")` is unset, so `option_env!` is required).

## Keep doing
- Gate unconfined-execution safety rules on actual confinement (`is_confined()` defaulting to `false`), never on `cfg!(windows)`.
- Preserve three-way authorization (`Allowed` / `Declined` / `NotAsked`) and read the bookmark before checking shutdown/cancel.
- Bind unconfined preview approvals to exact checkout content (tree + uncommitted files), never just command/manifest fingerprints.

## Open
- Linux sandboxed previews: bubblewrap isolates local servers in a private network (`LocalServerReach::Private`) unreachable from Tamma's host browser, so TAM-122 is delivered on macOS only; Linux needs a follow-up for netns-to-host preview forwarding.
- Unconfined check UX (clicking ~9 times per run on Windows / unsandboxed Linux): tracked as a separate follow-up after owner decision between tree-scoped vs run-scoped check approval.
