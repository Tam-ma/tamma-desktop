---
schema: 1
kind: pr
pr: 883
title: Point zsh temp files at the sandbox scratch folder
date: 2026-12-18
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

On macOS the sandbox runs commands through zsh -c. zsh ignores TMPDIR for
here-documents and =(...) substitution and writes under /tmp/zsh, which
Seatbelt denies, so developer commands failed with a temp-file permission
error. In run u41j that cost about 38 s of generation and retries. The sandbox
default environment now sets TMPPREFIX to a zsh path inside the scratch folder.

## What we learned

TMPDIR, TMP and TEMP are not enough for zsh; its own TMPPREFIX variable decides
this. A unit assertion on the environment is not enough either: a live Seatbelt
test that runs a here-document inside the sandbox is what proves it works.
