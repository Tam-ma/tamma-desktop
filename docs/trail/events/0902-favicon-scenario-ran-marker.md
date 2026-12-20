---
schema: 1
kind: pr
pr: 902
title: Prove each no-findings favicon scenario actually ran
date: 2026-12-19
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

Review of #901 found a gap. Tests that expect a clean pass hold on
`/favicon.ico`, which Chrome's automatic probe has already answered. On a very
slow runner that fetch can return after the backend's 1.5 s settle cap, so
visual_verify checks the page before the scenario runs and the test passes
without testing anything. Every scenario now ends with a fetch of
`/__scenario_done`, answered with 204, and `assert_scenario_ran` fails if the
server never saw it. It covers six scenarios (detached append, transient
detached, non-icon reorder, pushState and replaceState listeners, large data).

## What we learned

A test that expects no findings cannot tell a passing page from a page that
never ran, so it needs a positive marker. Mutation check: removing the marker
fetch fails the detached-container test with a message naming the scenario and
the seen paths.

The marker is not airtight. It shows the scenario ran while Chrome was still
open, not before the single collection, because the backend exposes no timing
hook. A scenario that only ran after the cap usually fails because Chrome is
torn down first, but not always.
