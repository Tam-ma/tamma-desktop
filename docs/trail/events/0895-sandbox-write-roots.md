---
schema: 1
kind: pr
pr: 895
title: Limit sandboxed writes to TAMMA_SANDBOX_WRITE_ROOTS
date: 2026-12-19
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

The test platform already runs inside a sandbox, and macOS refuses
sandbox-exec inside sandbox-exec, so the limit must come from Tamma's own
profile. TAMMA_SANDBOX_WRITE_ROOTS (absolute, existing folders) is parsed
in tamma_core, checked at run start and before every turn, and enforced
by the Seatbelt profile for Claude shell commands and by writable_roots
for Codex. Antigravity has no such setting, so it runs unlimited.

## What we learned

A set variable must never mean no limit: empty, relative, missing,
/, home and state-root values are refused by name, and Linux and Windows
refuse the policy rather than drop it. The golden profile was captured
before the change so unset stays byte-identical. Codex ignores the key in
a permission profile, and a bare thread runs read-only, so roots force
workspace-write. Claude's Edit and Write tools bypass the shell prefix.
On Windows, std canonicalize returns the \\?\ form, so tests use Tamma's
own.

## Open

Edit and Write approvals do not know the roots yet.
