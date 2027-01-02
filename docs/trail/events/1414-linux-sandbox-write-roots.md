---
schema: 1
kind: pr
pr: 1414
title: Support TAMMA_SANDBOX_WRITE_ROOTS on the Linux bwrap sandbox backend (TAM-144)
date: 2027-01-01
session: 17a87d10-4ac1-4ed0-b823-e9c2d29e9795
agent: antigravity
---

## What happened
Implemented `Backend::write_roots` on Linux `Level::Full` (`LinuxBwrap::full()`) in `crates/tamma-sandbox/src/linux/mod.rs` while keeping `Level::Reduced` (Landlock-only) refusing write-roots policies with `Unavailable::PolicyNotExpressible`. Added Linux Sandbox Escape tests in `crates/tamma-sandbox/tests/linux.rs`, updated `crates/tamma-providers/tests/private_folder_turns.rs` (`with_write_roots_the_turn_is_confined_or_refused`) so Linux bwrap expects write-root confinement, and updated `docs/architecture/SANDBOX-LINUX.md`.

## What we learned
- When `run_root` is mounted read-only (disjoint write roots or `read_only_run_root`), skipping `--tmpfs <run_root>/.git` for any missing `deny_write` path not inside a writable bind avoids both `EROFS` mount-point creation errors and stray `.git` directories inside `private_folder_turns`'s turn folder (where `scratch` sits at `<run_root>/tmp` and `cwd_entries` must stay `[("tmp", true)]`).
- Mounting `--ro-bind run_root` before sorted `--bind` writable dirs lets both a writable subdirectory inside `run_root` and `scratch` inside `run_root` layer cleanly on top of the read-only run folder, while mounting `deny_write` last keeps `.git` read-only even when a write root equals or contains `run_root`.
- GNU `mv` falls back to copy-then-unlink on `EXDEV` across separate bind mounts; for rename-from-read-only-run escape tests, assert that `mv` exits non-zero and the source in `run_root` remains intact rather than asserting the destination file inside the writable root was never created.
- On macOS with Homebrew `cargo`/`rustc` earlier on `PATH` than rustup, cross-checking `x86_64-unknown-linux-gnu` requires putting `$(dirname "$(rustup which rustc)")` ahead of `/opt/homebrew/bin` on `PATH` so `rustc` and `clippy-driver` find the installed Linux `core` sysroot.
- When a write root strictly contains `run_root`, `scratch`, or a worktree's shared `.git` (`commondir`), denying writes to `.git` alone is not enough on either OS: a command can rename the run folder (or an intermediate ancestor) to move `.git` out from under the deny rule. Confirmed empirically on macOS Seatbelt (`mv repo repo.old` succeeded before the fix). Pinning every intermediate directory strictly below the outermost writable root down to `run_root`, `scratch`, and each `deny_write` parent (`--bind p p` mount points on Linux, `(deny file-write* (literal p))` on macOS) blocks renaming/removing/swapping while preserving normal writes inside.
- Merging nested write roots after validating each entry, checking `resolves_to_self` at launch (`Sandbox::prepare`, `bwrap_args`, and `run_confined`), refusing Linux shared socket directories (`/tmp`, `/run`, `/dev/shm`, `/var/run`, `$XDG_RUNTIME_DIR`) themselves as write roots, refusing write roots holding the probe (`Unavailable::ProbeInWriteRoot` / `WriteRootsError::ContainsProbe`) or under `.env*`, keeping the probe read-only with pinned parents when the run folder itself holds a dev build of `tammad`, hardening `.git`/`commondir` reads with `O_NONBLOCK|O_NOFOLLOW` + regular-file check + 4 KiB+1 cap, and skipping unmounted `deny_write` entries under `read_only_run_root` close the remaining overlap/symlink/socket/DoS gaps.

## Keep doing
- Update `crates/tamma-providers/tests/private_folder_turns.rs` whenever backend capability flags change across platforms, since it runs in the Linux Sandbox Escape CI job.
- Test renaming the run folder and its intermediate ancestors whenever a writable root can contain a protected path.
