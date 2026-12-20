---
schema: 1
kind: pr
pr: 773
title: README describes current features and Settings paths
date: 2026-12-20
session: adopt-773
agent: claude-code
---

## What happened
The README still listed a "Coming in v0.1.10" section for work that had long shipped and
pointed at Settings pages that were renamed (Providers → AI accounts, Agents → Automation).
#773 rewrote the feature list and the getting-started steps. Its owning session ended before
merge; it was adopted, merged with main and checked against main after #914. Two claims had
gone stale since it was written: the Roles page now lists only the kinds of work the active
tier runs (local, Lite or Full), and the opt-in hosted feature is "Decisions on the web"
under Settings → Tamma AI → Connection, not a Lawh sync.

## What we learned
- Settings paths are checked against `apps/desktop/src/lib/settings/pages.ts` (section and
  page labels) and the English catalog for the labels it reads from `en[...]`.

## Keep doing
- Re-check a docs PR's claims against current main when it has waited across releases.
