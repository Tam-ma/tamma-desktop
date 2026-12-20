---
schema: 1
kind: pr
pr: 875
title: Keep the head of the review diff and make the reviewer trace UI flows
date: 2026-12-18
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

In benchmark run u41h the reviewer approved a UI change after reading only
regex checks in a page test. The inline diff builder kept the tail of the text
when it cut to the 48 KB budget, so the stat header and the changed
frontend and app source files were dropped in favour of trailing test files.
The budget is now 96 KB, the head is kept, and sections are ordered UI files,
then production source, then tests and docs, with omitted files named.

## What we learned

Two review rounds on the packing itself found that ordering alone is not
enough. Generated files (lockfiles, minified bundles, dist, vendor, binaries)
must only get the space left after every UI, source and test file, whole or
cut, otherwise a lockfile that fits can shrink a UI file. A file that does not
fit is skipped so smaller ones still get in, and a cut file carries a visible
marker and is named as partly shown. File paths must come from the diff
headers with git's quoting undone, slicing by bytes so an odd path can never
panic, and the diff command must pin the quoting and a/ b/ prefix settings so
a user's git config cannot change the format the parser reads. A static
string or regex test over HTML or JS proves nothing about an interactive
flow; the prompt now says so.
