---
schema: 1
kind: pr
pr: 863
title: Use Darwin libproc for macOS agent ancestry checks
date: 2026-12-18
session: aad12354-27ed-49d2-94ab-340fc5655ecf
agent: claude-code
---

## What happened

When `tammad` runs inside a macOS Seatbelt sandbox (`sandbox-exec`, as in the benchmark kit's `daemonSandbox`), registering an account starts a background catalog-refresh probe that tracks a live child PID. Later governance calls ran `is_agent_descendant`, which spawned `/bin/ps -A -o pid= -o ppid=`. Seatbelt denies `execve` of setuid `/bin/ps` with `EPERM`, so the ancestry check failed closed and refused legitimate non-agent callers with `GOVERNANCE.AGENT_FORBIDDEN` while any tracked probe was alive. The check now reads parent PIDs straight from the kernel with `libc::proc_pidinfo` in a new audited `ipc/macos_peer.rs`, and the same fail-closed `walk_ppid_chain` logic as Linux applies. 2 commits, 5 files, 288 lines added.

## What we learned

- Use `PROC_PIDT_SHORTBSDINFO` (`proc_bsdshortinfo`) and check `pbsi_pid == pid`, not `PROC_PIDTBSDINFO`: the short form allows reading another user's parent PID, such as `launchd` (PID 1), inside Seatbelt.
- Any unreadable peer or intermediate ancestor, cycle, or depth-cap exhaustion is `ChainAncestry::Indeterminate` and denies access. Only a chain that is read to its root and found clean is allowed, and the Linux path is unchanged.
- The Seatbelt test asserts that `/bin/ps` fails with `PermissionDenied` inside the sandbox, then checks both a non-ancestor and a tracked ancestor. It requires an explicit `TAMMA_SEATBELT_ANCESTRY_OK` stdout marker, so an `--exact` filter that matches nothing cannot pass silently. The new tests were added to the `sandbox-macos` job in `.github/workflows/ci-and-security.yml`.
