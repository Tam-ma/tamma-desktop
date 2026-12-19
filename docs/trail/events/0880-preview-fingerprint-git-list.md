---
schema: 1
kind: pr
pr: 880
title: Bind preview fingerprints from the git file list, fail closed on caps
date: 2026-12-19
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

Follow-up to #866 (preview server auto-start). The first version expanded
nested workspace globs with a depth cap of 6, raised caps to 512 packages and
2048 script steps, replaced a backtracking glob matcher with an iterative
O(pattern x text) one, bounded config reads to 4 MiB regular files so a FIFO or
a /dev/zero symlink cannot hang or exhaust memory, and bound per-package turbo
and Nx configs. Five review rounds then reshaped the approach.

## What we learned

Walking the tree and pruning by directory name (src, dist, test) was the wrong
first answer: each prune created a new gap, and each cap a new way to silently
truncate. A later round switched to git's own file list (tracked plus untracked,
excluding ignored), with a non-git fallback skipping only node_modules and dot
folders. Later rounds added the cases that list misses: nested repos and
submodules, a project root ignored by an enclosing repo, a root package.json
omitted by a parent ignore rule, and declared workspaces that are gitignored.
Rules that held up: cache the manifest list once per run, share one 10 s
fail-closed deadline across git and non-git paths, and fail closed (skip and ask
for an explicit preview command) whenever a selector or cap cannot be resolved.
In pnpm, -w means workspace root, not a value-taking flag as in npm, and
graph operators must be stripped before braces in a filter.
