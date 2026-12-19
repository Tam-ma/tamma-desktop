---
schema: 1
kind: pr
pr: 776
title: Checksum-verified direct CLI installer for Antigravity and Codex
date: 2026-12-19
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

provider.cli.install.direct installs agy and codex without a shell script. It
reads the vendor metadata, restricts download hosts, checks SHA-512 (agy) or
SHA-256 (Codex) while streaming, extracts the archive safely and swaps it in
atomically. The plan now reports direct_supported, and the desktop shows a
second button. It stays behind the same provider.cli.install dial, terms and
elevation checks, and only from the desktop session.

## What we learned

The size limits were first guesses and failed on a real Codex Windows x64
package (about 567 MiB unpacked). They were raised to 1 GiB compressed and
2 GiB unpacked, and a test now asserts headroom over the observed release sizes.
Verification protects the archive, so extraction still rejects traversal,
links, special files, Windows alternate streams and reserved device names. Windows
renames retry briefly because antivirus can hold the file. The agy scan was
also made sorted in the same fix. Merges conflicted in ACT-SITES.md repeatedly.
