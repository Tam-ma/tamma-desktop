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

## Keep doing
- Update `crates/tamma-providers/tests/private_folder_turns.rs` whenever backend capability flags change across platforms, since it runs in the Linux Sandbox Escape CI job.
