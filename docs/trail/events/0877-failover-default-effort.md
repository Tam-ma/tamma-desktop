---
schema: 1
kind: pr
pr: 877
title: Resolve default turn effort when the failover model is empty
date: 2026-12-18
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

After a quota failover the selected account carried an empty model string. The
model-options lookup returned nothing for it, so the role defaults silently
vanished: no low effort for non-coding roles and no explicit effort for coding
roles. In benchmark run u41i active time was 12.63 min (757.8 s) against a
7.7 min target. Non-coding roles spent about 91 s thinking (requirements
31.1 s, brief 26.9 s, premerge 20.1 s, chat 7.5 s, diff review 5.5 s) and the
single developer turn spent 228 s, including one 106 s thinking block.

## What we learned

A silent fallback to "no options" looked like normal behaviour, so the cost
showed only in the timing. Resolve the effective model (honouring the account's
default model, config model and bridge-transport exclusions) before asking what
effort is supported. Unpinned coding roles now get medium explicitly, matching
the catalog default, because the CLI otherwise escalates on its own. Chat joins
the low list. Explicit caller pins stay strictly validated and are never
overridden.
