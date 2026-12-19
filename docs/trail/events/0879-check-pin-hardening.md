---
schema: 1
kind: pr
pr: 879
title: Harden check carry-forward pins and the confirmation-only signal
date: 2026-12-18
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

Follow-up to #868. A confirmed check is carried forward across edits unless a
changed file could affect it. This change pins test setup, mocks, fixtures,
snapshots, env and ignore files, treats runtime file reads and subprocess
spawns or dynamic eval in a check script as unresolved (pinning scripts, tests,
tools, bin, checks and config trees), and rejects commits that add case-only
colliding paths against pinned files. Not-done bookmarks now persist
verification_needs_confirmation, and the send-back and failed-before checks in
done_gates read it, falling back to the older field only for legacy bookmarks.

## What we learned

A deploy-only confirmation next to an independent failure must never be
treated as a verification-confirmation-only card, so the signal has to be
about verification specifically, not about any command. Case-only collisions
matter because macOS and Windows filesystems are case-insensitive, so two
paths that differ only by case can alias the same pinned file. The
over-pinning this introduced was cleaned up in #881.
