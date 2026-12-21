---
schema: 1
kind: pr
pr: 998
title: Rust caches are saved only on main, PRs read main's, and the Windows shards check their test archive
date: 2026-12-20
session: e786624e-e9a4-4183-847f-ed2299699a14
agent: claude-code
---

## What happened
Every PR saved its own Rust caches, which only that PR can read. They filled the repository's
10 GB cache limit and pushed main's caches out, so PRs mostly started cold. Now every saving
`Swatinem/rust-cache` step has `save-if: github.ref == 'refs/heads/main'`, and jobs that build the
same crates read another job's cache with `shared-key` and `save-if: false`. The release
workflow's cache steps went: tag runs can't read each other's caches, so they only used space.

Follow-up to #979: a Windows shard's test archive download ended short with no error and failed
to unpack (run 50674711791, shard 3/6). The build job now passes the archive's sha256 to the
shards; a shard checks its copy and downloads a missing or different one once more into
`retry/`. A second bad copy fails the shard with a clear message.

## What we learned
- `upload-artifact`'s digest is of the zip, not of the file inside, so the build job has to hash
  the archive itself.
- A cache's version includes its path list, so a reader with a different `workspaces` list misses
  even with the same key.
- A tag can read only its own caches and the default branch's, so a release saving on every tag
  fills the cache with copies nothing reads.
- On Windows, the retry is safer in a new folder and used where it lies: deleting or replacing
  the first copy can fail while a virus scanner holds it open.

## Keep doing
Prove a retry path by breaking the input on purpose in CI (a missing file and a short file), then
remove that step before merge.
