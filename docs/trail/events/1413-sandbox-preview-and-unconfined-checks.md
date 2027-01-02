---
schema: 1
kind: pr
pr: 1413
title: Confine app preview commands in the OS sandbox and gate unconfined checks on every OS (TAM-121, TAM-122)
date: 2027-01-01
session: 905a2320-ec98-4f63-8100-62a8d20df70b
agent: antigravity
---

## What happened
Closed two gaps where agent-edited project code ran outside the OS sandbox without asking:
- **TAM-122 (app preview commands):** Added `CommandRunner::confining_sandbox` (reusing `ProcessRunner.confine_with`) and `PreviewSandbox` / `PreviewStartError` on `start_preview_command*`. On hosts with browser-reachable local-server sandboxing (macOS Seatbelt, `LocalServerReach::HostLoopback`), both explicit `preview_command` and every auto-detected candidate now run inside `CommandSandbox::check_policy(..., true)` + `CommandSandbox::check_command` with a per-preview private scratch directory cleaned up after process-group kill, keeping `$PORT` injection, listener ownership verification, PID registration, and `long_lived::started`. When the sandbox cannot reach Tamma's host browser (`LocalServerReach::Private` on Linux bwrap, or `LocalServerReach::Unsupported` on Landlock), or when no sandbox exists and the checkout is not verified clean at the base commit via `capture_clean_ignored_baseline_by_content_until`, Tamma requires computer-only approval (`ALWAYS_HUMAN`, `computer_only = true`) or skips/falls back to static HTML; runtime sandbox start failures never fall back unprotected silently.
- **TAM-121 (unconfined project checks):** Verified all 12 local-runner check call sites (`engine.rs`, `completion.rs`, `devruns/driver.rs`) plus `brain_exec.rs`'s `verify_gate`. Renamed `authorize_windows_check` to `authorize_unconfined_check`, removed `!cfg!(windows)` so confinement alone (`self.cfg.ports.runner.is_confined()`) decides, updated card text to be OS-agnostic, and made `authorize_cloud_action_inner` exit its wait loop promptly on daemon shutdown or workflow cancellation.

## What we learned
- `DaemonConfig::new` disables `default_sandbox_probe()` inside Rust test binaries (`is_test_binary_path`), so `tammad` e2e tests run unconfined unless `.with_sandbox_probe(Some(CARGO_BIN_EXE_tammad))` is set. When enabling the real OS sandbox in `tammad` fixtures (`brain_catalog`, `feature_e2e`, `workflows`), placing the fixture repo inside `home.dir` (`state_root`) causes `worktree_git_read_roots` to skip `repo/.git` (because `!p.starts_with(state_root)`), breaking `git diff --check` inside Seatbelt; placing fixture repos in `home.tools()` beside `state_root` matches real projects.
- `apps/desktop/src-tauri/tests/golden_path.rs` includes `crates/tammad/tests/common/mod.rs` via `#[path]`, where `env!("CARGO_BIN_EXE_tammad")` does not exist; using `option_env!("CARGO_BIN_EXE_tammad")` keeps `tamma-desktop` compiling while still enabling the probe in `tammad` tests. Also `apps/desktop/src-tauri/Cargo.lock` is separate from the root `Cargo.lock` and must be updated whenever a workspace crate adds a dependency.
- Calling `task.respond` synchronously (without `"wait": false`) from a single test client while an unconfined check opens a `computer_only` card inside `Workflows::drive` deadlocks the client; and `authorize_cloud_action_inner` must check `self.unless_shutting_down()` and `self.is_workflow_cancelled()` so teardown does not park forever.
- On Linux bubblewrap (`LocalServerReach::Private`), a sandboxed server binds inside an isolated network namespace unreachable from Tamma's host browser without a netns TCP forwarder; detecting `LocalServerReach::Private` / `Unsupported` before spawn avoids 15 s timeouts and ensures clear computer-only gating or skipping.

## Keep doing
- Gate unconfined-execution safety rules on actual confinement (`is_confined()` / `confining_sandbox()`), never on `cfg!(windows)`.
- Keep `PreviewSandbox` explicit in public preview-launch APIs so future callers cannot accidentally spawn unconfined preview commands.
- Always run `cargo check --locked --test golden_path` in `apps/desktop/src-tauri` whenever `Cargo.toml` or `crates/tammad/tests/common/mod.rs` changes.

## Open
- Linux bubblewrap browser-to-private-network forwarding for sandboxed previews (currently fails closed with a clear computer-only prompt or skip on `LocalServerReach::Private`).
