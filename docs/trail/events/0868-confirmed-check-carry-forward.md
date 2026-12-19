---
schema: 1
kind: pr
pr: 868
title: Persist confirmed check commands across commits
date: 2026-12-18
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

In u41f the person confirmed `npm run lint` after `scripts/lint.mjs` was
edited. A later commit that did not touch it lost the confirmation, because it
matched only the exact commit. Tests were withheld, `acceptance` then failed
with `criteria_without_evidence: 10`, and that cascading failure launched a
wasted 96.5 s `implement #4` repair, after which the person was asked about
the same unchanged script again.

## What we learned

Carrying a confirmation forward needs proof that what the command runs is
unchanged, not just that the script file is. Review made it require the
confirmed commit to be an ancestor, fail on any symlink or submodule change,
and re-ask on any change to package.json, lockfiles, or tool and test config
or transitive imports, falling back to pinning whole trees when imports cannot
be resolved. Skip automatic repair only when verification commands themselves
await confirmation (a separate `verification_needs_confirmation` flag), not
when only a deploy command does. The tests need a git commit identity: CI has
no global one.
