---
schema: 1
kind: pr
pr: 772
title: Convert large pasted chat text into file attachments
date: 2026-12-19
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

Pastes of 1,500 characters or 15 lines or more in the composer now stage as
pasted-N.txt chips (8 files, 256 KB each, 512 KB combined) instead of filling
the textarea. orc.chat accepts validated attachments, writes them under the
state root per project, emits metadata without host paths, and appends a file
manifest to the Orchestrator prompt.

## What we learned

Saving the files is not enough: the Orchestrator's approval policy rejected the
folder as a read root. The managed read-root rule in tamma-decide had to accept
a second strict shape (the per-project attachments folder) next to the run
evidence folder, with tests for dot-dot paths and symlink aliases. Files are
written with owner-only permissions and removed again if sending fails, and the
history note is kept for replayed conversations. A conflict in ACT-SITES.md after
a merge was resolved by regenerating the table, not by hand editing. CI also
reported clippy lints that a local fmt run had not.
