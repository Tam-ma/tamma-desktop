---
schema: 1
kind: pr
pr: 864
title: Avoid TMPDIR cwd TCC hangs and bound git approval probes
date: 2026-12-18
session: aad12354-27ed-49d2-94ab-340fc5655ecf
agent: claude-code
---

## What happened

In recorded UI benchmark runs (u41c) with `TMPDIR` on an external volume, both attempts stalled with 0 AI turns right after `ORC.MESSAGE.SUBMITTED`. Sampling the orphaned `git var GIT_CONFIG_SYSTEM` children showed them blocked in `main -> init_git -> strbuf_getcwd -> __open_nocancel`, with the external volume as cwd, because macOS TCC paused access to it. `git_config::warm()` ran synchronously in `ActiveTurnRegistry::register_with_ask()` and `git_output()` had no timeout, so `orc.chat` never reached provider routing, and shutdown hit "drain timeout elapsed". `git_config::config_paths()` now runs its git probes with a neutral cwd (`/` on Unix) instead of `std::env::temp_dir()`. `approvals::git_output()` and `git_preflight_output()` go through a bounded runner (10-second timeout, 8 MiB stdout cap) that kills and reaps the child, and `warm()` runs on a deduplicated background thread. 8 commits, 6 files, about 1,600 lines added.

## What we learned

A timeout around a call that can block in the kernel does not help if the caller still waits on it. Review rounds moved the work onto a helper thread behind a channel deadline, then bounded that too:
- A timed-out or failed attributes probe returns `AttrPathLookup::Failed` and asks, instead of being read as "no path configured".
- A `ProbePool` caps live and orphaned probe workers at `GIT_PROBE_MAX_WORKERS` (4). Once all four are orphaned by a persistent stall, new probes fail closed immediately without spawning.
- Capture the environment on the calling thread and hand the snapshot to the background warm-up. Otherwise `HOME` changing from A to B to A could cache one environment's config paths under another's hash.
- On Unix, run each probe in its own process group and drain stdout with non-blocking `poll(2)` on the worker. On a timeout or cancel, `killpg(SIGKILL)` the group before reaping so a wrapper whose descendants inherit stdout leaks neither a reader thread nor a process. The exit is observed with `waitid` and `WNOWAIT` (`tamma_core::process::exited_unreaped`) so the group id stays reserved until then.
- Resolve the git executable and environment as `OsString`. Converting through UTF-8 dropped non-UTF-8 `PATH` entries; fail closed if a variable needed for fallback lookup cannot be represented.
- A first attempt also moved completion verification worktrees under `workflows/verify/`, and that was reverted: `TempWorktree` stays in the temp dir for the `act_sites` test and for Windows path-length limits. `ProbePool::run_bounded` is gated to Unix and tests because Windows has no production caller and its clippy job flagged dead code. A CI flake in `recovery_round2` came from a file git removed while the test template snapshot was read; the snapshot now skips vanished files and turns off auto gc and maintenance in the template repo.
- #865 sanitizes a TCC-protected `TMPDIR` itself at daemon startup.
