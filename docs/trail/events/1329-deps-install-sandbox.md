---
schema: 1
kind: pr
pr: 1329
title: Confine dependency installs inside tamma-sandbox with per-run caches and computer-only fallback
date: 2026-12-27
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Added OS sandbox confinement (`tamma-sandbox`, `Purpose::DependencyInstall` with `outbound_internet: true`) for `Workspace::spawn_deps_install`:
- On macOS Seatbelt, allows outbound IP and `/private/var/run/mDNSResponder` DNS while blocking localhost (`127.0.0.1` / `::1`), all other Unix sockets (Docker, SSH agent, keyrings), registry token files (`.npmrc`, `.cargo/credentials.toml`, `.pypirc`, `.netrc`, `.nuget`), other projects, and writes outside the worktree copy and its per-run scratch folder (LAN is not blocked by Seatbelt).
- On Linux bwrap (`Level::Full`), shares the host network namespace for outbound internet while keeping mount namespace, Landlock, and seccomp active so tokens, other projects, Docker/SSH sockets, and outside writes remain closed (localhost and LAN are not blocked on Linux).
- Redirected package-manager caches (`NPM_CONFIG_CACHE`, `PNPM_STORE_DIR`, `YARN_CACHE_FOLDER`, `PIP_CACHE_DIR`, `UV_CACHE_DIR`, `CARGO_HOME`, `NUGET_PACKAGES`, `XDG_CACHE_HOME`) into per-run scratch directories, and ensured `kill_tree` cleans up the entire process group after install exit so background processes cannot survive.
- Refused automatic unconfined background installs when no install sandbox is available (Windows, old Linux, or failed sandbox start); both unavailable-sandbox and failed-locked-install fallbacks now require explicit computer-only approval (`computer_only: true`, `always_escalate: true`), rejecting paired phones, remote Lawh, and Orchestrator.
- Added macOS/Linux confinement tests in `crates/tamma-sandbox/tests/deps_install_confinement.rs` and workflow gate tests in `crates/tamma-workflows/tests/worktree_deps.rs`.
