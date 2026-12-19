---
schema: 1
kind: pr
pr: 865
title: Sanitize macOS TCC-protected TMPDIR and defer report tempdirs
date: 2026-12-18
session: aad12354-27ed-49d2-94ab-340fc5655ecf
agent: claude-code
---

## What happened

Benchmark run u41d stalled for 21 minutes when it entered the devrun `tdd` stage. With `TMPDIR` inside a macOS TCC-protected location (an external volume under `/Volumes`, `/Network`, or a user's Desktop, Documents, Downloads or `Library/CloudStorage` folder), macOS attributes `tammad`'s filesystem calls to the app bundle, and without the grant the first `tempfile::tempdir()` blocks inside `sandboxd` (`tcc_send_request_authorization`, `kTCCServiceSystemPolicyRemovableVolumes`). On entering `tdd`, `runner_report::run_with_report` created a `tamma-report-*` tempdir before checking whether the plan needed one. For `npm run test` wrapping `node --test`, `plan(...)` returns `None`, so the call was never needed, and it froze the driver thread with 0 baseline test runs and 0 developer turns. The fix has two parts: `run_with_report` creates the tempdir only for `Source::File` or `Source::TrxDir` plans, and the daemon, `tamma-cli`'s `daemon_run` and Desktop's `spawn_tammad_bin` replace a protected `TMPDIR` at startup, while single-threaded, with Darwin's per-user temp dir from `confstr(_CS_DARWIN_USER_TEMP_DIR)` (falling back to `/tmp`). Other paths that call `tempfile::tempdir()` or `temp_dir()` (`GuardedRead::new`, `TempWorktree::create`, `private_index`, `shell_git_guard`, device platforms, SQLite and subprocesses) hit the same freeze, which is why the whole environment is sanitized and not only the report code. 5 commits, 10 files, about 940 lines added.

## What we learned

- The classifier, `is_macos_tcc_protected_tmpdir` in `tamma-core::paths`, is purely lexical and never calls `stat` or `canonicalize` on the suspect path, since touching it is what hangs. It strips the `/System/Volumes/Data` APFS firm-link prefix from both the temp dir and the home dir before comparing.
- `TAMMA_KEEP_TMPDIR=1` opts out for a user who has granted TCC access and wants to keep an external `TMPDIR`.
- A launch from Finder or the Dock has no terminal, so the Desktop forwards the closed replacement source (`darwin_user_temp_dir` or `system_tmp`) to `tammad` in `TAMMA_TMPDIR_REPLACED_BY_DESKTOP`. The daemon validates it against that set and strips it at startup, so the path-free notice reaches `tammad.jsonl`. Logs name the source and the opt-out variable and contain no personal paths.
- Test literals with a home-directory prefix fail the No-Secret and No-Instance guard, so tests use synthetic `/home/*` paths. The integration test bounds its readiness `read_line()` and `tammad stop` with timeouts and uses a RAII child guard with a bounded `try_wait()` kill, not a blocking `wait()` after `kill()`.
- #864 fixes a related stall from the same cause: git probes run with the temp dir as cwd.
