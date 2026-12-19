---
schema: 1
kind: pr
pr: 890
title: Handle Make variable overrides and skip library-only src prerequisites
date: 2026-12-19
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

Two minor findings from the #889 review. Make command-line VAR=val and
target-specific assignments (check: DIR = web, with export, override and
private modifiers) now take precedence over file-wide values, and
inherit down prerequisite chains. A built checker no longer pins ordinary
src files reached only through library or object targets.

## What we learned

The second review round caught two things the first push got wrong.
Precedence is CLI, then target-specific, then file-wide, and an override
or dynamic assignment must make the value unknown (None) instead of
leaving a stale one to substitute. Skipping src files behind non-test
objects was too broad: a checker built from build/libcheck.a and
build/rules.o still needs src/rules.c, so targets named check, test or
lint are exempt. Accepted trade-off: a checker built from plain .o files
no longer pins its own src files, only .c files listed on the binary.
