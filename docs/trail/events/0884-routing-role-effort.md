---
schema: 1
kind: pr
pr: 884
title: Normalize routing role names before picking default effort
date: 2026-12-18
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

Default turn effort matched literal work-role names, but workflow coding turns
pass routing roles (implementer, debugger, repairer, devops, ux-designer,
tech-writer, security, triager). Those missed every arm and returned no options,
so the unpinned implementer turn ran without medium effort and spent about
104 s in one thinking block and 48k output tokens in run u41j. The role is now
normalised through the shared work-role mapping first, and the tests cover
every routing role.

## What we learned

This is the second effort-default bug in a row (see #877): a lookup that falls
through to nothing fails silently, so test the names callers really send, not
the names the matcher already knows. Review caught a side effect of the mapping:
security maps to the reviewer work role and would have dropped to low effort,
yet shallow reasoning costs most there, so it keeps medium.
