---
schema: 1
kind: pr
pr: 748
title: Test-writing prompts ask for static test titles
date: 2026-12-20
session: adopt-748
agent: claude-code
---

## What happened
In run i43c the agent declared tests in a `for (const kind of ['node', 'worker'])` loop with
template titles. `trusted::declared_tests` could not name them, red was refused
(`unnamed`, `undeclaredCount: 10`), all 11 implementation files were wiped and the run fell
back to staged red → green → refactor → verify (+450 s). #748 asked for static string
literal titles in the SESSION and RED goals and in `IMPLEMENT_TDD_PROMPT`, and also
changed logging, `apply_patch`, UI-label and receipt-brevity guidance and shortened the
INCORPORATE and WRITE requirement prompts.

Adopted after its session ended and trimmed to the title rule. Since #508, main's
`declared_tests` accepts a `${…}` title with one fixed piece of at least 8 letters or
digits (`MIN_TEMPLATE_FIXED`), so i43c's `ac1_… ${kind}` titles would now be named. A
title with less fixed text (`${kind}: ok`, `case ${n}`), a variable or computed title, or
no title is still unnamed and still refuses red, and no prompt on main said so. The rule
now gives that reason, in the same words in all three prompts, pinned by one test. The
other changes were dropped: they were unrelated to the failure and untested.

## What we learned
- A prompt rule that works around a parser limit should name the limit: once the parser
  improved (#508), the rule's original example no longer failed, but the class did.
